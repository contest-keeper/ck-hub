//! The judge watchers of the contests' rounds: one thread per round, started when a contest lists
//! it and stopped when no contest does.

use crate::lock::Locked;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::judge::JudgeKind;
use crate::store::{Store, StoreError};
use crate::watcher::{Pages, run};

/// Makes the client that reads a judge's pages.
pub type ClientFactory = dyn Fn(JudgeKind) -> Box<dyn Pages + Send> + Send + Sync;

type Key = (String, JudgeKind, u64);

struct Running {
    stop: Arc<AtomicBool>,
    /// Started by a command-line flag: contests never stop it.
    pinned: bool,
}

pub struct Watchers {
    store: Arc<dyn Store>,
    client: Box<ClientFactory>,
    interval: Duration,
    max_wait: Duration,
    running: Mutex<HashMap<Key, Running>>,
    /// One reconciliation at a time: a late one that read older contests must not undo a newer one.
    sync_lock: Mutex<()>,
}

impl Watchers {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, client: Box<ClientFactory>) -> Self {
        Self {
            store,
            client,
            interval: Duration::from_secs(120),
            max_wait: Duration::from_secs(600),
            running: Mutex::new(HashMap::new()),
            sync_lock: Mutex::new(()),
        }
    }

    /// Follows a round from now on. A round already followed is left alone, so one round never
    /// gets two pollers.
    ///
    /// # Panics
    /// If the thread cannot be made.
    pub fn follow(&self, organization: &str, judge: JudgeKind, round: u64, pinned: bool) {
        let mut running = self.running.locked();
        let key = (organization.to_owned(), judge, round);
        if let Some(existing) = running.get_mut(&key) {
            existing.pinned |= pinned;
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (client, store, flag) = ((self.client)(judge), Arc::clone(&self.store), stop.clone());
        let (organization, interval, max_wait) =
            (organization.to_owned(), self.interval, self.max_wait);
        std::thread::Builder::new()
            .name(judge.key().into())
            .spawn(move || {
                run(
                    &*client,
                    &*store,
                    &organization,
                    judge,
                    round,
                    (interval, max_wait),
                    &flag,
                );
            })
            .expect("watcher thread");
        tracing::info!(round, judge = judge.key(), "following a round");
        running.insert(key, Running { stop, pinned });
    }

    /// Follows the rounds the organization's contests list and stops the ones none lists, except
    /// those a flag started.
    ///
    /// # Errors
    /// The store failing.
    pub fn sync(&self, organization: &str) -> Result<(), StoreError> {
        let _one_at_a_time = self.sync_lock.locked();
        let wanted: HashSet<(JudgeKind, u64)> = self
            .store
            .contests(organization)?
            .iter()
            .flat_map(|contest| contest.rounds.iter().map(|r| (r.judge, r.round_id)))
            .collect();
        for (judge, round) in &wanted {
            self.follow(organization, *judge, *round, false);
        }
        self.running
            .locked()
            .retain(|(owner, judge, round), running| {
                let keep =
                    owner != organization || running.pinned || wanted.contains(&(*judge, *round));
                if !keep {
                    running.stop.store(true, Ordering::Relaxed);
                }
                keep
            });
        Ok(())
    }

    /// [`sync`](Self::sync) for every organization, for the start of the Hub.
    ///
    /// # Errors
    /// The store failing.
    pub fn sync_all(&self) -> Result<(), StoreError> {
        for organization in self.store.organizations()? {
            self.sync(&organization.id)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn is_following(&self, organization: &str, judge: JudgeKind, round: u64) -> bool {
        self.running
            .locked()
            .contains_key(&(organization.to_owned(), judge, round))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codeforces::CodeforcesError;
    use crate::store::{Contest, Round};
    use crate::watcher::Page;

    struct Empty;
    impl Pages for Empty {
        fn page(&self, _: u64, _: u64, _: u64) -> Result<Page, CodeforcesError> {
            Ok(Page {
                rows: Vec::new(),
                raw: 0,
            })
        }
    }

    /// A judge with endless full pages that has its round removed during the first one.
    struct Removed<'a>(&'a AtomicBool, std::cell::Cell<u32>);
    impl Pages for Removed<'_> {
        fn page(&self, _: u64, _: u64, _: u64) -> Result<Page, CodeforcesError> {
            self.1.set(self.1.get() + 1);
            self.0.store(true, Ordering::Relaxed);
            Ok(Page {
                rows: Vec::new(),
                raw: 100,
            })
        }
    }

    #[test]
    fn a_removed_round_stops_reading_pages() {
        let stop = AtomicBool::new(false);
        let judge = Removed(&stop, std::cell::Cell::new(0));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let waits = (Duration::from_secs(30), Duration::from_secs(600));
        run(&judge, &store, "o", JudgeKind::Codeforces, 1, waits, &stop);
        assert_eq!(judge.1.get(), 1, "no page after the stop");
    }

    #[test]
    fn rounds_follow_the_contests_and_flag_rounds_stay() {
        let Some(store) = crate::cosmos_fixture::TestCosmos::new().map(Arc::new) else {
            return;
        };
        let org = store
            .create_organization("o", "O")
            .expect("org")
            .expect("new")
            .id;
        let watchers = Watchers::new(store.clone(), Box::new(|_| Box::new(Empty)));
        let contest = |rounds: Vec<Round>| Contest {
            name: "RCPC".into(),
            default_profile_id: None,
            rounds,
            notice_language: None,
            starts_at: None,
            ends_at: None,
        };
        let round = |id| Round {
            judge: JudgeKind::Codeforces,
            round_id: id,
        };

        watchers.follow(&org, JudgeKind::Vjudge, 7, true);
        store
            .put_contest(&org, &contest(vec![round(1), round(2)]))
            .expect("put");
        watchers.sync(&org).expect("sync");
        assert!(watchers.is_following(&org, JudgeKind::Codeforces, 1));
        assert!(watchers.is_following(&org, JudgeKind::Codeforces, 2));

        store
            .put_contest(&org, &contest(vec![round(2)]))
            .expect("put");
        watchers.sync(&org).expect("sync");
        assert!(
            !watchers.is_following(&org, JudgeKind::Codeforces, 1),
            "dropped round stops"
        );
        assert!(watchers.is_following(&org, JudgeKind::Codeforces, 2));
        assert!(
            watchers.is_following(&org, JudgeKind::Vjudge, 7),
            "a flag round stays"
        );
    }
}
