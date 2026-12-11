//! A short-lived, per-organization cache of the views organizers poll (the stick list and the
//! submissions of a stick), so several tabs polling at once cost one computation.
//!
//! shortcut: in-process, for a single Hub replica. With more replicas each one keeps its own copy,
//! so a write seen by one replica shows on the others after at most `TTL`; move this to a shared
//! cache if that staleness is not acceptable.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use time::{Duration, OffsetDateTime};

use crate::lock::Locked;

/// How long a computed view is served when the Hub is set up for it. Heartbeats only expire a
/// view by this time.
pub(crate) const TTL: Duration = Duration::milliseconds(2_500);
/// Views kept per organization: the list and the sticks last asked about. Beyond it nothing more
/// is cached for that organization until entries expire.
const MAX_PER_ORGANIZATION: usize = 64;

type Held<V> = Option<(OffsetDateTime, u64, Arc<V>)>;
type Slots<V> = HashMap<(String, Option<String>), Arc<Mutex<Held<V>>>>;

pub(crate) struct ViewCache<V> {
    /// Zero (the default) keeps nothing: every read computes. Tests of other parts rely on that.
    ttl: Duration,
    /// Per (organization, stick) a slot. A reader holds the slot while computing, so concurrent
    /// readers of one key wait for that one computation.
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
                // Expired entries go when a new one is wanted; a slot being computed is kept.
                slots.retain(|_, slot| {
                    slot.try_lock().map_or(true, |held| {
                        held.as_ref().is_some_and(|(at, ..)| now - *at < ttl)
                    })
                });
                if slots.keys().filter(|(org, _)| org == organization).count()
                    >= MAX_PER_ORGANIZATION
                {
                    return compute().map(Arc::new);
                }
            }
            Arc::clone(slots.entry(key).or_default())
        };
        let mut held = slot.locked();
        // After the wait, so a reader that waited sees the age of what it waited for.
        let now = clock();
        // Read before computing: a write during the computation leaves the result outdated.
        let generation = self
            .generations
            .locked()
            .get(organization)
            .copied()
            .unwrap_or(0);
        if let Some((at, made, view)) = held.as_ref()
            && *made == generation
            && (Duration::ZERO..ttl).contains(&(now - *at))
        {
            return Ok(Arc::clone(view));
        }
        let view = Arc::new(compute()?);
        *held = Some((now, generation, Arc::clone(&view)));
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
        assert_eq!(read(&cache, "a", 2_000, &runs, 2), 1);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(read(&cache, "b", 2_000, &runs, 7), 7);
        assert_eq!(read(&cache, "a", 2_100, &runs, 3), 1);
        assert_eq!(read(&cache, "a", 2_600, &runs, 4), 4);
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
}
