//! Follows a contest on the judge and keeps what it reports.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use time::OffsetDateTime;

use crate::codeforces::{Client, CodeforcesError};
use crate::judge::{JudgeKind, JudgeSubmission, RoundWindow};
use crate::store::{ParticipantsOutcome, ParticipantsRead, Store, StoreError};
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

    /// When the contest runs, if the judge says. The default says nothing, so the contest is read
    /// at any time.
    ///
    /// # Errors
    /// The judge cannot be asked or does not answer as expected.
    fn window(&self, _contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        Ok(None)
    }
}

impl Pages for Client {
    fn page(&self, contest_id: u64, from: u64, count: u64) -> Result<Page, CodeforcesError> {
        let rows = self.status(contest_id, from, count)?;
        let raw = rows.len();
        Ok(Page { rows, raw })
    }

    fn window(&self, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        self.round(contest_id)
    }
}

impl Pages for vjudge::Client {
    fn page(&self, contest_id: u64, from: u64, count: u64) -> Result<Page, CodeforcesError> {
        self.list(contest_id, "", from, count)
    }

    fn window(&self, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        <Self as crate::Judge>::round_of(self, contest_id)
    }
}

/// What one pass over a contest's pages needs.
#[derive(Clone, Copy)]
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
        // A judge that will not show a contest may list everyone's newest runs instead.
        if page.rows.iter().any(|row| row.contest_id != job.contest_id) {
            return Err(CodeforcesError::Refused(OTHER_CONTESTS.to_owned()).into());
        }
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
pub enum Roster {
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
) -> Result<Roster, CodeforcesError> {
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
                return Ok(Roster::Refused(why.chars().take(MAX_REASON).collect()));
            }
            Err(error) => return Err(error),
        };
        // `VJudge` drops the contest filter for a contest it will not show and lists everyone's
        // newest runs (checked 2026-12-08): those are not this contest's participants.
        if page.rows.iter().any(|row| row.contest_id != contest_id) {
            return Ok(Roster::Refused(OTHER_CONTESTS.to_owned()));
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
    Ok(Roster::Known(Participants {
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

/// How long after a contest ends its participants are still read.
pub(crate) const FOLLOW_AFTER: time::Duration = time::Duration::hours(6);
/// How soon the start of a contest that has not begun is looked at again: it may be moved.
const BEFORE_START_CHECK: Duration = Duration::from_mins(5);
/// How soon a window the judge did not give is asked for again, and a known one is checked.
const NO_WINDOW_RECHECK: Duration = Duration::from_mins(10);
const WINDOW_RECHECK: Duration = Duration::from_mins(30);

/// Where a contest is in the time its participants are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Not started: nothing to read yet.
    Before(OffsetDateTime),
    /// Inside the window and the [`FOLLOW_AFTER`] hours after it, or when no window is known.
    Open,
    Over,
}

fn phase(window: Option<RoundWindow>, now: OffsetDateTime) -> Phase {
    match window {
        Some(window) if now < window.start => Phase::Before(window.start),
        Some(window) if now >= window.end + FOLLOW_AFTER => Phase::Over,
        _ => Phase::Open,
    }
}

/// What one followed contest remembers between passes.
struct Following {
    wait: Duration,
    /// The first read, and the one after a failure, read every page.
    caught_up: bool,
    window: Option<RoundWindow>,
    window_asked: Option<OffsetDateTime>,
    organizer_window: Option<RoundWindow>,
    typed_window: Option<RoundWindow>,
}

impl Following {
    fn new(interval: Duration) -> Self {
        Self {
            wait: interval,
            caught_up: false,
            window: None,
            window_asked: None,
            organizer_window: None,
            typed_window: None,
        }
    }

    /// Asks the judge when the contest runs, when that is not known or was last asked long ago.
    /// A judge that refuses or cannot be reached leaves the contest read at any time.
    fn refresh_window(&mut self, job: &Scan, now: OffsetDateTime) {
        let every = if self.window.is_some() || self.organizer_window.is_some() {
            WINDOW_RECHECK
        } else {
            NO_WINDOW_RECHECK
        };
        let due = self
            .window_asked
            .is_none_or(|asked| now - asked >= every || asked > now);
        if !due {
            return;
        }
        self.window_asked = Some(now);
        let round = crate::store::Round {
            judge: job.judge,
            round_id: job.contest_id,
        };
        match crate::contests::windows_for_round(job.store, job.organization, round) {
            Ok((profile_windows, typed_windows)) => {
                let next = crate::contests::window_near(profile_windows, now);
                if self.organizer_window != next {
                    self.caught_up = false;
                    self.organizer_window = next;
                }
                let next_typed = crate::contests::window_near(typed_windows, now);
                if self.typed_window != next_typed {
                    self.caught_up = false;
                    self.typed_window = next_typed;
                }
            }
            Err(error) => {
                tracing::warn!(contest_id = job.contest_id, %error, "cannot read organizer window");
            }
        }
        if self.organizer_window.is_some() {
            return;
        }
        match job.client.window(job.contest_id) {
            Ok(window) => self.window = window,
            Err(error) => {
                tracing::info!(contest_id = job.contest_id, %error, "no window from the judge");
            }
        }
    }
}

/// One pass over a followed contest, and how long to wait before the next. Inside the window, and
/// for [`FOLLOW_AFTER`] after it, the participants are read every `interval` and what the read
/// found is kept; outside it nothing is asked of the judge but the window now and then.
fn follow_step(
    job: &Scan,
    (interval, max_wait): (Duration, Duration),
    now: OffsetDateTime,
    state: &mut Following,
) -> Duration {
    state.refresh_window(job, now);
    let effective = crate::contests::resolve_contest_window(
        state.organizer_window,
        state.window,
        state.typed_window,
    )
    .map(|(window, _)| window);
    match phase(effective, now) {
        Phase::Before(start) => {
            let until = (start - now).unsigned_abs();
            return until.clamp(Duration::from_secs(1), BEFORE_START_CHECK);
        }
        Phase::Over => return WINDOW_RECHECK,
        Phase::Open => {}
    }
    let result = scan(&Scan {
        full: !state.caught_up,
        ..*job
    });
    // A read that a stop cut short is not a read of the whole list.
    if job.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
        return state.wait;
    }
    let outcome = match result {
        Ok(new) => {
            tracing::info!(
                contest_id = job.contest_id,
                new,
                judge = job.judge.key(),
                "polled the judge"
            );
            state.wait = interval;
            state.caught_up = true;
            Some(ParticipantsOutcome::Known)
        }
        Err(error) => {
            tracing::warn!(
                contest_id = job.contest_id,
                %error,
                judge = job.judge.key(),
                "the judge poll failed"
            );
            state.wait = (state.wait * 2).min(max_wait);
            state.caught_up = false;
            // Only the judge's refusal is kept: a judge that is down says nothing about who took
            // part, so what was known stays.
            match error {
                WatchError::Judge(CodeforcesError::Refused(why)) => {
                    Some(ParticipantsOutcome::refused(&why))
                }
                _ => None,
            }
        }
    };
    if let Some(outcome) = outcome {
        let read = ParticipantsRead {
            judge: job.judge,
            contest_id: job.contest_id,
            last_success_at: None,
            read_at: now,
            outcome,
        };
        if let Err(error) = job.store.put_participants_read(job.organization, &read) {
            tracing::warn!(contest_id = job.contest_id, %error, "cannot keep the participants read");
        }
    }
    state.wait
}

/// Polls until `stop` is set: every `interval` while the contest runs and for six hours after it,
/// and after a failure the wait doubles up to `max_wait`, then goes back to `interval` after a
/// success. A failure is logged without the request, which carries the API key. What each read
/// found (the participants are known, or the judge refused) is kept.
pub fn run(
    client: &dyn Pages,
    store: &dyn Store,
    organization: &str,
    judge: JudgeKind,
    contest_id: u64,
    waits: (Duration, Duration),
    stop: &AtomicBool,
) {
    let mut state = Following::new(waits.0);
    while !stop.load(Ordering::Relaxed) {
        let job = Scan {
            client,
            store,
            organization,
            judge,
            contest_id,
            page_size: 100,
            pause: Duration::from_secs(2),
            full: false,
            stop: Some(stop),
        };
        let wait = follow_step(&job, waits, OffsetDateTime::now_utc(), &mut state);
        sleep_unless_stopped(wait, stop);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use crate::lock::Locked;
    use crate::store::{ParticipantsOutcome, ParticipantsRead};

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

    fn read(judge: &Scripted, max_pages: u64) -> Result<Roster, CodeforcesError> {
        participants(judge, 7, 2, Duration::ZERO, max_pages)
    }

    #[test]
    fn reads_every_page_to_the_short_one_and_names_each_handle_once() {
        let judge = Scripted::new(vec![
            page(&["ana", "Bob"], 2),
            page(&["bob", "cid"], 2),
            page(&["ANA"], 1),
        ]);
        let Roster::Known(found) = read(&judge, 10).expect("read") else {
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
        let Roster::Known(found) = read(&judge, 10).expect("read") else {
            panic!("known");
        };
        assert_eq!(found.handles, ["ana"]);
    }

    #[test]
    fn stops_at_the_page_cap_and_says_the_list_is_not_complete() {
        let judge = Scripted::new(vec![page(&["a", "b"], 2), page(&["c", "d"], 2)]);
        let Roster::Known(found) = read(&judge, 2).expect("read") else {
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
            Roster::Refused("contestId: You have no access to the contest".to_owned()),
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
            Roster::Refused(OTHER_CONTESTS.to_owned())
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
        let Roster::Refused(reason) = read(&judge, 10).expect("read") else {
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
        let Roster::Known(found) = read(&judge, 10).expect("read") else {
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
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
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

    /// A judge for the window tests: it counts page and window calls.
    struct Windowed {
        window: Result<Option<RoundWindow>, CodeforcesError>,
        page: Mutex<Option<Result<Page, CodeforcesError>>>,
        pages: Mutex<u32>,
        windows: Mutex<u32>,
    }

    impl Windowed {
        fn new(window: Option<RoundWindow>, page: Result<Page, CodeforcesError>) -> Self {
            Self {
                window: Ok(window),
                page: Mutex::new(Some(page)),
                pages: Mutex::default(),
                windows: Mutex::default(),
            }
        }
    }

    impl Pages for Windowed {
        fn page(&self, _: u64, _: u64, _: u64) -> Result<Page, CodeforcesError> {
            *self.pages.locked() += 1;
            self.page
                .locked()
                .take()
                .unwrap_or_else(|| Err(CodeforcesError::Request("asked again".to_owned())))
        }

        fn window(&self, _: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
            *self.windows.locked() += 1;
            match &self.window {
                Ok(window) => Ok(*window),
                Err(_) => Err(CodeforcesError::Refused("no access".to_owned())),
            }
        }
    }

    const START: i64 = 1_800_000_000;
    const LENGTH: i64 = 7200;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(START + seconds).expect("time")
    }

    fn window() -> Option<RoundWindow> {
        RoundWindow::from_seconds(START, LENGTH)
    }

    const EVERY: (Duration, Duration) = (Duration::from_secs(120), Duration::from_secs(600));

    fn step(
        judge: &Windowed,
        store: &dyn Store,
        state: &mut Following,
        now: OffsetDateTime,
    ) -> Duration {
        let stop = AtomicBool::new(false);
        let job = Scan {
            client: judge,
            store,
            organization: "o",
            judge: JudgeKind::Codeforces,
            contest_id: 7,
            page_size: 100,
            pause: Duration::ZERO,
            full: false,
            stop: Some(&stop),
        };
        follow_step(&job, EVERY, now, state)
    }

    fn kept(store: &crate::cosmos_fixture::TestCosmos) -> Option<ParticipantsRead> {
        store
            .participants_read("o", JudgeKind::Codeforces, 7)
            .expect("read")
    }

    #[test]
    fn the_phase_is_before_inside_or_after_the_window_and_six_hours() {
        let w = window();
        assert_eq!(phase(w, at(-60)), Phase::Before(at(0)));
        assert_eq!(phase(w, at(0)), Phase::Open);
        assert_eq!(
            phase(w, at(LENGTH + 5 * 3600)),
            Phase::Open,
            "five hours after"
        );
        assert_eq!(phase(w, at(LENGTH + 6 * 3600)), Phase::Over);
        assert_eq!(phase(None, at(0)), Phase::Open, "no window: read as before");
    }

    #[test]
    fn the_organizers_window_reopens_a_gym_after_its_scheduled_read_period() {
        let judge = Windowed::new(window(), page(&["ana"], 1));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        let start = at(LENGTH + 24 * 3600);
        let end = start + time::Duration::hours(1);
        let window = ck_protocol::ContestWindow {
            start: start.into(),
            end: end.into(),
        };
        store
            .put_profile(
                "o",
                crate::NewProfile {
                    id: "p".to_owned(),
                    name: "Gym".to_owned(),
                    settings: serde_json::json!({"contest_window": window}),
                    wallpaper: None,
                },
                start,
            )
            .expect("profile");
        store
            .put_contest(
                "o",
                &crate::Contest {
                    name: "Gym".to_owned(),
                    default_profile_id: Some("p".to_owned()),
                    rounds: vec![crate::Round {
                        judge: JudgeKind::Codeforces,
                        round_id: 7,
                    }],
                    notice_language: None,
                    starts_at: None,
                    ends_at: None,
                },
            )
            .expect("contest");
        assert_eq!(step(&judge, &store, &mut state, start), EVERY.0);
        assert_eq!(*judge.pages.locked(), 1);
        assert_eq!(*judge.windows.locked(), 0);
        assert_eq!(
            kept(&store).expect("a read is kept").outcome,
            ParticipantsOutcome::Known
        );
    }

    #[test]
    fn before_the_start_nothing_is_read_and_the_wait_ends_at_the_start() {
        let judge = Windowed::new(window(), page(&["ana"], 1));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        assert_eq!(
            step(&judge, &store, &mut state, at(-60)),
            Duration::from_secs(60)
        );
        assert_eq!(*judge.pages.locked(), 0);
        assert!(kept(&store).is_none());
        // A start far away is looked at again within five minutes: it may have been moved.
        assert_eq!(
            step(&judge, &store, &mut state, at(-86_400)),
            Duration::from_secs(300)
        );
    }

    #[test]
    fn inside_the_window_it_reads_and_keeps_that_the_participants_are_known() {
        let judge = Windowed::new(window(), page(&["ana"], 1));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        let wait = step(&judge, &store, &mut state, at(10));
        assert_eq!(wait, EVERY.0, "every two minutes");
        assert_eq!(
            store
                .judge_submissions("o", "codeforces", 7)
                .expect("rows")
                .len(),
            1
        );
        let read = kept(&store).expect("a read is kept");
        assert_eq!(read.outcome, ParticipantsOutcome::Known);
        assert_eq!(read.read_at, at(10));
    }

    #[test]
    fn after_six_hours_nothing_is_read_and_the_last_read_stays() {
        let judge = Windowed::new(window(), page(&["ana"], 1));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        step(&judge, &store, &mut state, at(10));
        let before = kept(&store);
        let wait = step(&judge, &store, &mut state, at(LENGTH + 6 * 3600 + 1));
        assert_eq!(*judge.pages.locked(), 1, "no page after the end");
        assert_eq!(wait, WINDOW_RECHECK);
        assert_eq!(kept(&store), before, "what was known stays");
    }

    #[test]
    fn a_refusal_is_kept_with_its_comment_and_the_wait_grows() {
        let judge = Windowed::new(
            window(),
            Err(CodeforcesError::Refused("contestId: no access".to_owned())),
        );
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        let wait = step(&judge, &store, &mut state, at(10));
        assert_eq!(wait, EVERY.0 * 2);
        assert_eq!(
            kept(&store).expect("kept").outcome,
            ParticipantsOutcome::refused("contestId: no access")
        );
    }

    #[test]
    fn a_judge_that_is_down_keeps_what_was_known_before() {
        let judge = Windowed::new(window(), Err(CodeforcesError::Request("down".to_owned())));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        store
            .put_participants_read(
                "o",
                &ParticipantsRead {
                    judge: JudgeKind::Codeforces,
                    contest_id: 7,
                    last_success_at: None,
                    read_at: at(0),
                    outcome: ParticipantsOutcome::Known,
                },
            )
            .expect("put");
        let mut state = Following::new(EVERY.0);
        step(&judge, &store, &mut state, at(10));
        assert_eq!(
            kept(&store).expect("kept").read_at,
            at(0),
            "down is not a refusal"
        );
    }

    #[test]
    fn a_refusal_after_a_known_read_replaces_it_and_a_later_success_replaces_that() {
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        let good = Windowed::new(window(), page(&["ana"], 1));
        step(&good, &store, &mut state, at(10));
        let refused = Windowed::new(window(), Err(CodeforcesError::Refused("gone".to_owned())));
        step(&refused, &store, &mut state, at(200));
        assert!(matches!(
            kept(&store).expect("kept").outcome,
            ParticipantsOutcome::Refused { .. }
        ));
        let again = Windowed::new(window(), page(&["ana"], 1));
        step(&again, &store, &mut state, at(400));
        assert_eq!(
            kept(&store).expect("kept").outcome,
            ParticipantsOutcome::Known
        );
    }

    #[test]
    fn a_window_the_judge_refuses_is_not_a_window_and_is_asked_again_later() {
        let mut judge = Windowed::new(None, page(&["ana"], 1));
        judge.window = Err(CodeforcesError::Refused("x".to_owned()));
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        step(&judge, &store, &mut state, at(10));
        assert_eq!(
            *judge.pages.locked(),
            1,
            "without a window it reads as it did"
        );
        step(&judge, &store, &mut state, at(100));
        assert_eq!(*judge.windows.locked(), 1, "not asked on every pass");
        step(&judge, &store, &mut state, at(10 + 601));
        assert_eq!(*judge.windows.locked(), 2);
    }

    #[test]
    fn a_read_cut_short_by_a_stop_keeps_no_state() {
        struct Stopping<'a>(&'a AtomicBool);
        impl Pages for Stopping<'_> {
            fn page(&self, _: u64, _: u64, _: u64) -> Result<Page, CodeforcesError> {
                self.0.store(true, Ordering::Relaxed);
                Ok(Page {
                    rows: Vec::new(),
                    raw: 0,
                })
            }
        }
        let stop = AtomicBool::new(false);
        let judge = Stopping(&stop);
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let job = Scan {
            client: &judge,
            store: &store,
            organization: "o",
            judge: JudgeKind::Codeforces,
            contest_id: 7,
            page_size: 100,
            pause: Duration::ZERO,
            full: false,
            stop: Some(&stop),
        };
        follow_step(&job, EVERY, at(10), &mut Following::new(EVERY.0));
        assert!(kept(&store).is_none());
    }

    #[test]
    fn rows_of_another_contest_are_refused_and_not_kept() {
        let mut stranger = row("stranger");
        stranger.contest_id = 8;
        let judge = Windowed::new(
            window(),
            Ok(Page {
                rows: vec![stranger],
                raw: 1,
            }),
        );
        let Some(store) = crate::cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let mut state = Following::new(EVERY.0);
        step(&judge, &store, &mut state, at(10));
        assert_eq!(
            store.judge_submissions("o", "codeforces", 8).expect("rows"),
            []
        );
        assert_eq!(
            store.judge_submissions("o", "codeforces", 7).expect("rows"),
            []
        );
        assert_eq!(
            kept(&store).expect("kept").outcome,
            ParticipantsOutcome::refused(OTHER_CONTESTS)
        );
    }
}
