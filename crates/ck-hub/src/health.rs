//! Whether the Hub can serve: the readiness probe's answer (W9 9.3).

use time::Duration;

use crate::hub::Hub;
use crate::lock::Locked;

/// How long one answer of the database is reused, so probes and anyone calling `/healthz` cost at
/// most one read every this often.
const HEALTH_REUSED: Duration = Duration::seconds(10);

impl Hub {
    /// Whether the database answers a point read, asked at most every [`HEALTH_REUSED`].
    pub fn store_ready(&self) -> bool {
        // Held while asking, so callers that arrive together wait for one read instead of each
        // making their own.
        let mut cached = self.health.locked();
        let now = (self.clock)();
        if let Some((at, ready)) = *cached
            && now >= at
            && now - at < HEALTH_REUSED
        {
            return ready;
        }
        let ready = match self.store.ping() {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("the readiness probe found the database down: {error}");
                false
            }
        };
        *cached = Some((now, ready));
        ready
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use time::OffsetDateTime;

    use crate::cosmos_fixture::TestCosmos;
    use crate::hub::Hub;
    use crate::registry::Registry;

    type Rig = (
        Hub,
        Arc<TestCosmos>,
        Arc<Mutex<OffsetDateTime>>,
        tempfile::TempDir,
    );

    fn hub() -> Option<Rig> {
        let dir = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("registry.json"), r#"{"sticks":[]}"#).expect("registry");
        let registry = Registry::open(dir.path().join("registry.json")).expect("open");
        let store = Arc::new(TestCosmos::new()?);
        let now = Arc::new(Mutex::new(time::macros::datetime!(2026-12-08 10:00 UTC)));
        let clock = {
            let now = Arc::clone(&now);
            Box::new(move || *now.lock().expect("clock"))
        };
        Some((
            Hub::new(registry, store.clone(), None, clock),
            store,
            now,
            dir,
        ))
    }

    #[test]
    fn a_failing_database_is_not_ready_and_the_answer_is_reused_for_10_seconds() {
        let Some((hub, store, now, _dir)) = hub() else {
            return;
        };
        assert!(hub.store_ready());
        assert!(hub.store_ready());
        assert_eq!(
            store.hooks.pings.load(Ordering::Relaxed),
            1,
            "one read per 10 s"
        );

        store.hooks.fail_ping.store(true, Ordering::Relaxed);
        *now.lock().expect("clock") += time::Duration::seconds(9);
        assert!(hub.store_ready(), "still the cached answer");
        *now.lock().expect("clock") += time::Duration::seconds(1);
        assert!(!hub.store_ready());
        assert!(!hub.store_ready());
        assert_eq!(
            store.hooks.pings.load(Ordering::Relaxed),
            2,
            "a failure is cached too"
        );

        store.hooks.fail_ping.store(false, Ordering::Relaxed);
        *now.lock().expect("clock") += time::Duration::seconds(10);
        assert!(hub.store_ready());
        assert_eq!(store.hooks.pings.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_clock_that_went_back_asks_again() {
        let Some((hub, store, now, _dir)) = hub() else {
            return;
        };
        assert!(hub.store_ready());
        *now.lock().expect("clock") -= time::Duration::minutes(5);
        assert!(hub.store_ready());
        assert_eq!(store.hooks.pings.load(Ordering::Relaxed), 2);
    }
}
