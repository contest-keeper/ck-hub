//! The submissions of a stick, and whether the judge saw the same ones.
//!
//! The stick reports each submit it saw. The judge is asked for what the people who logged in on
//! the stick submitted in the contests the stick took part in. A judge submission that no stick
//! event explains is a suspect: it was made from somewhere else with the same account.

use std::collections::HashMap;

use ck_protocol::EventKind;
use serde::Serialize;
use serde_json::Value;
use time::{Duration, OffsetDateTime};

use crate::codeforces::{CodeforcesError, STATUS_PAGE};
use crate::evidence::{Evidence, WeakReason};
use crate::judge::{
    EventKey, JudgeKind, JudgeSubmission, SubmitEvent, submit_event, without_ranking_repeats,
};
use crate::matcher::match_with_evidence;
use crate::store::{BoundHandle, Round, StoredEvent};

/// How far apart the stick's report and the judge's clock may be for the same submit.
pub(crate) const WINDOW: Duration = Duration::seconds(30);
/// The answer of a kept-rows `Ask` for a contest no watcher reads.
pub(crate) const NOTHING_KEPT: &str = "no judge submissions are kept for the contest";
/// How long the judge has to show a submit the stick reported: its pages and the watcher's polls
/// are not instant, so a fresh submit is not yet a problem.
pub(crate) const GRACE: Duration = Duration::seconds(120);
/// The judge allows about one call every two seconds, so only the latest contests and people are
/// asked about.
const MAX_CONTESTS: usize = 8;
const MAX_HANDLES: usize = 8;
const MAX_ROWS: usize = 200;
/// How far before its arrival a report's own time is believed. A stick that was offline sends late;
/// a stick with a wrong clock must not pull weeks of an account's history into the comparison.
pub(crate) const MAX_LATE: Duration = Duration::hours(24);

#[derive(Debug, Serialize, PartialEq)]
pub struct SubmissionsView {
    /// The judge these are about, and where its pages are.
    pub kind: JudgeKind,
    pub site: &'static str,
    /// What the stick reported, newest first.
    pub submissions: Vec<StickSubmission>,
    /// What the judge says these people submitted since they logged in on the stick, newest first.
    pub judge: Vec<JudgeRow>,
    /// Judge submissions that are a problem: the stick did not report them, the code differs, or
    /// the time is off.
    pub suspect: usize,
    /// Submissions the stick reported and the judge never showed.
    pub not_on_judge: usize,
    pub contests: Vec<u64>,
    pub handles: Vec<String>,
    /// Why the judge's side is missing or incomplete, when it is.
    pub judge_note: Option<String>,
    /// The same for `VJudge`, when this stick was used there. The fields above are Codeforces.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vjudge: Option<Box<SubmissionsView>>,
    /// Problems and messages opened on the judges, marked by whether they concern the stick's
    /// contest. Set by the Hub on the top view only.
    pub activity: Vec<crate::account_watch::ActivityRow>,
    /// Everything the accounts used on the stick submitted on this judge, in any contest, newest
    /// first. Set by the Hub; empty when the judge gives no history.
    pub history: Vec<crate::account_watch::HistoryRow>,
    /// Said when the judge could not give the history of some account: the list may be short.
    pub history_note: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "separate facts the page reads"
)]
pub struct StickSubmission {
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    pub handle: Option<String>,
    pub contest_id: Option<u64>,
    pub problem: Option<String>,
    pub language: Option<String>,
    /// The start of the source's hash: enough to tell two sources apart, not to read one.
    pub source_sha256: Option<String>,
    pub source_bytes: Option<u64>,
    pub source_cut: bool,
    /// `false` when the stick saw the form refused, for example while the site asked for a check.
    pub accepted: bool,
    /// The judge's id the stick read for this submit.
    pub submission_id: Option<u64>,
    /// The judge shows this submit.
    pub on_judge: bool,
    /// The judge's id of that row; `None` when it has none (a `VJudge` ranking).
    pub judge_id: Option<u64>,
    /// The judge was asked and does not show it, long enough after the submit.
    pub not_on_judge: bool,
}

#[derive(Debug, Serialize, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "separate facts the page reads"
)]
pub struct JudgeRow {
    /// The judge's id; `None` for a `VJudge` ranking row.
    pub submission_id: Option<u64>,
    /// The id the stick read for the submit that explains this row.
    pub stick_submission_id: Option<u64>,
    pub contest_id: u64,
    pub problem: String,
    pub handles: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub submitted_at: OffsetDateTime,
    pub from_stick: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub weak_reasons: Vec<WeakReason>,
    /// Seconds between the stick's clock and the judge's, when a stick reported it.
    pub time_gap_s: Option<i64>,
    /// A stick reported it, but its time is further from the judge's than [`WINDOW`].
    pub time_off: bool,
    pub suspect: bool,
    /// Why it is a suspect, for the page to badge; `None` when it is not one.
    pub reason: Option<Reason>,
    pub detail: Option<String>,
    /// Made with an account that was signed in on this stick before another one took over: the
    /// stick no longer speaks for it, so it is listed apart and is not a suspect here. The contest
    /// page still checks it against every stick.
    pub earlier: bool,
    /// Another stick of the organization reported it, so it is not a suspect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_other_stick: Option<String>,
}

/// Why a judge submission does not match what the sticks reported.
#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// No stick reported it: made from somewhere else with the same account.
    NotReported,
    /// A stick reported it, but its time is not the judge's.
    TimeOff,
    /// A stick reported it with weak evidence.
    WeakMatch,
    /// Made with an account used on a stick, but in a contest that is not the stick's.
    OtherContest,
}

impl Reason {
    /// The reason of a row, and a sentence saying it (or notes attached to a matched row).
    #[must_use]
    pub fn of(
        from_stick: bool,
        time_off: bool,
        gap_s: Option<i64>,
        weak: &[WeakReason],
    ) -> (Option<Self>, Option<String>) {
        let has_suspect = WeakReason::any_suspect(weak);
        let (reason, mut detail) = match (from_stick, time_off) {
            (false, _) => (
                Some(Self::NotReported),
                Some(
                    "No stick reported this submission: it was made from somewhere else."
                        .to_owned(),
                ),
            ),
            (true, true) => (
                Some(Self::TimeOff),
                Some(format!(
                    "The stick reported it {} seconds away from the judge's time.",
                    gap_s.unwrap_or(0).abs()
                )),
            ),
            (true, false) if has_suspect => (Some(Self::WeakMatch), None),
            (true, false) => (None, None),
        };
        for why in weak {
            let text = detail.get_or_insert_with(String::new);
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(why.text());
        }
        (reason, detail)
    }
}

/// Handles are letters, digits and a few signs. Anything else is not asked about or linked to.
pub(crate) fn is_handle(text: &str) -> bool {
    (1..=24).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn text(payload: &Value, names: [&str; 2]) -> Option<String> {
    names
        .iter()
        .find_map(|name| payload.get(*name).and_then(Value::as_str))
        .map(|value| value.chars().take(64).collect())
}

fn contest_id(payload: &Value) -> Option<u64> {
    match payload.get("contest_id")? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// The contest in a Codeforces path like `/contest/2285/problem/A` or `/gym/105000/problem/A`.
fn contest_of_path(path: &str) -> Option<u64> {
    let rest = path
        .strip_prefix("/contest/")
        .or_else(|| path.strip_prefix("/gym/"))?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn stick_submission(
    item: &StoredEvent,
    on_judge: bool,
    judge_id: Option<u64>,
    not_on_judge: bool,
) -> StickSubmission {
    let payload = &item.event.payload;
    StickSubmission {
        received_at: item.received_at,
        handle: text(payload, ["handle", "username"]),
        contest_id: contest_id(payload),
        problem: text(payload, ["problem_index", "problem"]),
        language: text(payload, ["language", "language"]),
        source_sha256: text(payload, ["source_sha256", "source_sha256"])
            .map(|hash| hash.chars().take(12).collect()),
        source_bytes: payload.get("source_bytes").and_then(Value::as_u64),
        source_cut: payload.get("source_cut").and_then(Value::as_bool) == Some(true),
        accepted: payload.get("accepted").and_then(Value::as_bool) != Some(false),
        submission_id: payload.get("submission_id").and_then(Value::as_u64),
        on_judge,
        judge_id,
        not_on_judge,
    }
}

/// When what an event tells happened: the stick's time, so a report held through an outage does not
/// move the moment to its arrival, but never later than that arrival.
pub(crate) fn happened_at(item: &StoredEvent) -> OffsetDateTime {
    item.event
        .sent_at
        .as_offset_date_time()
        .clamp(item.received_at - MAX_LATE, item.received_at)
}

/// Accounts actually reported on this judge during this stick's assigned round.
pub(crate) fn roster_sightings(
    stored: &[StoredEvent],
    round: Round,
    (start, end): (OffsetDateTime, OffsetDateTime),
) -> Vec<BoundHandle> {
    let mut seen: Vec<_> = stored
        .iter()
        .filter_map(|item| {
            let at = happened_at(item);
            let event = &item.event;
            let source = event.kind;
            // Another judge or round's event cannot change this contest's roster.
            if !(start..end).contains(&at)
                || !matches!(source, EventKind::Login | EventKind::Submission)
                || crate::stick_sessions::weak_event(item.integrity.as_deref())
                || JudgeKind::of_payload(&event.payload) != Some(round.judge)
                || contest_id(&event.payload).is_some_and(|id| id != round.round_id)
            {
                return None;
            }
            let handle = text(&event.payload, ["handle", "username"]).filter(|h| is_handle(h))?;
            Some((
                at,
                item.received_at,
                &event.boot_id,
                event.seq,
                handle,
                source,
            ))
        })
        .collect();
    seen.sort_by(|a, b| (&a.0, &a.1, a.2, a.3).cmp(&(&b.0, &b.1, b.2, b.3)));
    seen.into_iter()
        .map(|(at, _, _, _, handle, source)| BoundHandle { handle, at, source })
        .collect()
}

/// The contest of a network entry for a page of a Codeforces contest or gym.
fn codeforces_contest(entry: &Value) -> Option<u64> {
    let host = entry.get("host").and_then(Value::as_str).unwrap_or("");
    let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
    host.starts_with("codeforces.com")
        .then(|| contest_of_path(path))
        .flatten()
}

/// A network payload cut to what [`who_and_where`] reads: the host and path of the entries that
/// name a Codeforces contest, in order.
pub(crate) fn slim_network(payload: &Value) -> Value {
    let entries: Vec<Value> = payload
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| codeforces_contest(entry).is_some())
        .map(|entry| serde_json::json!({ "host": entry["host"], "path": entry["path"] }))
        .collect();
    // Nothing to keep is no payload at all: the common case costs no allocation.
    if entries.is_empty() {
        Value::Null
    } else {
        serde_json::json!({ "entries": entries })
    }
}

/// The Codeforces contests the pages of a network payload belong to, each once.
pub(crate) fn network_contests(payload: &Value) -> Vec<u64> {
    let mut contests: Vec<u64> = payload
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(codeforces_contest)
        .collect();
    contests.sort_unstable();
    contests.dedup();
    contests
}

/// Who logged in on the stick, with when they first did, and the contests it was used in, the most
/// recent last.
fn who_and_where<'a>(
    stored: impl IntoIterator<Item = &'a StoredEvent>,
) -> (Vec<(String, OffsetDateTime)>, Vec<u64>) {
    let mut handles: Vec<(String, OffsetDateTime)> = Vec::new();
    let mut submission_contests: Vec<u64> = Vec::new();
    let mut network_contests: Vec<u64> = Vec::new();
    for item in stored {
        let payload = &item.event.payload;
        match item.event.kind {
            EventKind::Login | EventKind::Submission => {
                if let Some(handle) = text(payload, ["handle", "username"])
                    && is_handle(&handle)
                {
                    let at = happened_at(item);
                    // The first time a person was seen is what later submissions are compared from,
                    // while moving a re-seen handle to the end keeps active accounts under the cap.
                    match handles
                        .iter()
                        .position(|(known, _)| known.eq_ignore_ascii_case(&handle))
                    {
                        Some(index) => {
                            let (known, first) = handles.remove(index);
                            handles.push((known, first.min(at)));
                        }
                        None => handles.push((handle, at)),
                    }
                }
                if item.event.kind == EventKind::Submission
                    && let Some(contest) = contest_id(payload)
                {
                    submission_contests.retain(|known| *known != contest);
                    submission_contests.push(contest);
                    network_contests.retain(|known| *known != contest);
                }
            }
            EventKind::Network => {
                let Some(entries) = payload.get("entries").and_then(Value::as_array) else {
                    continue;
                };
                for entry in entries {
                    if let Some(contest) = codeforces_contest(entry)
                        && !submission_contests.contains(&contest)
                    {
                        network_contests.retain(|known| *known != contest);
                        network_contests.push(contest);
                    }
                }
            }
            _ => {}
        }
    }
    // Keep passive page loads before submission contests so `compared` (newest first, capped at
    // `MAX_CONTESTS`) never lets browsing evict a contest where the stick actually submitted.
    let mut contests = network_contests;
    contests.extend(submission_contests);
    (handles, contests)
}

/// Asks the judge for the submissions of a person in a contest.
pub type Ask<'a> = dyn Fn(u64, &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> + 'a;

/// What the judge was asked and answered for: the contests, the people and when.
#[derive(Clone, Copy)]
struct Asked<'a> {
    covered: &'a Covered,
    now: OffsetDateTime,
}

/// The part of a person's time in a contest that an answer from the judge speaks for: it has every
/// submission from `from` (or from the start) up to `to`, the newest one it showed. Past `to` the
/// answer proves nothing, because the judge may have been polled before the submit.
struct Coverage {
    from: Option<OffsetDateTime>,
    to: OffsetDateTime,
}

/// The coverage of each (contest, lowercase handle) the judge answered for.
type Covered = HashMap<(u64, String), Coverage>;

/// The submissions the stick reported, one per submit. `asked` is what the judge was asked and
/// answered for; a submit is "not on the judge" only inside it.
fn stick_submissions<'a>(
    stored: impl IntoIterator<Item = &'a StoredEvent>,
    events: &[SubmitEvent],
    explained: &HashMap<EventKey, Option<u64>>,
    asked: Option<Asked>,
) -> Vec<StickSubmission> {
    let mut submissions = Vec::new();
    for item in stored
        .into_iter()
        .filter(|s| s.event.kind == EventKind::Submission)
    {
        let key = (
            item.event.stick_id.as_str().to_owned(),
            item.event.boot_id.clone(),
            item.event.seq,
        );
        // An event the Hub cannot read as a submit (no contest, say) is listed without a verdict.
        let Some(event) = events.iter().find(|event| event.key == key) else {
            if submit_event(item).is_none() {
                submissions.push(stick_submission(item, false, None, false));
            }
            continue;
        };
        let found = explained.get(&key).copied();
        let not_on_judge = found.is_none()
            && event.accepted
            && asked.is_some_and(|asked| {
                asked.now - event.at > WINDOW + GRACE
                    && asked
                        .covered
                        .get(&(event.contest_id, event.handle.to_lowercase()))
                        .is_some_and(|covered| {
                            covered.from.is_none_or(|from| event.at - WINDOW >= from)
                                && covered.to - event.at >= WINDOW
                        })
            });
        submissions.push(stick_submission(
            item,
            found.is_some(),
            found.flatten(),
            not_on_judge,
        ));
    }
    submissions
}

/// Whether a stick's submit points at this judge row: by its id, or, for a ranking row, which has
/// none, by contest, person, problem and time.
fn names(event: &SubmitEvent, row: &JudgeSubmission) -> bool {
    match row.submission_id {
        Some(id) => event.submission_id == Some(id),
        None => {
            event.contest_id == row.contest_id
                && event.problem_index == row.problem_index
                && (event.at - row.submitted_at).abs() <= WINDOW
                && row
                    .handles
                    .iter()
                    .any(|handle| handle.eq_ignore_ascii_case(&event.handle))
        }
    }
}

/// Asks the judge for each person in each contest. The note says why the answer is missing or
/// incomplete, when it is.
fn ask_judge(
    label: &str,
    ask: Option<&Ask>,
    handles: &[(String, OffsetDateTime)],
    contests: &[u64],
    events: &[SubmitEvent],
) -> (Vec<JudgeSubmission>, Covered, Option<String>) {
    let mut covered = Covered::new();
    let mut note: Option<String> = None;
    let mut judged: Vec<JudgeSubmission> = Vec::new();
    match ask {
        None => {
            note = Some(
                "The judge is not configured on this Hub, so no comparison is made.".to_owned(),
            );
        }
        Some(_) if handles.is_empty() => {
            note = Some("No one has signed in on this stick yet.".to_owned());
        }
        Some(_) if contests.is_empty() => {
            note = Some(
                "No contest is known for this stick yet because no contest has been opened or submitted to from it."
                    .to_owned(),
            );
        }
        Some(ask) => {
            for contest in contests {
                for (handle, since) in handles {
                    match ask(*contest, handle) {
                        Ok(found) => {
                            let found = without_ranking_repeats(found);
                            let mine: Vec<&JudgeSubmission> = found
                                .iter()
                                .filter(|s| {
                                    s.handles.iter().any(|h| h.eq_ignore_ascii_case(handle))
                                })
                                .collect();
                            // A ranking (rows without an id) leaves submissions out, compile
                            // errors for one, so it never proves that one is missing.
                            if mine.iter().all(|s| s.submission_id.is_some())
                                && let Some(to) = mine.iter().map(|s| s.submitted_at).max()
                            {
                                // A full answer may have left older submissions out.
                                let full =
                                    u64::try_from(mine.len()).is_ok_and(|n| n >= STATUS_PAGE);
                                let from = full
                                    .then(|| mine.iter().map(|s| s.submitted_at).min())
                                    .flatten();
                                covered.insert(
                                    (*contest, handle.to_lowercase()),
                                    Coverage { from, to },
                                );
                            }
                            // Only what was submitted after the person logged in on this stick, and
                            // what a stick submit names (by id, or for a ranking row by problem and
                            // time) so a late login or a wrong stick clock does not hide the
                            // judge's own copy of it.
                            let bound = *since - Duration::seconds(120);
                            let wanted: Vec<JudgeSubmission> = mine
                                .into_iter()
                                .filter(|s| {
                                    s.submitted_at >= bound
                                        || events.iter().any(|event| names(event, s))
                                })
                                .cloned()
                                .collect();
                            judged.extend(wanted);
                        }
                        Err(error) => {
                            // The stick list asks for every stick at once; no watcher is not news.
                            if !matches!(&error, CodeforcesError::Request(why) if why == NOTHING_KEPT)
                            {
                                tracing::warn!(contest, %error, "the judge could not be asked");
                            }
                            note = Some(format!("{label} could not be asked just now."));
                        }
                    }
                }
            }
        }
    }
    (judged, covered, note)
}

/// What the stick reported and what the judge says, side by side. `ask` gets the submissions of a
/// person in a contest from the judge; `None` when no judge is set up.
#[cfg(test)]
fn view(stored: &[StoredEvent], ask: Option<&Ask>, now: OffsetDateTime) -> SubmissionsView {
    view_of(JudgeKind::Codeforces, stored, ask, now, &Evidence::new())
}

/// The events of a stick that say something about `kind`.
fn of_judge(kind: JudgeKind, all: &[StoredEvent]) -> Vec<&StoredEvent> {
    all.iter()
        .filter(|item| match item.event.kind {
            // What the proxy carried is the pages of codeforces.com.
            EventKind::Network => kind == JudgeKind::Codeforces,
            _ => JudgeKind::of_payload(&item.event.payload) == Some(kind),
        })
        .collect()
}

/// The people and contests a stick is compared on: the latest few, newest first.
fn compared<'a>(
    stored: impl IntoIterator<Item = &'a StoredEvent>,
) -> (Vec<(String, OffsetDateTime)>, Vec<u64>) {
    let (mut handles, mut contests) = who_and_where(stored);
    handles.reverse();
    handles.truncate(MAX_HANDLES);
    contests.reverse();
    contests.truncate(MAX_CONTESTS);
    (handles, contests)
}

/// Everyone who signed in, or submitted, on a stick with these events on this judge, in lower case.
pub(crate) fn people_of(kind: JudgeKind, all: &[StoredEvent]) -> impl Iterator<Item = String> {
    who_and_where(of_judge(kind, all))
        .0
        .into_iter()
        .map(|(handle, _)| handle.to_lowercase())
}

/// Every (handle, contest) of `kind` the comparison of this stick asks a judge about, so the
/// follower asks about the same ones.
pub(crate) fn pairs_of(kind: JudgeKind, all: &[StoredEvent]) -> Vec<(String, u64)> {
    let (handles, contests) = compared(of_judge(kind, all));
    handles
        .iter()
        .flat_map(|(handle, _)| contests.iter().map(|contest| (handle.clone(), *contest)))
        .collect()
}

/// [`view`] for one judge. Contest numbers repeat between judges, so only the events of this judge
/// are read.
pub(crate) fn view_of(
    kind: JudgeKind,
    all: &[StoredEvent],
    ask: Option<&Ask>,
    now: OffsetDateTime,
    evidence: &Evidence,
) -> SubmissionsView {
    view_with_grace(kind, all, ask, now, evidence).0
}

pub(crate) fn view_with_grace(
    kind: JudgeKind,
    all: &[StoredEvent],
    ask: Option<&Ask>,
    now: OffsetDateTime,
    evidence: &Evidence,
) -> (SubmissionsView, Option<OffsetDateTime>, usize) {
    let stored = of_judge(kind, all);
    let (handles, contests) = compared(stored.iter().copied());

    let all_events: Vec<SubmitEvent> = stored.iter().copied().filter_map(submit_event).collect();
    // A submission the stick saw refused cannot explain one on the judge.
    let events: Vec<SubmitEvent> = all_events
        .iter()
        .filter(|event| event.accepted)
        .cloned()
        .collect();
    let owned = ownership(&stored, &handles);
    let (mut judged, covered, note) = ask_judge(kind.label(), ask, &handles, &contests, &events);
    dedup_judged(&mut judged);

    let verdicts = match_with_evidence(&judged, &events, WINDOW, evidence);
    let by_key: HashMap<&EventKey, &SubmitEvent> =
        events.iter().map(|event| (&event.key, event)).collect();
    let mut explained: HashMap<EventKey, Option<u64>> = HashMap::new();
    let mut rows: Vec<JudgeRow> = Vec::new();
    for (submission, verdict) in judged.iter().zip(&verdicts) {
        if let Some(key) = verdict.key() {
            explained.insert(key.clone(), submission.submission_id);
        }
        let matched = verdict.key().and_then(|key| by_key.get(key).copied());
        let from_stick = matched.is_some();
        let gap = matched.map(|event| event.at - submission.submitted_at);
        let weak_reasons = verdict.weak_reasons();
        let time_gap_s = gap.map(Duration::whole_seconds);
        // An id that matches does not excuse a time that does not: both are checked, on the whole
        // duration, as the matcher does, not on the seconds shown.
        let time_off = gap.is_some_and(|gap| gap.abs() > WINDOW);
        let (reason, detail) = Reason::of(from_stick, time_off, time_gap_s, weak_reasons);
        rows.push(JudgeRow {
            submission_id: submission.submission_id,
            stick_submission_id: matched.and_then(|event| event.submission_id),
            contest_id: submission.contest_id,
            problem: submission.problem_index.clone(),
            handles: submission.handles.clone(),
            submitted_at: submission.submitted_at,
            from_stick,
            weak_reasons: weak_reasons.to_vec(),
            time_gap_s,
            time_off,
            suspect: reason.is_some(),
            reason,
            detail,
            earlier: false,
            from_other_stick: None,
        });
    }
    // An account belongs to the stick from its sign-in until another account signs in on it.
    // What a stick did not report, made after that, is not this stick's to judge.
    for row in &mut rows {
        if !row.from_stick
            && !row.handles.iter().any(|handle| {
                owned.iter().any(|w| {
                    w.handle.eq_ignore_ascii_case(handle)
                        && w.from <= row.submitted_at
                        && w.to.is_none_or(|to| row.submitted_at < to)
                })
            })
        {
            row.earlier = true;
            row.suspect = false;
            row.reason = None;
            row.detail = None;
        }
    }
    let suspect = rows.iter().filter(|r| r.suspect).count();
    // The cached stick list tracks disagreements with the judge. Evidence weight also depends
    // on continuity data that can change without a new submission or a fresh judge read.
    let disagreements = rows
        .iter()
        .filter(|r| !r.earlier && (r.time_off || !r.from_stick))
        .count();
    rows.sort_by_key(|row| std::cmp::Reverse(row.submitted_at));
    rows.truncate(MAX_ROWS);

    let mut submissions = stick_submissions(
        stored.iter().copied(),
        &all_events,
        &explained,
        ask.is_some().then_some(Asked {
            covered: &covered,
            now,
        }),
    );
    let not_on_judge = submissions.iter().filter(|s| s.not_on_judge).count();
    submissions.reverse();
    submissions.truncate(MAX_ROWS);

    let next_grace_at = ask
        .is_some()
        .then(|| next_grace_deadline(&events, &explained, &covered, now))
        .flatten();
    let view = SubmissionsView {
        kind,
        site: kind.site(),
        vjudge: None,
        activity: Vec::new(),
        history: Vec::new(),
        history_note: None,
        submissions,
        judge: rows,
        suspect,
        not_on_judge,
        contests,
        handles: handles.into_iter().map(|(handle, _)| handle).collect(),
        judge_note: note,
    };
    (view, next_grace_at, disagreements + not_on_judge)
}

/// When an account was the one signed in on the stick: from its sign-in until another account
/// signed in. One that was only seen submitting has no sign-in to end, so it holds from then on.
struct Owned {
    handle: String,
    from: OffsetDateTime,
    to: Option<OffsetDateTime>,
}

/// Each judge is read on its own, so an account on another judge does not end this one's.
fn ownership(stored: &[&StoredEvent], handles: &[(String, OffsetDateTime)]) -> Vec<Owned> {
    let mut logins: Vec<(OffsetDateTime, String)> = stored
        .iter()
        .filter(|item| item.event.kind == EventKind::Login)
        .filter_map(|item| {
            let handle =
                text(&item.event.payload, ["handle", "username"]).filter(|h| is_handle(h))?;
            Some((happened_at(item), handle))
        })
        .collect();
    logins.sort();
    let mut owned: Vec<Owned> = Vec::new();
    for (at, handle) in logins {
        let current = owned.last_mut().filter(|last| last.to.is_none());
        if current
            .as_ref()
            .is_some_and(|last| last.handle.eq_ignore_ascii_case(&handle))
        {
            continue;
        }
        if let Some(last) = current {
            last.to = Some(at);
        }
        owned.push(Owned {
            handle,
            from: at,
            to: None,
        });
    }
    for (handle, first) in handles {
        if !owned.iter().any(|w| w.handle.eq_ignore_ascii_case(handle)) {
            owned.push(Owned {
                handle: handle.clone(),
                from: *first,
                to: None,
            });
        }
    }
    owned
}

/// A judge submission no event of this stick explains, but one of another stick of the organization
/// does: it is not the stick's suspect, and the page says where it came from.
pub(crate) fn credit_other_sticks(view: &mut SubmissionsView, others: &[SubmitEvent]) {
    for row in view.judge.iter_mut().filter(|row| !row.from_stick) {
        let found = others.iter().find(|event| {
            event.contest_id == row.contest_id
                && match row.submission_id {
                    Some(id) => event.submission_id == Some(id),
                    None => {
                        event.problem_index == row.problem
                            && (event.at - row.submitted_at).abs() <= WINDOW
                    }
                }
                && row
                    .handles
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&event.handle))
        });
        let Some(event) = found else { continue };
        if row.suspect {
            view.suspect -= 1;
        }
        row.suspect = false;
        row.reason = None;
        row.detail = Some(format!("Submitted from stick {}", event.key.0));
        row.from_other_stick = Some(event.key.0.clone());
    }
}

/// Earliest instant at which an unexplained covered submission will pass its grace window.
fn next_grace_deadline(
    events: &[SubmitEvent],
    explained: &HashMap<EventKey, Option<u64>>,
    covered: &HashMap<(u64, String), Coverage>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    events
        .iter()
        .filter(|event| {
            !explained.contains_key(&event.key)
                && now - event.at <= WINDOW + GRACE
                && covered
                    .get(&(event.contest_id, event.handle.to_lowercase()))
                    .is_some_and(|c| {
                        c.from.is_none_or(|from| event.at - WINDOW >= from)
                            && c.to - event.at >= WINDOW
                    })
        })
        .map(|event| event.at + WINDOW + GRACE)
        .min()
}

/// Sort judge rows deterministically and collapse duplicate rows.
fn dedup_judged(judged: &mut Vec<JudgeSubmission>) {
    judged.sort_by(|a, b| {
        (
            a.contest_id,
            a.submission_id,
            a.submitted_at,
            &a.problem_index,
            &a.handles,
        )
            .cmp(&(
                b.contest_id,
                b.submission_id,
                b.submitted_at,
                &b.problem_index,
                &b.handles,
            ))
    });
    // Two rows without an id are one only when they say the same in everything.
    judged.dedup_by(|a, b| {
        a.contest_id == b.contest_id
            && a.submission_id == b.submission_id
            && (a.submission_id.is_some() || a == b)
    });
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, FIRST_PREV_HASH, StickId};
    use serde_json::json;

    use super::*;

    /// The stick sends the network payload: slimming any shape of it never panics and keeps exactly
    /// the Codeforces contests the full payload names, in order.
    #[test]
    fn slimming_hostile_network_payloads_keeps_their_contests() {
        let contests = |payload: &Value| -> Vec<u64> {
            payload
                .get("entries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(codeforces_contest)
                .collect()
        };
        let long = "é".repeat(300);
        let payloads = [
            json!(null),
            json!("text"),
            json!(7),
            json!([1, 2]),
            json!({}),
            json!({"entries": "not a list"}),
            json!({"entries": {"host": "codeforces.com", "path": "/contest/1"}}),
            json!({"entries": [1, null, "x", [], {}]}),
            json!({"entries": [
                {"host": 5, "path": "/contest/2"},
                {"host": "codeforces.com", "path": 3},
                {"host": "codeforces.com"},
                {"host": "codeforces.com", "path": "/contest/99999999999999999999999"},
                {"host": long, "path": long},
                {"host": format!("codeforces.com{long}"), "path": format!("/gym/104{long}")},
                {"host": "codeforces.com", "path": "/contest/1900/problem/A"},
                {"host": "codeforces.com:443", "path": "/contest/1901"},
            ]}),
        ];
        for payload in &payloads {
            let slim = slim_network(payload);
            assert_eq!(contests(&slim), contests(payload), "{payload}");
        }
        assert_eq!(contests(&slim_network(&payloads[8])), [104, 1900, 1901]);
    }

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds).expect("time")
    }

    fn stored(seq: u64, seconds: i64, kind: EventKind, payload: Value) -> StoredEvent {
        StoredEvent {
            received_at: at(seconds),
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: at(seconds).into(),
                kind,
                payload,
            },
        }
    }

    fn login(seconds: i64) -> StoredEvent {
        stored(
            1,
            seconds,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "ana"}),
        )
    }

    fn submit(seq: u64, seconds: i64, problem: &str, accepted: bool) -> StoredEvent {
        stored(
            seq,
            seconds,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": "2285",
                   "problem": problem, "language": "91", "source_sha256": "abcdef0123456789abcdef",
                   "source_bytes": 120, "accepted": accepted}),
        )
    }

    #[test]
    fn roster_sightings_start_with_the_first_in_window_report_for_this_round() {
        let mut first = submit(2, 20, "A", true);
        first.event.payload["username"] = json!("Decoy");
        let later = stored(3, 25, EventKind::Login, json!({"username": "real"}));
        let repeated = stored(4, 28, EventKind::Login, json!({"username": "DECOY"}));
        let mut unrelated = submit(5, 12, "A", true);
        unrelated.event.payload["contest_id"] = json!(777);
        let wrong_judge = stored(
            6,
            14,
            EventKind::Login,
            json!({"platform": "vjudge", "username": "different"}),
        );
        let events = [
            later,
            first,
            repeated,
            login(0),
            unrelated,
            wrong_judge,
            login(40),
        ];
        let round = Round {
            judge: JudgeKind::Codeforces,
            round_id: 2285,
        };
        let seen = roster_sightings(&events, round, (at(10), at(40)));
        assert_eq!(
            seen.iter()
                .map(|s| (s.handle.as_str(), s.at, s.source))
                .collect::<Vec<_>>(),
            [
                ("Decoy", at(20), EventKind::Submission),
                ("real", at(25), EventKind::Login),
                ("DECOY", at(28), EventKind::Login),
            ],
        );
    }

    fn judged(id: u64, problem: &str, seconds: i64) -> JudgeSubmission {
        JudgeSubmission {
            submission_id: Some(id),
            contest_id: 2285,
            handles: vec!["Ana".to_owned()],
            problem_index: problem.to_owned(),
            submitted_at: at(seconds),
        }
    }

    fn login_as(seq: u64, seconds: i64, handle: &str) -> StoredEvent {
        stored(
            seq,
            seconds,
            EventKind::Login,
            json!({"platform": "codeforces", "username": handle}),
        )
    }

    #[test]
    fn what_an_account_submits_after_another_signed_in_is_earlier_not_suspect() {
        let stored = vec![login_as(1, 0, "ana"), login_as(2, 1000, "bob")];
        let ask = |_: u64, handle: &str| {
            Ok(if handle == "ana" {
                vec![judged(1, "A", 500), judged(2, "B", 2000)]
            } else {
                Vec::new()
            })
        };
        let mut stored = stored;
        stored.push(submit(3, 100, "A", true));
        let seen = view(&stored, Some(&ask), at(10_000));
        let row = |id| {
            seen.judge
                .iter()
                .find(|r| r.submission_id == Some(id))
                .expect("row")
        };
        assert!(row(2).earlier && !row(2).suspect, "after bob signed in");
        assert!(!row(1).earlier && row(1).suspect, "while ana was signed in");
        assert_eq!(seen.suspect, 1);
    }

    #[test]
    fn another_sticks_report_clears_the_suspect_and_names_the_stick() {
        let stored = vec![login(0), submit(2, 100, "A", true)];
        let ask = |_: u64, _: &str| Ok(vec![judged(30, "C", 400), judged(31, "D", 500)]);
        let mut seen = view(&stored, Some(&ask), at(10_000));
        assert_eq!(seen.suspect, 2);
        let other = SubmitEvent {
            key: ("aaaa1111".to_owned(), "boot".to_owned(), 1),
            judge: JudgeKind::Codeforces,
            handle: "ana".to_owned(),
            contest_id: 2285,
            problem_index: "C".to_owned(),
            at: at(400),
            submission_id: Some(30),
            accepted: true,
            online_keyed: false,
            cloned: false,
        };
        credit_other_sticks(&mut seen, &[other]);
        let row = |id| {
            seen.judge
                .iter()
                .find(|r| r.submission_id == Some(id))
                .expect("row")
        };
        assert_eq!(
            row(30).detail.as_deref(),
            Some("Submitted from stick aaaa1111")
        );
        assert!(
            !row(30).suspect && row(31).suspect,
            "only the one a stick reported"
        );
        assert_eq!(seen.suspect, 1);
    }

    #[test]
    fn a_missing_report_and_a_weak_match_are_both_suspect() {
        let stored = vec![
            login(0),
            submit(2, 100, "A", true),
            submit(3, 110, "A", false),
        ];
        let ask = |contest: u64, handle: &str| {
            assert_eq!((contest, handle), (2285, "ana"));
            Ok(vec![
                judged(30, "C", 400),
                judged(20, "A", 102),
                judged(5, "A", -3600),
            ])
        };
        let seen = view(&stored, Some(&ask), at(10_000));
        assert_eq!(seen.handles, ["ana"]);
        assert_eq!(seen.contests, [2285]);
        assert_eq!(
            seen.judge.len(),
            2,
            "what came before the login is not compared"
        );
        assert_eq!(seen.judge[0].submission_id, Some(30));
        assert!(seen.judge[0].suspect);
        assert_eq!(seen.judge[1].submission_id, Some(20));
        assert!(seen.judge[1].from_stick);
        assert_eq!(seen.judge[1].reason, Some(Reason::WeakMatch));
        assert_eq!(seen.suspect, 2);
        assert_eq!(seen.judge_note, None);

        // The stick's list: newest first, the refused one has no judge counterpart.
        assert_eq!(seen.submissions.len(), 2);
        assert!(!seen.submissions[0].accepted);
        assert_eq!(seen.submissions[0].judge_id, None);
        assert_eq!(seen.submissions[1].judge_id, Some(20));
        assert_eq!(
            seen.submissions[1].source_sha256.as_deref(),
            Some("abcdef012345")
        );
        assert_eq!(seen.submissions[1].contest_id, Some(2285));
    }

    fn submit_with_id(seq: u64, seconds: i64, problem: &str, id: Option<u64>) -> StoredEvent {
        stored(
            seq,
            seconds,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": "2285",
                   "problem": problem, "accepted": true, "submission_id": id}),
        )
    }

    #[test]
    fn a_login_that_arrives_late_still_covers_what_was_submitted_during_the_outage() {
        // Signed in at 0, offline, delivered an hour later.
        let mut held = [login(0), submit(2, 2000, "A", true)];
        for report in &mut held {
            report.received_at = at(3600);
        }
        let ask = |_: u64, _: &str| Ok(vec![judged(30, "C", 600)]);
        let seen = view(&held, Some(&ask), at(10_000));
        assert_eq!(seen.judge.len(), 1);
        assert!(seen.judge[0].suspect, "no stick reported it");

        // A clock far in the past reaches back one day and no further.
        let mut wrong_clock = login(-30 * 86_400);
        wrong_clock.received_at = at(0);
        let ask = |_: u64, _: &str| Ok(vec![judged(1, "A", -2 * 86_400)]);
        let seen = view(
            &[wrong_clock, submit(2, 100, "A", true)],
            Some(&ask),
            at(10_000),
        );
        assert_eq!(seen.judge, []);
    }

    #[test]
    fn an_id_that_matches_with_a_time_that_does_not_is_a_problem() {
        let stored = vec![login(0), submit_with_id(2, 100, "A", Some(20))];
        let ask = |_: u64, _: &str| Ok(vec![judged(20, "A", 100 + 300)]);
        let seen = view(&stored, Some(&ask), at(10_000));
        assert!(seen.judge[0].from_stick, "the id matched");
        assert!(seen.judge[0].time_off);
        assert_eq!(seen.judge[0].time_gap_s, Some(-300));
        assert!(seen.judge[0].suspect);
        assert_eq!(seen.suspect, 1);
    }

    #[test]
    fn a_submit_the_judge_never_shows_is_a_problem_only_after_the_grace_and_only_when_covered() {
        let stored = vec![login(0), submit_with_id(2, 100, "A", None)];
        // The judge's newest submission of this person is well after the submit, so the answer
        // reaches past it and the missing one is a real absence.
        let ask = |_: u64, _: &str| Ok(vec![judged(7, "B", 400)]);
        let fresh = view(&stored, Some(&ask), at(100 + 60));
        assert_eq!(fresh.not_on_judge, 0, "the judge has had no time yet");
        let late = view(&stored, Some(&ask), at(10_000));
        assert_eq!(late.not_on_judge, 1);
        assert!(late.submissions[0].not_on_judge);
        // When the judge could not be asked, nothing is claimed about it.
        let down = |_: u64, _: &str| Err(CodeforcesError::Request(NOTHING_KEPT.to_owned()));
        let unknown = view(&stored, Some(&down), at(10_000));
        assert_eq!(unknown.not_on_judge, 0);
    }

    #[test]
    fn an_answer_that_stops_before_the_submit_proves_nothing() {
        let stored = vec![login(0), submit_with_id(2, 100, "A", None)];
        // The newest judge submission is older than the submit: the judge may simply not have been
        // read since.
        let behind = |_: u64, _: &str| Ok(vec![judged(7, "B", 50)]);
        assert_eq!(view(&stored, Some(&behind), at(10_000)).not_on_judge, 0);
        let empty = |_: u64, _: &str| Ok(vec![]);
        assert_eq!(view(&stored, Some(&empty), at(10_000)).not_on_judge, 0);
    }

    #[test]
    fn a_ranking_row_confirms_a_submit_that_has_an_id_and_proves_no_absence() {
        let stored = vec![
            login(0),
            submit_with_id(2, 100, "A", Some(900)),
            submit_with_id(3, 200, "B", Some(901)),
        ];
        let ranked = |problem: &str, seconds| JudgeSubmission {
            submission_id: None,
            ..judged(0, problem, seconds)
        };
        let ask = |_: u64, _: &str| Ok(vec![ranked("A", 101), ranked("C", 900)]);
        let seen = view(&stored, Some(&ask), at(10_000));
        let a = &seen.submissions[1];
        assert!(a.on_judge);
        assert_eq!((a.submission_id, a.judge_id), (Some(900), None));
        assert!(!seen.submissions[0].on_judge);
        assert_eq!(seen.not_on_judge, 0, "a ranking leaves submissions out");
        assert_eq!(seen.suspect, 2, "one missing report and one weak match");
        assert_eq!(seen.judge[1].stick_submission_id, Some(900));
    }

    #[test]
    fn a_ranking_row_before_the_login_time_is_kept_when_a_submit_points_at_it() {
        // The judge's clock puts the submit long before the stick's login time.
        let mut sent = submit_with_id(2, 100, "A", Some(900));
        sent.event.payload["judge_time_ms"] = json!((at(-1000).unix_timestamp()) * 1000);
        let ranked = |problem: &str| JudgeSubmission {
            submission_id: None,
            ..judged(0, problem, -1000)
        };
        let ask = |_: u64, _: &str| Ok(vec![ranked("A"), ranked("B")]);
        let seen = view(&[login(0), sent], Some(&ask), at(10_000));
        assert!(seen.submissions[0].on_judge);
        assert_eq!(
            seen.judge.len(),
            1,
            "an unrelated earlier row stays left out"
        );
    }

    #[test]
    fn a_full_page_may_have_left_older_submissions_out() {
        let stored = vec![login(0), submit_with_id(2, 100, "A", None)];
        let full = |_: u64, _: &str| {
            Ok((0..STATUS_PAGE)
                .map(|n| judged(1000 + n, "B", 200 + i64::try_from(n).expect("small")))
                .collect())
        };
        let seen = view(&stored, Some(&full), at(10_000));
        assert_eq!(seen.not_on_judge, 0, "older than the page, so unknown");
    }

    #[test]
    fn one_contest_that_cannot_be_asked_does_not_hide_the_absence_in_another() {
        let other = stored(
            3,
            120,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": "77",
                   "problem": "A", "accepted": true}),
        );
        let stored = vec![login(0), submit_with_id(2, 100, "A", None), other];
        let ask = |contest: u64, _: &str| {
            if contest == 2285 {
                Ok(vec![judged(7, "B", 400)])
            } else {
                Err(CodeforcesError::Request(NOTHING_KEPT.to_owned()))
            }
        };
        let seen = view(&stored, Some(&ask), at(10_000));
        assert_eq!(seen.not_on_judge, 1);
        assert!(
            seen.judge_note.is_some(),
            "the failed contest is still told"
        );
    }

    #[test]
    fn a_late_login_does_not_hide_the_judge_copy_of_a_submit_that_names_it() {
        // The login reached the Hub long after the submit, so the judge row is before the login-time
        // bound; the stick's own id for it keeps it.
        let stored = vec![login(5_000), submit_with_id(2, 100, "A", Some(900))];
        let ask = |_: u64, _: &str| Ok(vec![judged(900, "A", 100)]);
        let seen = view(&stored, Some(&ask), at(10_000));
        assert_eq!(seen.submissions[0].judge_id, Some(900));
        assert_eq!(seen.not_on_judge, 0);
    }

    #[test]
    fn a_contest_number_on_two_judges_is_two_contests() {
        let vjudge = |seq: u64, kind: EventKind, extra: Value| {
            let mut payload = json!({"platform": "vjudge", "username": "ana"});
            payload
                .as_object_mut()
                .expect("object")
                .extend(extra.as_object().expect("object").clone());
            stored(seq, 100, kind, payload)
        };
        let events = vec![
            login(0),
            submit(2, 100, "A", true),
            vjudge(3, EventKind::Login, json!({})),
            vjudge(
                4,
                EventKind::Submission,
                json!({"contest_id": "2285", "problem": "C", "accepted": true,
                       "submission_id": 77, "judge_time_ms": 1_800_000_100_000_i64}),
            ),
        ];
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |contest: u64, handle: &str| {
            asked.borrow_mut().push((contest, handle.to_owned()));
            Ok(vec![JudgeSubmission {
                submission_id: Some(77),
                contest_id: 2285,
                handles: vec!["ana".to_owned()],
                problem_index: "C".to_owned(),
                submitted_at: at(100),
            }])
        };
        let seen = view_of(
            JudgeKind::Vjudge,
            &events,
            Some(&ask),
            at(10_000),
            &Evidence::new(),
        );
        assert_eq!(seen.kind, JudgeKind::Vjudge);
        assert_eq!(
            seen.submissions.len(),
            1,
            "the Codeforces submit is not VJudge's"
        );
        assert_eq!(seen.submissions[0].judge_id, Some(77));
        assert_eq!(seen.suspect, 1);
        assert!(
            !seen.judge[0].time_off,
            "the judge's own time agrees exactly"
        );
        assert_eq!(seen.judge[0].time_gap_s, Some(0));
        // The Codeforces view of the same stick does not see the VJudge submit.
        let codeforces = view(&events, Some(&ask), at(10_000));
        assert_eq!(codeforces.submissions.len(), 1);
        assert_eq!(codeforces.submissions[0].problem.as_deref(), Some("A"));
    }

    #[test]
    fn the_contest_is_found_in_the_pages_opened_and_a_login_alone_is_enough_to_ask() {
        let pages = stored(
            2,
            50,
            EventKind::Network,
            json!({"entries": [{"host": "codeforces.com:443", "path": "/contest/1900/problem/B"},
                               {"host": "example.org", "path": "/contest/77/x"}]}),
        );
        let ask = |contest: u64, _: &str| {
            assert_eq!(contest, 1900);
            Ok(vec![])
        };
        let seen = view(&[login(0), pages], Some(&ask), at(10_000));
        assert_eq!(seen.contests, [1900]);
        assert_eq!(seen.submissions.len(), 0);
    }

    #[test]
    fn it_says_why_nothing_is_compared() {
        let none = view(&[login(0)], None, at(10_000));
        assert!(none.judge_note.expect("a note").contains("not configured"));
        let ask = |_: u64, _: &str| Ok(vec![]);
        let nobody = view(&[], Some(&ask), at(10_000));
        assert!(
            nobody
                .judge_note
                .expect("a note")
                .contains("No one has signed in")
        );
        let no_contest = view(&[login(0)], Some(&ask), at(10_000));
        assert!(
            no_contest
                .judge_note
                .expect("a note")
                .contains("No contest")
        );
        let failing = |_: u64, _: &str| Err(CodeforcesError::Request("down".to_owned()));
        let down = view(
            &[login(0), submit(2, 5, "A", true)],
            Some(&failing),
            at(10_000),
        );
        assert!(
            down.judge_note
                .expect("a note")
                .contains("could not be asked")
        );
        assert_eq!(down.submissions.len(), 1);
    }

    #[test]
    fn only_plain_handles_are_asked_about() {
        let odd = stored(1, 0, EventKind::Login, json!({"username": "a b&c=d"}));
        let ask = |_: u64, _: &str| -> Result<Vec<JudgeSubmission>, CodeforcesError> {
            panic!("must not be asked")
        };
        let seen = view(&[odd], Some(&ask), at(10_000));
        assert_eq!(seen.handles.len(), 0);
    }

    #[test]
    fn handles_merge_case_insensitively_and_network_pages_never_evict_submission_contests() {
        let mut events = vec![
            stored(
                1,
                0,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "Ana"}),
            ),
            stored(
                2,
                10,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "ana"}),
            ),
            submit(3, 20, "A", true),
        ];
        // Open more than `MAX_CONTESTS` passive gym/contest pages afterwards.
        for offset in 0..10_u64 {
            let path = if offset % 2 == 0 {
                format!("/gym/{}/problem/A", 105_000 + offset)
            } else {
                format!("/contest/{}/problem/A", 3000 + offset)
            };
            events.push(stored(
                4 + offset,
                30 + i64::try_from(offset).expect("small"),
                EventKind::Network,
                json!({"entries": [{"host": "codeforces.com", "path": path}]}),
            ));
        }
        let (handles, contests) = compared(&events);
        assert_eq!(handles.len(), 1);
        assert_eq!(handles[0].0, "Ana");
        assert_eq!(handles[0].1, at(0));

        // Logging in with a case variant after 8 other handles keeps Ana in the compared window
        // with her original spelling and earliest timestamp.
        let mut sequence = vec![stored(
            1,
            0,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "Ana"}),
        )];
        for i in 0..8_u64 {
            sequence.push(stored(
                2 + i,
                1 + i64::try_from(i).expect("small"),
                EventKind::Login,
                json!({"platform": "codeforces", "username": format!("user_{i}")}),
            ));
        }
        sequence.push(stored(
            10,
            20,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": "2285",
                   "problem": "A", "accepted": true}),
        ));
        let (promoted_handles, _) = compared(&sequence);
        assert_eq!(promoted_handles.len(), MAX_HANDLES);
        assert_eq!(promoted_handles[0], ("Ana".to_owned(), at(0)));
        assert_eq!(contests.len(), MAX_CONTESTS);
        assert_eq!(contests[0], 2285, "submission contest stays first");
        assert!(
            contests.contains(&105_008),
            "gym contest is parsed from /gym/<id>"
        );
    }
}
