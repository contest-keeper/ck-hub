//! What the Hub knows about a judge and about what sticks said they submitted.

use ck_protocol::EventKind;
use time::OffsetDateTime;

use crate::store::StoredEvent;
use crate::submissions::MAX_LATE;

/// A submission as the judge reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeSubmission {
    /// The judge's id of the submission; `None` for a row of a `VJudge` ranking, which has none.
    pub submission_id: Option<u64>,
    pub contest_id: u64,
    /// Every member. A team submission has several; handles compare without regard to case.
    pub handles: Vec<String>,
    pub problem_index: String,
    pub submitted_at: OffsetDateTime,
}

/// When a judge's contest runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct RoundWindow {
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub end: OffsetDateTime,
}

impl RoundWindow {
    /// `None` when the judge's numbers do not make a window: a start or length out of range, or a
    /// length that is not positive.
    #[must_use]
    pub fn from_seconds(start: i64, length: i64) -> Option<Self> {
        if length <= 0 {
            return None;
        }
        Some(Self {
            start: OffsetDateTime::from_unix_timestamp(start).ok()?,
            end: OffsetDateTime::from_unix_timestamp(start.checked_add(length)?).ok()?,
        })
    }
}

/// How far apart the two `VJudge` lists may put one submission.
const SAME_ROW: time::Duration = time::Duration::seconds(2);

/// Leaves out the ranking rows that are a row with an id again: a contest whose status list opens
/// after its ranking was kept would otherwise show each submission twice, one of them as a suspect.
/// One row with an id takes away one ranking row, never more, so no submission is lost.
#[must_use]
pub fn without_ranking_repeats(mut rows: Vec<JudgeSubmission>) -> Vec<JudgeSubmission> {
    let known: Vec<JudgeSubmission> = rows
        .iter()
        .filter(|s| s.submission_id.is_some())
        .cloned()
        .collect();
    let mut taken = vec![false; known.len()];
    rows.retain(|row| {
        if row.submission_id.is_some() {
            return true;
        }
        let same = known.iter().zip(&mut taken).find(|(other, taken)| {
            !**taken
                && other.contest_id == row.contest_id
                && other.problem_index == row.problem_index
                && (other.submitted_at - row.submitted_at).abs() <= SAME_ROW
                && other
                    .handles
                    .iter()
                    .any(|a| row.handles.iter().any(|b| a.eq_ignore_ascii_case(b)))
        });
        match same {
            Some((_, taken)) => {
                *taken = true;
                false
            }
            None => true,
        }
    });
    rows
}

/// A judge the Hub follows. Contest numbers repeat between judges, so everything that is kept or
/// compared is told apart by this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JudgeKind {
    Codeforces,
    Vjudge,
}

impl JudgeKind {
    pub const ALL: [Self; 2] = [Self::Codeforces, Self::Vjudge];

    /// The word the stick puts in its events and the store keeps with a judge's submissions.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Codeforces => "codeforces",
            Self::Vjudge => "vjudge",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Codeforces => "Codeforces",
            Self::Vjudge => "VJudge",
        }
    }

    /// Where the judge's pages are. The Hub page builds its links from this, so no address is
    /// written in the page itself.
    #[must_use]
    pub const fn site(self) -> &'static str {
        match self {
            Self::Codeforces => "https://codeforces.com",
            Self::Vjudge => "https://vjudge.net",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    /// The judge an event of a stick is about. An event without one is an old Codeforces one.
    #[must_use]
    pub fn of_payload(payload: &serde_json::Value) -> Option<Self> {
        match ["judge", "platform"]
            .iter()
            .find_map(|name| payload.get(*name).and_then(serde_json::Value::as_str))
        {
            Some(key) => Self::from_key(key),
            None => Some(Self::Codeforces),
        }
    }
}

/// Identifies a stick event: stick, boot and sequence number.
pub type EventKey = (String, String, u64);

/// A stick's report that a contestant submitted to a judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitEvent {
    pub key: EventKey,
    pub judge: JudgeKind,
    pub handle: String,
    pub contest_id: u64,
    pub problem_index: String,
    /// The judge's own time for the submit when the stick read it (`judge_time_ms`, `VJudge`), else
    /// the stick's clock.
    pub at: OffsetDateTime,
    pub submission_id: Option<u64>,
    /// `false` when the stick saw the site refuse the form, so this submit explains no judge one.
    pub accepted: bool,
    pub(crate) online_keyed: bool,
    pub(crate) cloned: bool,
}

/// Reads a submit event of a judge the Hub follows. Anything else, or a payload that lacks a field, is `None`:
/// the Hub keeps every event, but only well-formed ones can be matched.
#[must_use]
pub fn submit_event(stored: &StoredEvent) -> Option<SubmitEvent> {
    let event = &stored.event;
    if event.kind != EventKind::Submission {
        return None;
    }
    let payload = &event.payload;
    // The stick names the fields `platform`, `username` and `problem`; the plan called them
    // `judge`, `handle` and `problem_index`. Both are read.
    let text = |names: [&str; 2]| {
        names
            .iter()
            .find_map(|name| payload.get(*name).and_then(serde_json::Value::as_str))
    };
    let judge = JudgeKind::from_key(text(["judge", "platform"])?)?;
    // The contest id is a number, or a number written as text.
    let contest_id = match payload.get("contest_id")? {
        serde_json::Value::Number(number) => number.as_u64()?,
        serde_json::Value::String(text) => text.parse().ok()?,
        _ => return None,
    };
    let bounds = (stored.received_at - MAX_LATE, stored.received_at);
    let judge_at = payload
        .get("judge_time_ms")
        .and_then(serde_json::Value::as_i64)
        // Milliseconds since 1970; a smaller number is not a time.
        .filter(|ms| *ms > 1_000_000_000_000)
        .and_then(|ms| OffsetDateTime::from_unix_timestamp(ms / 1000).ok());
    Some(SubmitEvent {
        key: (
            event.stick_id.as_str().to_owned(),
            event.boot_id.clone(),
            event.seq,
        ),
        judge,
        handle: text(["handle", "username"])?.to_owned(),
        contest_id,
        problem_index: text(["problem_index", "problem"])?.to_owned(),
        at: judge_at
            .unwrap_or_else(|| event.sent_at.as_offset_date_time())
            .clamp(bounds.0, bounds.1),
        submission_id: payload
            .get("submission_id")
            .and_then(serde_json::Value::as_u64),
        accepted: payload.get("accepted").and_then(serde_json::Value::as_bool) != Some(false),
        online_keyed: stored.online_keyed,
        cloned: crate::stick_sessions::cloned_event(stored.integrity.as_deref()),
    })
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, FIRST_PREV_HASH, StickId};
    use serde_json::{Value, json};

    use super::*;

    fn stored(kind: EventKind, payload: Value) -> StoredEvent {
        StoredEvent {
            received_at: OffsetDateTime::from_unix_timestamp(1_800_000_100).expect("time"),
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq: 7,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: OffsetDateTime::from_unix_timestamp(1_800_000_000)
                    .expect("time")
                    .into(),
                kind,
                payload,
            },
        }
    }

    #[test]
    fn one_row_with_an_id_takes_away_one_ranking_row() {
        let row = |id, seconds: i64| JudgeSubmission {
            submission_id: id,
            contest_id: 1,
            handles: vec!["a".to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds)
                .expect("time"),
        };
        let left = without_ranking_repeats(vec![row(None, 0), row(Some(5), 0), row(None, 2)]);
        assert_eq!(left, [row(Some(5), 0), row(None, 2)]);
    }

    #[test]
    fn reads_a_full_submission() {
        let event = stored(
            EventKind::Submission,
            json!({"judge": "codeforces", "handle": "tourist", "contest_id": 1900,
                   "problem_index": "B", "submission_id": 245_000_123_u64}),
        );
        let read = submit_event(&event).expect("a submit event");
        assert_eq!(read.key, ("03c9f556".to_owned(), "boot-1".to_owned(), 7));
        assert_eq!(read.handle, "tourist");
        assert_eq!(read.contest_id, 1900);
        assert_eq!(read.problem_index, "B");
        assert_eq!(read.submission_id, Some(245_000_123));
    }

    #[test]
    fn reads_a_vjudge_submit_with_the_judges_own_time() {
        let event = stored(
            EventKind::Submission,
            json!({"platform": "vjudge", "username": "robbertp", "contest_id": "871412",
                   "problem": "C", "submission_id": 74_477_117_u64,
                   "judge_time_ms": 1_800_000_050_000_i64}),
        );
        let read = submit_event(&event).expect("a submit event");
        assert_eq!(read.judge, JudgeKind::Vjudge);
        assert_eq!(read.contest_id, 871_412);
        assert_eq!(read.submission_id, Some(74_477_117));
        assert_eq!(read.at.unix_timestamp(), 1_800_000_050);
        // Without the judge's time, or with one that is no time, the stick's clock is used.
        let plain = stored(
            EventKind::Submission,
            json!({"platform": "vjudge", "username": "a", "contest_id": 1, "problem": "A",
                   "judge_time_ms": 5}),
        );
        assert_eq!(
            submit_event(&plain).expect("event").at.unix_timestamp(),
            1_800_000_000
        );
    }

    #[test]
    fn clamps_sent_at_and_judge_time_ms_to_received_window() {
        let mut future_sent = stored(
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 1, "problem": "A"}),
        );
        future_sent.event.sent_at = OffsetDateTime::from_unix_timestamp(1_800_005_000)
            .expect("time")
            .into();
        assert_eq!(
            submit_event(&future_sent)
                .expect("event")
                .at
                .unix_timestamp(),
            1_800_000_100
        );

        let mut stale_sent = stored(
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 1, "problem": "A"}),
        );
        stale_sent.event.sent_at = OffsetDateTime::from_unix_timestamp(1_799_000_000)
            .expect("time")
            .into();
        assert_eq!(
            submit_event(&stale_sent)
                .expect("event")
                .at
                .unix_timestamp(),
            1_800_000_100 - MAX_LATE.whole_seconds()
        );

        let future_judge = stored(
            EventKind::Submission,
            json!({"platform": "vjudge", "username": "ana", "contest_id": 1, "problem": "A",
                   "judge_time_ms": 1_800_099_999_000_i64}),
        );
        assert_eq!(
            submit_event(&future_judge)
                .expect("event")
                .at
                .unix_timestamp(),
            1_800_000_100
        );

        let stale_judge = stored(
            EventKind::Submission,
            json!({"platform": "vjudge", "username": "ana", "contest_id": 1, "problem": "A",
                   "judge_time_ms": 1_795_789_024_000_i64}),
        );
        assert_eq!(
            submit_event(&stale_judge)
                .expect("event")
                .at
                .unix_timestamp(),
            1_800_000_100 - MAX_LATE.whole_seconds()
        );
    }

    #[test]
    fn ignores_logins_other_judges_and_incomplete_payloads() {
        let login = stored(
            EventKind::Login,
            json!({"judge": "codeforces", "handle": "a"}),
        );
        assert!(submit_event(&login).is_none());
        let other = stored(
            EventKind::Submission,
            json!({"judge": "kilonova", "handle": "a", "contest_id": 1, "problem_index": "A"}),
        );
        assert!(submit_event(&other).is_none());
        let incomplete = stored(
            EventKind::Submission,
            json!({"judge": "codeforces", "handle": "a"}),
        );
        assert!(submit_event(&incomplete).is_none());
    }
}
