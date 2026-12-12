//! Aggregate, process-local counters for the organiser health dashboard.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

use serde::Serialize;

use crate::lock::Locked;

const HOUR: u64 = 3600;

#[derive(Clone, Copy)]
pub(crate) enum Metric {
    RefusedBodies,
    Events,
    Uploads,
    StoreErrors,
    BlobErrors,
}

#[derive(Default, Serialize)]
pub(crate) struct Hour {
    refused_bodies: u64,
    events: u64,
    uploads: u64,
    store_errors: u64,
    blob_errors: u64,
}

impl Hour {
    fn add(&mut self, bucket: &Self) {
        self.refused_bodies += bucket.refused_bodies;
        self.events += bucket.events;
        self.uploads += bucket.uploads;
        self.store_errors += bucket.store_errors;
        self.blob_errors += bucket.blob_errors;
    }
}

pub struct Metrics {
    started: Instant,
    seconds: Mutex<Seconds>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            seconds: Mutex::default(),
        }
    }
}

impl Metrics {
    pub(crate) fn count(&self, metric: Metric) {
        let mut seconds = self.seconds.locked();
        seconds.count(self.uptime_seconds(), metric);
    }

    pub(crate) fn uptime_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub(crate) fn last_hour(&self) -> Hour {
        let mut seconds = self.seconds.locked();
        seconds.last_hour(self.uptime_seconds())
    }
}

#[derive(Default)]
struct Seconds(VecDeque<(u64, Hour)>);

impl Seconds {
    fn expire(&mut self, now: u64) {
        // Monotonic time keeps a correction of the system clock from moving counters backward.
        while self.0.front().is_some_and(|(at, _)| now - at >= HOUR) {
            self.0.pop_front();
        }
    }

    fn count(&mut self, now: u64, metric: Metric) {
        self.expire(now);
        if self.0.back().is_none_or(|(at, _)| *at != now) {
            self.0.push_back((now, Hour::default()));
        }
        let (_, hour) = self.0.back_mut().expect("a bucket for this second");
        match metric {
            Metric::RefusedBodies => hour.refused_bodies += 1,
            Metric::Events => hour.events += 1,
            Metric::Uploads => hour.uploads += 1,
            Metric::StoreErrors => hour.store_errors += 1,
            Metric::BlobErrors => hour.blob_errors += 1,
        }
    }

    fn last_hour(&mut self, now: u64) -> Hour {
        self.expire(now);
        let mut total = Hour::default();
        for (_, bucket) in &self.0 {
            total.add(bucket);
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::{Metric, Seconds};

    #[test]
    fn metrics_keep_only_the_rolling_hour_and_count_each_kind() {
        let mut buckets = Seconds::default();
        buckets.count(0, Metric::RefusedBodies);
        buckets.count(1, Metric::Events);
        buckets.count(1, Metric::Uploads);
        buckets.count(1, Metric::StoreErrors);
        buckets.count(1, Metric::BlobErrors);
        assert_eq!(buckets.last_hour(3599).refused_bodies, 1);
        let at_hour = buckets.last_hour(3600);
        assert_eq!(at_hour.refused_bodies, 0);
        assert_eq!(at_hour.events, 1);
        assert_eq!(at_hour.uploads, 1);
        assert_eq!(at_hour.store_errors, 1);
        assert_eq!(at_hour.blob_errors, 1);
        assert_eq!(buckets.last_hour(3601).events, 0);
    }
}
