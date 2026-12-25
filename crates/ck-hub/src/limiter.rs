//! The one place the Hub counts events in a window: failed logins, mail, requests of a source, and
//! the messages, commands, uploads and signatures of a stick or person per minute.
//!
//! Keys are plain text and each kind has its own prefix, so one kind cannot touch another's count.
//! Counts live in this process only (see `docs/replicas.md`).

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use time::{Duration, OffsetDateTime};

use crate::lock::Locked;

/// Keys held at once before a new source is no longer remembered; far above what real use makes.
pub(crate) const MAX_COUNTERS: usize = 20_000;
/// How many times the allowance of one source all sources that are not remembered share.
pub(crate) const SHARED_ALLOWANCES: u32 = 10;
/// How many shared counters per kind take the failures of names that are not remembered once the map is full.
const OVERFLOW_BUCKETS: u64 = 64;
/// The keys that count for the whole Hub, built by the server. Text from a caller never selects these.
const GLOBAL_KEYS: [&str; 2] = ["mail:*", "pair-start:*"];

pub(crate) struct Counted {
    pub(crate) count: u32,
    pub(crate) since: OffsetDateTime,
    /// How long this count lasts; counters with different windows share the map.
    pub(crate) window: i64,
}

pub(crate) struct Limiter {
    pub(crate) counts: Mutex<HashMap<String, Counted>>,
    /// The second in which the old counts were last dropped.
    swept: AtomicI64,
    /// Picks the overflow bucket of a name; random per process so nobody can aim at a victim's bucket.
    buckets: RandomState,
}

impl Limiter {
    pub(crate) fn new() -> Self {
        Self {
            counts: Mutex::new(HashMap::new()),
            swept: AtomicI64::new(i64::MIN),
            buckets: RandomState::new(),
        }
    }

    /// Whether `key` has used up `max` counted events in `window` seconds. Does not count.
    pub(crate) fn blocked(&self, key: &str, now: OffsetDateTime, max: u32, window: i64) -> bool {
        let counts = self.counts.locked();
        // Failures of a name the map could not hold went to its shared bucket (see `count`). That bucket
        // keeps blocking for its whole window, also after the map has shrunk again below the cap.
        Self::over(&counts, key, now, max, window)
            || (Self::is_per_key(key)
                && Self::over(&counts, &self.overflow_key(key), now, max, window))
    }

    /// The shared counter for a name the full map does not hold: failures stay counted and limited, the map
    /// stays bounded, and only the few names that share the bucket are affected.
    fn overflow_key(&self, key: &str) -> String {
        let kind = key.split(':').next().unwrap_or_default();
        format!(
            "full-{kind}-{}",
            self.buckets.hash_one(key) % OVERFLOW_BUCKETS
        )
    }

    fn over(
        counts: &HashMap<String, Counted>,
        key: &str,
        now: OffsetDateTime,
        max: u32,
        window: i64,
    ) -> bool {
        counts
            .get(key)
            .is_some_and(|f| f.count >= max && now < f.since + Duration::seconds(window))
    }

    /// Counts one event for `key`.
    pub(crate) fn count(&self, key: &str, now: OffsetDateTime, window: i64) {
        let mut counts = self.counts.locked();
        let mut key = key.to_owned();
        if Self::is_per_key(&key) && counts.len() >= MAX_COUNTERS && !counts.contains_key(&key) {
            self.sweep(&mut counts, now);
            // A flood of distinct keys must not grow the map past MAX_COUNTERS, and must not make
            // failures go uncounted: they land in a bounded set of shared buckets.
            if counts.len() >= MAX_COUNTERS {
                key = self.overflow_key(&key);
            }
        }
        self.record(&mut counts, &key, now, window);
    }

    pub(crate) fn clear(&self, key: &str) {
        self.counts.locked().remove(key);
    }

    /// Forgets every key that starts with `prefix`.
    pub(crate) fn clear_starting(&self, prefix: &str) {
        self.counts
            .locked()
            .retain(|key, _| !key.starts_with(prefix));
    }

    fn is_per_key(key: &str) -> bool {
        key.contains(':') && !GLOBAL_KEYS.contains(&key)
    }

    /// Drops the counts whose window is over, which keeps the map from growing for ever. Each is
    /// kept for its own window: a shorter-lived count must not cut a longer one (pairing tries last
    /// 600 s). At most once a second: the scan holds the lock that logins and mail wait for, and a
    /// flood of requests must not make it run for each of them.
    pub(crate) fn sweep(&self, counts: &mut HashMap<String, Counted>, now: OffsetDateTime) {
        let second = now.unix_timestamp();
        // fetch_max: a request that captured its time earlier must not move the marker back.
        if self.swept.fetch_max(second, Ordering::Relaxed) < second {
            counts.retain(|_, f| now < f.since + Duration::seconds(f.window));
        }
    }

    fn record(
        &self,
        counts: &mut HashMap<String, Counted>,
        key: &str,
        now: OffsetDateTime,
        window: i64,
    ) {
        self.sweep(counts, now);
        let entry = counts.entry(key.to_owned()).or_insert(Counted {
            count: 0,
            since: now,
            window,
        });
        // A new window starts when the old one is over.
        if now >= entry.since + Duration::seconds(window) {
            *entry = Counted {
                count: 0,
                since: now,
                window,
            };
        }
        entry.count += 1;
    }

    /// Counts one event for `key` when it is still under `max`, in one step so that parallel
    /// callers cannot all pass the check before any of them counts. False when over the limit.
    pub(crate) fn take(&self, key: &str, now: OffsetDateTime, max: u32, window: i64) -> bool {
        let mut counts = self.counts.locked();
        let (mut key, mut max) = (key.to_owned(), max);
        // Stops a flood from many keys from growing the map, and the sweep of it under the lock,
        // without end. Overflow keys then share one count per scope: still limited, and one
        // scope cannot use up another's. Global `:*` caps keep their own count.
        if Self::is_per_key(&key) && counts.len() >= MAX_COUNTERS && !counts.contains_key(&key) {
            self.sweep(&mut counts, now);
            if counts.len() >= MAX_COUNTERS {
                let kind = key.split(':').next().unwrap_or_default();
                key = format!("full-{kind}");
                max = max.saturating_mul(SHARED_ALLOWANCES);
            }
        }
        if Self::over(&counts, &key, now, max, window) {
            return false;
        }
        self.record(&mut counts, &key, now, window);
        true
    }

    /// Counts one event for each of `limits` (key, max, window) when none is used up, under one
    /// lock, so parallel callers cannot all take the last one.
    pub(crate) fn take_all(&self, limits: &[(&str, u32, i64)], now: OffsetDateTime) -> bool {
        let mut counts = self.counts.locked();
        if limits
            .iter()
            .any(|&(key, max, window)| Self::over(&counts, key, now, max, window))
        {
            return false;
        }
        for &(key, _, window) in limits {
            self.record(&mut counts, key, now, window);
        }
        true
    }
}

/// Scoped per-key rate limiter backed by [`Limiter`], bounding tracked keys and sweeping expired
/// windows automatically.
pub(crate) struct RateLimiter<'a> {
    limiter: &'a Limiter,
    scope: &'static str,
    max: u32,
    window_seconds: i64,
}

impl<'a> RateLimiter<'a> {
    pub(crate) fn new(
        limiter: &'a Limiter,
        scope: &'static str,
        max: u32,
        window_seconds: i64,
    ) -> Self {
        Self {
            limiter,
            scope,
            max,
            window_seconds,
        }
    }

    fn scoped_key(&self, key: &str) -> String {
        format!("{}:{key}", self.scope)
    }

    /// Consumes one unit from `key`'s budget at `now`, returning `err` when the limit is reached.
    pub(crate) fn check<E>(&self, key: &str, now: OffsetDateTime, err: E) -> Result<(), E> {
        if self
            .limiter
            .take(&self.scoped_key(key), now, self.max, self.window_seconds)
        {
            Ok(())
        } else {
            Err(err)
        }
    }

    /// Whether `key` has reached `max` failures in the current window without counting.
    pub(crate) fn blocked(&self, key: &str, now: OffsetDateTime) -> bool {
        self.limiter
            .blocked(&self.scoped_key(key), now, self.max, self.window_seconds)
    }

    /// Counts one failure for `key` at `now`.
    pub(crate) fn count(&self, key: &str, now: OffsetDateTime) {
        self.limiter
            .count(&self.scoped_key(key), now, self.window_seconds);
    }

    /// Clears the counter for `key`.
    pub(crate) fn clear(&self, key: &str) {
        self.limiter.clear(&self.scoped_key(key));
    }
}
