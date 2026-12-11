//! A short-lived, per-organization cache of the views organizers poll (the stick list and the
//! submissions of a stick), so several tabs polling at once cost one computation.
//!
//! shortcut: in-process, for a single Hub replica. With more replicas each one keeps its own copy,
//! so a write seen by one replica shows on the others after at most `TTL`; move this to a shared
//! cache if that staleness is not acceptable.
//!
//! `get` makes the reader that finds a view aged past the TTL refresh it while the others get the old
//! view; `stale` lets a caller that holds an `Arc` of the Hub serve the old view and refresh on a
//! thread instead, so no reader waits.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use time::{Duration, OffsetDateTime};

use crate::lock::Locked;

/// How long a computed view is served when the Hub is set up for it. Heartbeats only expire a
/// view by this time.
pub(crate) const TTL: Duration = Duration::milliseconds(5_000);
/// Views kept per organization: the list and the sticks last asked about. Beyond it nothing more
/// is cached for that organization until entries expire.
const MAX_PER_ORGANIZATION: usize = 64;

/// A view older than this is dropped instead of served stale.
const STALE_MAX: Duration = Duration::seconds(60);

type Held<V> = Option<(OffsetDateTime, u64, Arc<V>)>;

struct Slot<V> {
    held: Mutex<Held<V>>,
    /// Held while a view is computed: one computation per key at a time.
    computing: Mutex<()>,
}

impl<V> Default for Slot<V> {
    fn default() -> Self {
        Self {
            held: Mutex::default(),
            computing: Mutex::default(),
        }
    }
}

type Slots<V> = HashMap<(String, Option<String>), Arc<Slot<V>>>;

pub(crate) struct ViewCache<V> {
    /// Zero (the default) keeps nothing: every read computes. Tests of other parts rely on that.
    ttl: Duration,
    /// Per (organization, stick) a slot. A view that only aged past the TTL is served stale while
    /// one reader refreshes it; after a write, or with no view yet, readers wait for the one
    /// computation.
    slots: Mutex<Slots<V>>,
    /// Per organization: bumped by every write that changes the view. A value computed under an
    /// older number is never served, even when the write landed during its computation.
    generations: Mutex<HashMap<String, u64>>,
}

impl<V> Default for ViewCache<V> {
    fn default() -> Self {
        Self {
            ttl: Duration::ZERO,
            slots: Mutex::default(),
            generations: Mutex::default(),
        }
    }
}

impl<V> ViewCache<V> {
    pub(crate) fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            ..Self::default()
        }
    }

    /// Makes the next read of the organization compute afresh.
    pub(crate) fn invalidate(&self, organization: &str) {
        *self
            .generations
            .locked()
            .entry(organization.to_owned())
            .or_insert(0) += 1;
    }

    /// The view when it is only aged past the TTL (made after the last write, younger than
    /// `STALE_MAX`): good to serve while a thread refreshes it. None when fresh, absent or outdated.
    pub(crate) fn stale(
        &self,
        organization: &str,
        stick: Option<&str>,
        now: OffsetDateTime,
    ) -> Option<Arc<V>> {
        let wanted = self
            .generations
            .locked()
            .get(organization)
            .copied()
            .unwrap_or(0);
        let slot = Arc::clone(
            self.slots
                .locked()
                .get(&(organization.to_owned(), stick.map(str::to_owned)))?,
        );
        let (at, made, view) = slot.held.locked().clone()?;
        // Someone is refreshing already: no second thread; `get` serves the old view then.
        let idle = slot.computing.try_lock().is_ok();
        (idle
            && made == wanted
            && !self.ttl.is_zero()
            && (self.ttl..STALE_MAX).contains(&(now - at)))
        .then_some(view)
    }

    /// The held list view, whatever its age; never computes.
    #[cfg(test)]
    pub(crate) fn held(&self, organization: &str) -> Option<Arc<V>> {
        let slot = Arc::clone(self.slots.locked().get(&(organization.to_owned(), None))?);
        let held = slot.held.locked().clone();
        held.map(|(.., view)| view)
    }

    /// The cached view of `organization` (and `stick`), or what `compute` makes of it. A failure
    /// is never cached.
    pub(crate) fn get<E>(
        &self,
        organization: &str,
        stick: Option<&str>,
        clock: impl Fn() -> OffsetDateTime,
        compute: impl FnOnce() -> Result<V, E>,
    ) -> Result<Arc<V>, E> {
        let ttl = self.ttl;
        let now = clock();
        let key = (organization.to_owned(), stick.map(str::to_owned));
        let slot = {
            let mut slots = self.slots.locked();
            if !slots.contains_key(&key) {
                // Views too old to serve go when a new one is wanted; one being computed is kept.
                slots.retain(|_, slot| {
                    matches!(
                        slot.computing.try_lock(),
                        Err(std::sync::TryLockError::WouldBlock)
                    ) || slot
                        .held
                        .locked()
                        .as_ref()
                        .is_some_and(|(at, ..)| now - *at < STALE_MAX.max(ttl))
                });
                if slots.keys().filter(|(org, _)| org == organization).count()
                    >= MAX_PER_ORGANIZATION
                {
                    return compute().map(Arc::new);
                }
            }
            Arc::clone(slots.entry(key).or_default())
        };
        let generation = |this: &Self| {
            this.generations
                .locked()
                .get(organization)
                .copied()
                .unwrap_or(0)
        };
        // Fresh: made under the current generation and younger than the TTL. Stale: only aged.
        let look = |now: OffsetDateTime, wanted: u64| {
            slot.held.locked().clone().map(|(at, made, view)| {
                let fresh = made == wanted && (Duration::ZERO..ttl).contains(&(now - at));
                let aged_only = !ttl.is_zero() && made == wanted && now - at < STALE_MAX;
                (view, fresh, aged_only)
            })
        };
        match look(now, generation(self)) {
            Some((view, true, _)) => return Ok(view),
            Some((view, false, true)) => {
                // Stale-while-revalidate: one reader refreshes, the others do not wait.
                // Only a busy lock means someone else refreshes; a poisoned one is still ours.
                let _computing = match slot.computing.try_lock() {
                    Ok(guard) => guard,
                    Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => return Ok(view),
                };
                return self.refresh(&slot, organization, &clock, compute);
            }
            _ => {}
        }
        // Nothing usable: wait for the one computation, then use its result if it is fresh.
        let _computing = slot.computing.locked();
        self.refresh(&slot, organization, &clock, compute)
    }

    /// With the slot's `computing` lock held: serves what a reader before us made, else computes.
    fn refresh<E>(
        &self,
        slot: &Slot<V>,
        organization: &str,
        clock: &impl Fn() -> OffsetDateTime,
        compute: impl FnOnce() -> Result<V, E>,
    ) -> Result<Arc<V>, E> {
        let now = clock();
        // Read before computing: a write during the computation leaves the result outdated.
        let generation = self
            .generations
            .locked()
            .get(organization)
            .copied()
            .unwrap_or(0);
        if let Some((at, made, view)) = slot.held.locked().as_ref()
            && *made == generation
            && (Duration::ZERO..self.ttl).contains(&(now - *at))
        {
            return Ok(Arc::clone(view));
        }
        let view = Arc::new(compute()?);
        *slot.held.locked() = Some((now, generation, Arc::clone(&view)));
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn at(ms: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + Duration::milliseconds(ms)
    }

    fn read(cache: &ViewCache<u32>, org: &str, ms: i64, runs: &AtomicUsize, value: u32) -> u32 {
        *cache
            .get::<()>(
                org,
                None,
                || at(ms),
                || {
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok(value)
                },
            )
            .expect("view")
    }

    #[test]
    fn two_reads_within_the_ttl_compute_once_and_one_organization_never_sees_another() {
        let (cache, runs) = (ViewCache::with_ttl(TTL), AtomicUsize::new(0));
        assert_eq!(read(&cache, "a", 0, &runs, 1), 1);
        assert_eq!(read(&cache, "a", 4_000, &runs, 2), 1);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(read(&cache, "b", 4_000, &runs, 7), 7);
        assert_eq!(read(&cache, "a", 4_100, &runs, 3), 1);
        assert_eq!(read(&cache, "a", 5_100, &runs, 4), 4);
        // `stale` offers the old view only once aged past the TTL, and never after a write.
        assert!(cache.stale("a", None, at(5_200)).is_none());
        assert_eq!(*cache.stale("a", None, at(10_200)).expect("stale"), 4);
        cache.invalidate("a");
        assert!(cache.stale("a", None, at(10_200)).is_none());
        assert!(cache.stale("zzz", None, at(10_200)).is_none());
    }

    #[test]
    fn a_write_makes_the_next_read_fresh_for_that_organization_only() {
        let (cache, runs) = (ViewCache::with_ttl(TTL), AtomicUsize::new(0));
        read(&cache, "a", 0, &runs, 1);
        read(&cache, "b", 0, &runs, 5);
        cache.invalidate("a");
        assert_eq!(read(&cache, "a", 10, &runs, 2), 2);
        assert_eq!(read(&cache, "b", 10, &runs, 6), 5);
    }

    #[test]
    fn errors_are_not_cached_and_the_entries_per_organization_are_bounded() {
        let cache = ViewCache::<u32>::with_ttl(TTL);
        assert!(cache.get("a", None, || at(0), || Err("down")).is_err());
        assert_eq!(*cache.get::<()>("a", None, || at(1), || Ok(9)).unwrap(), 9);
        for n in 0..(MAX_PER_ORGANIZATION + 10) {
            cache
                .get::<()>("a", Some(&n.to_string()), || at(2), || Ok(1))
                .unwrap();
        }
        assert!(cache.slots.locked().len() <= MAX_PER_ORGANIZATION);
    }

    #[test]
    fn readers_during_a_refresh_get_the_old_view_without_waiting() {
        let cache = Arc::new(ViewCache::<u32>::with_ttl(TTL));
        cache.get::<()>("a", None, || at(0), || Ok(1)).unwrap();
        let (started, started_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let refresher = {
            let cache = Arc::clone(&cache);
            std::thread::spawn(move || {
                *cache
                    .get::<()>(
                        "a",
                        None,
                        || at(6_000),
                        || {
                            started.send(()).unwrap();
                            release_rx.recv().unwrap();
                            Ok(2)
                        },
                    )
                    .unwrap()
            })
        };
        started_rx.recv().unwrap();
        // Expired, refresh running: served at once, never computed here.
        let old = cache
            .get::<()>("a", None, || at(6_100), || panic!("second refresh"))
            .unwrap();
        assert_eq!(*old, 1);
        release.send(()).unwrap();
        assert_eq!(refresher.join().unwrap(), 2);
        assert_eq!(
            *cache
                .get::<()>("a", None, || at(6_200), || panic!("fresh"))
                .unwrap(),
            2
        );
    }

    #[test]
    fn a_write_is_never_answered_with_the_old_view() {
        let (cache, runs) = (ViewCache::with_ttl(TTL), AtomicUsize::new(0));
        read(&cache, "a", 0, &runs, 1);
        cache.invalidate("a");
        // Inside the TTL, so only the generation check can tell the view is old.
        assert_eq!(read(&cache, "a", 100, &runs, 2), 2);
    }
}
