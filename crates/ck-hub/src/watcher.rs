//! Follows a contest on the judge and keeps what it reports.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use time::OffsetDateTime;

use crate::codeforces::{Client, CodeforcesError};
use crate::judge::{JudgeKind, JudgeSubmission};
use crate::store::{Store, StoreError};
use crate::vjudge;

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error(transparent)]
    Judge(#[from] CodeforcesError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// One page of a judge's list: the submissions it holds that can be kept, and how many rows the
/// judge sent. A page is the last one when the judge sent fewer rows than were asked for, so a row
/// that cannot be kept must not make a full page look short.
pub struct Page {
    pub rows: Vec<JudgeSubmission>,
    pub raw: usize,
}

/// A judge's list of a contest's submissions, newest first, read a page at a time.
pub trait Pages {
    /// `from` starts at 1.
    ///
    /// # Errors
    /// The judge cannot be asked or does not answer as expected.
    fn page(&self, contest_id: u64, from: u64, count: u64) -> Result<Page, CodeforcesError>;
}

impl Pages for Client {
    fn page(&self, contest_id: u64, from: u64, count: u64) -> Result<Page, CodeforcesError> {
        let rows = self.status(contest_id, from, count)?;
        let raw = rows.len();
        Ok(Page { rows, raw })
    }
}

impl Pages for vjudge::Client {
    fn page(&self, contest_id: u64, from: u64, count: u64) -> Result<Page, CodeforcesError> {
        self.list(contest_id, "", from, count)
    }
}

/// What one pass over a contest's pages needs.
struct Scan<'a> {
    client: &'a dyn Pages,
    store: &'a dyn Store,
    organization: &'a str,
    judge: JudgeKind,
    contest_id: u64,
    page_size: u64,
    pause: Duration,
    /// Read to the oldest page even when a page has nothing new.
    full: bool,
    /// When set, the pass ends between pages: a removed round must not keep reading for minutes.
    stop: Option<&'a AtomicBool>,
}

fn scan(job: &Scan) -> Result<usize, WatchError> {
    let mut total = 0;
    let mut from = 1;
    loop {
        if job.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Ok(total);
        }
        let page = page_waiting_out_limits(
            job.client,
            job.contest_id,
            from,
            job.page_size,
            (job.pause, job.stop),
        )?;
        let added = job.store.add_judge_submissions(
            job.organization,
            job.judge.key(),
            &page.rows,
            OffsetDateTime::now_utc(),
        )?;
        total += added;
        let short = page.raw < usize::try_from(job.page_size).unwrap_or(usize::MAX);
        // A page of usable rows that the Hub already has marks where an earlier poll got to. A page
        // with no usable rows says nothing about that, so it never ends the poll.
        let known = added == 0 && !page.rows.is_empty();
        if short || (known && !job.full) {
            return Ok(total);
        }
        from += job.page_size;
        match job.stop {
            Some(stop) => sleep_unless_stopped(job.pause, stop),
            None => sleep(job.pause),
        }
    }
}

/// Reads pages from the newest submission backwards and keeps them, until a page has nothing the
/// Hub did not already have, or is short (the oldest page). Returns how many were new.
///
/// A failed page stops the poll with an error: what was kept stays, and the next poll starts
/// again from the newest page. After a failure use [`backfill`] once, because a page that is
/// already kept would end this poll before the pages that failed. `pause` sits between pages
/// because Codeforces allows about one call every two seconds.
///
/// # Errors
/// The judge or the store failing.
pub fn poll_once(
    client: &dyn Pages,
    store: &dyn Store,
    organization: &str,
    judge: JudgeKind,
    contest_id: u64,
    page_size: u64,
    pause: Duration,
) -> Result<usize, WatchError> {
    scan(&Scan {
        client,
        store,
        organization,
        judge,
        contest_id,
        page_size,
        pause,
        full: false,
        stop: None,
    })
}

/// [`poll_once`] that reads every page to the oldest one, for the first poll and for the one after
/// a failure, when pages the Hub has may sit in front of pages it does not.
///
/// # Errors
/// The judge or the store failing.
pub fn backfill(
    client: &dyn Pages,
    store: &dyn Store,
    organization: &str,
    judge: JudgeKind,
    contest_id: u64,
    page_size: u64,
    pause: Duration,
) -> Result<usize, WatchError> {
    scan(&Scan {
        client,
        store,
        organization,
        judge,
        contest_id,
        page_size,
        pause,
        full: true,
        stop: None,
    })
}

/// How many times a page the judge refused for a rate limit is asked again before the read fails.
const LIMIT_RETRIES: u32 = 3;

/// One page, asked again after a longer pause each time the judge says too many calls were made.
/// A rate limit that does not end is [`CodeforcesError::Limited`]: the caller tries again later,
/// it never takes it for a refusal.
/// A stop asked for while waiting ends the wait, and the rate limit is returned.
fn page_waiting_out_limits(
    client: &dyn Pages,
    contest_id: u64,
    from: u64,
    count: u64,
    (pause, stop): (Duration, Option<&AtomicBool>),
) -> Result<Page, CodeforcesError> {
    let mut tries = 0;
    loop {
        match client.page(contest_id, from, count) {
            Err(CodeforcesError::Limited(why)) if tries < LIMIT_RETRIES => {
                tries += 1;
                tracing::info!(contest_id, %why, "the judge asked to wait");
                let wait = pause * (tries + 1);
                match stop {
                    Some(stop) => {
                        sleep_unless_stopped(wait, stop);
                        if stop.load(Ordering::Relaxed) {
                            return Err(CodeforcesError::Limited(why));
                        }
                    }
                    None => sleep(wait),
                }
            }
            other => return other,
        }
    }
}

/// Why a list holding other contests' rows is taken for a refusal.
const OTHER_CONTESTS: &str = "the judge does not list this contest's submissions";

/// The longest refusal reason kept: the judge's own short comment, never an address.
const MAX_REASON: usize = 200;

/// Everyone who submitted to a contest, as the judge's list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Participants {
    /// Each handle once, capitals aside, as the judge first wrote it, in the order first met
    /// (newest submission first).
    pub handles: Vec<String>,
    /// Every row read, newest first, so the same read also feeds the matcher.
    pub rows: Vec<JudgeSubmission>,
    /// `false` when the read stopped at the page cap before the oldest page.
    pub complete: bool,
}

/// What reading a contest's participants found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParticipantsRead {
    Known(Participants),
    /// The judge will not show the contest (a private contest without access, an unknown id).
    /// Nothing is guessed: the page says the participants are unknown, with this reason.
    Refused(String),
}

/// Reads a contest's whole list of submissions, at most `max_pages` pages of `page_size`, and
/// names everyone in it. A refusal on any page drops what earlier pages gave: half a list is never
/// shown as the participants. `pause` sits between pages; Codeforces' own client also keeps its calls
/// two seconds apart, and callers of one site queue for their turn.
///
/// # Errors
/// The judge cannot be reached, answers something unreadable, or keeps refusing for a rate limit.
pub fn participants(
    client: &dyn Pages,
    contest_id: u64,
    page_size: u64,
    pause: Duration,
    max_pages: u64,
) -> Result<ParticipantsRead, CodeforcesError> {
    let mut rows = Vec::new();
    let mut from = 1;
    let mut complete = false;
    for read in 0..max_pages {
        if read > 0 {
            sleep(pause);
        }
        let page = match page_waiting_out_limits(client, contest_id, from, page_size, (pause, None))
        {
            Ok(page) => page,
            Err(CodeforcesError::Refused(why)) => {
                return Ok(ParticipantsRead::Refused(
                    why.chars().take(MAX_REASON).collect(),
                ));
            }
            Err(error) => return Err(error),
        };
        // `VJudge` drops the contest filter for a contest it will not show and lists everyone's
        // newest runs (checked 2026-12-08): those are not this contest's participants.
        if page.rows.iter().any(|row| row.contest_id != contest_id) {
            return Ok(ParticipantsRead::Refused(OTHER_CONTESTS.to_owned()));
        }
        rows.extend(page.rows);
        if page.raw < usize::try_from(page_size).unwrap_or(usize::MAX) {
            complete = true;
            break;
        }
        from += page_size;
    }
    let mut seen = HashSet::new();
    let handles = rows
        .iter()
        .flat_map(|row| &row.handles)
        .filter(|handle| seen.insert(handle.to_lowercase()))
        .cloned()
        .collect();
    Ok(ParticipantsRead::Known(Participants {
        handles,
        rows,
        complete,
    }))
}

/// Sleeps `wait`, but wakes within a second of `stop` being set.
fn sleep_unless_stopped(wait: Duration, stop: &AtomicBool) {
    let end = Instant::now() + wait;
    while !stop.load(Ordering::Relaxed) && Instant::now() < end {
        sleep(Duration::from_secs(1).min(end - Instant::now()));
    }
}

/// Polls until `stop` is set: every `interval`, and after a failure the wait doubles up to `max_wait`, then
/// goes back to `interval` after a success. A failure is logged without the request, which
/// carries the API key.
pub fn run(
    client: &dyn Pages,
    store: &dyn Store,
    organization: &str,
    judge: JudgeKind,
    contest_id: u64,
    (interval, max_wait): (Duration, Duration),
    stop: &AtomicBool,
) {
    let mut wait = interval;
    // The first poll, and the one after a failure, read every page.
    let mut caught_up = false;
    while !stop.load(Ordering::Relaxed) {
        let result = scan(&Scan {
            client,
            store,
            organization,
            judge,
            contest_id,
            page_size: 100,
            pause: Duration::from_secs(2),
            full: !caught_up,
            stop: Some(stop),
        });
        match result {
            Ok(new) => {
                tracing::info!(contest_id, new, judge = judge.key(), "polled the judge");
                wait = interval;
                caught_up = true;
            }
            Err(error) => {
                tracing::warn!(contest_id, %error, judge = judge.key(), "the judge poll failed");
                wait = (wait * 2).min(max_wait);
                caught_up = false;
            }
        }
        sleep_unless_stopped(wait, stop);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::lock::Locked;

    /// A judge that answers pages from a script, one answer per call, and notes what was asked.
    struct Scripted {
        answers: Mutex<VecDeque<Result<Page, CodeforcesError>>>,
        asked: Mutex<Vec<u64>>,
    }

    impl Scripted {
        fn new(answers: Vec<Result<Page, CodeforcesError>>) -> Self {
            Self {
                answers: Mutex::new(answers.into()),
                asked: Mutex::default(),
            }
        }
    }

    impl Pages for Scripted {
        fn page(&self, _contest_id: u64, from: u64, _count: u64) -> Result<Page, CodeforcesError> {
            self.asked.locked().push(from);
            self.answers
                .locked()
                .pop_front()
                .unwrap_or_else(|| Err(CodeforcesError::Request("asked too often".to_owned())))
        }
    }

    fn row(handle: &str) -> JudgeSubmission {
        JudgeSubmission {
            submission_id: Some(1),
            contest_id: 7,
            handles: vec![handle.to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time"),
        }
    }

    #[allow(clippy::unnecessary_wraps)] // An answer of the script, like the errors beside it.
    fn page(handles: &[&str], raw: usize) -> Result<Page, CodeforcesError> {
        Ok(Page {
            rows: handles.iter().map(|h| row(h)).collect(),
            raw,
        })
    }

    fn read(judge: &Scripted, max_pages: u64) -> Result<ParticipantsRead, CodeforcesError> {
        participants(judge, 7, 2, Duration::ZERO, max_pages)
    }

    #[test]
    fn reads_every_page_to_the_short_one_and_names_each_handle_once() {
        let judge = Scripted::new(vec![
            page(&["ana", "Bob"], 2),
            page(&["bob", "cid"], 2),
            page(&["ANA"], 1),
        ]);
        let ParticipantsRead::Known(found) = read(&judge, 10).expect("read") else {
            panic!("known");
        };
        assert_eq!(*judge.asked.locked(), [1, 3, 5]);
        assert_eq!(found.handles, ["ana", "Bob", "cid"]);
        assert_eq!(found.rows.len(), 5, "every row is kept for the matcher");
        assert!(found.complete);
    }

    #[test]
    fn a_full_page_of_rows_that_cannot_be_kept_does_not_end_the_read() {
        let judge = Scripted::new(vec![page(&[], 2), page(&["ana"], 1)]);
        let ParticipantsRead::Known(found) = read(&judge, 10).expect("read") else {
            panic!("known");
        };
        assert_eq!(found.handles, ["ana"]);
    }

    #[test]
    fn stops_at_the_page_cap_and_says_the_list_is_not_complete() {
        let judge = Scripted::new(vec![page(&["a", "b"], 2), page(&["c", "d"], 2)]);
        let ParticipantsRead::Known(found) = read(&judge, 2).expect("read") else {
            panic!("known");
        };
        assert_eq!(found.handles.len(), 4);
        assert!(!found.complete);
        assert_eq!(judge.asked.locked().len(), 2);
    }

    #[test]
    fn a_private_contest_the_judge_refuses_is_refused_not_guessed() {
        let judge = Scripted::new(vec![
            page(&["ana"], 2),
            Err(CodeforcesError::Refused(
                "contestId: You have no access to the contest".to_owned(),
            )),
        ]);
        assert_eq!(
            read(&judge, 10).expect("read"),
            ParticipantsRead::Refused("contestId: You have no access to the contest".to_owned()),
            "half a list is not shown as the participants"
        );
    }

    #[test]
    fn a_list_of_other_contests_rows_is_a_refusal_not_participants() {
        let mut stranger = row("stranger");
        stranger.contest_id = 8;
        let judge = Scripted::new(vec![Ok(Page {
            rows: vec![row("ana"), stranger],
            raw: 2,
        })]);
        assert_eq!(
            read(&judge, 10).expect("read"),
            ParticipantsRead::Refused(OTHER_CONTESTS.to_owned())
        );
    }

    #[test]
    fn a_stop_ends_the_wait_for_a_rate_limit() {
        let judge = Scripted::new(vec![
            Err(CodeforcesError::Limited("Call limit exceeded".to_owned())),
            page(&["ana"], 1),
        ]);
        let stop = AtomicBool::new(true);
        let started = Instant::now();
        let found =
            page_waiting_out_limits(&judge, 7, 1, 2, (Duration::from_secs(30), Some(&stop)));
        assert!(matches!(found, Err(CodeforcesError::Limited(_))));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            judge.asked.locked().len(),
            1,
            "a stopped round is not asked again"
        );
    }

    #[test]
    fn a_long_refusal_is_cut_short() {
        let judge = Scripted::new(vec![Err(CodeforcesError::Refused("x".repeat(500)))]);
        let ParticipantsRead::Refused(reason) = read(&judge, 10).expect("read") else {
            panic!("refused");
        };
        assert_eq!(reason.chars().count(), MAX_REASON);
    }

    #[test]
    fn a_rate_limit_is_waited_out_and_the_same_page_asked_again() {
        let limited = || Err(CodeforcesError::Limited("Call limit exceeded".to_owned()));
        let judge = Scripted::new(vec![
            page(&["ana"], 2),
            limited(),
            limited(),
            page(&["bob"], 1),
        ]);
        let ParticipantsRead::Known(found) = read(&judge, 10).expect("read") else {
            panic!("known");
        };
        assert_eq!(*judge.asked.locked(), [1, 3, 3, 3]);
        assert_eq!(found.handles, ["ana", "bob"]);
    }

    #[test]
    fn a_rate_limit_that_does_not_end_is_an_error_not_a_refusal() {
        let limited = || Err(CodeforcesError::Limited("Call limit exceeded".to_owned()));
        let judge = Scripted::new((0..=LIMIT_RETRIES).map(|_| limited()).collect());
        assert!(matches!(read(&judge, 10), Err(CodeforcesError::Limited(_))));
        assert_eq!(
            judge.asked.locked().len(),
            usize::try_from(LIMIT_RETRIES + 1).expect("small")
        );
    }

    #[test]
    fn a_judge_that_is_down_is_an_error() {
        let judge = Scripted::new(vec![Err(CodeforcesError::Request("down".to_owned()))]);
        assert!(matches!(read(&judge, 10), Err(CodeforcesError::Request(_))));
    }

    #[test]
    fn the_watcher_scan_waits_out_a_rate_limit_and_keeps_the_page() {
        let judge = Scripted::new(vec![
            Err(CodeforcesError::Limited("Call limit exceeded".to_owned())),
            page(&["ana"], 1),
        ]);
        let store = crate::store::MemoryStore::default();
        let org = store
            .create_organization("org", "Org")
            .expect("write")
            .expect("new")
            .id;
        let new = poll_once(
            &judge,
            &store,
            &org,
            JudgeKind::Vjudge,
            7,
            2,
            Duration::ZERO,
        )
        .expect("polled");
        assert_eq!(new, 1);
        assert_eq!(*judge.asked.locked(), [1, 1]);
        assert_eq!(
            store
                .judge_submissions(&org, "vjudge", 7)
                .expect("read")
                .len(),
            1
        );
    }
}
