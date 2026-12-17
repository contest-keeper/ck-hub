//! The judge submissions of one contest by the people seen on the organization's sticks, each with
//! the stick that explains it.
//!
//! The same comparison as the page of one stick, but across all sticks of the organization: a judge
//! submission is a suspect when no stick reported it, or when a stick did but its time is not the
//! judge's.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use time::{Duration, OffsetDateTime};

use crate::evidence::{Evidence, WeakReason};
use crate::judge::{EventKey, JudgeSubmission, RoundWindow, SubmitEvent, without_ranking_repeats};
use crate::matcher::match_with_evidence;
use crate::submissions::{Reason, WINDOW};

/// How long a running contest may go without a read of its judge before the page says so.
pub const STALE_AFTER: Duration = Duration::minutes(5);

/// Whether the judge's list is out of date: the round runs (or is still followed after its end) and
/// there was no good read for [`STALE_AFTER`]. Not said when the judge gives no round, because the
/// Hub then cannot tell whether a read is due.
#[must_use]
pub fn judge_stale(
    round: Option<RoundWindow>,
    read_at: Option<OffsetDateTime>,
    now: OffsetDateTime,
) -> bool {
    let Some(round) = round else { return false };
    if now < round.start || now >= round.end + crate::watcher::FOLLOW_AFTER {
        return false;
    }
    // A read from before the round began says nothing about it; the first one is due after the start.
    let last = read_at.map_or(round.start, |at| at.max(round.start));
    now - last > STALE_AFTER
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ContestView {
    pub contest_id: u64,
    /// Where the judge's pages are; the Hub sets it, the page builds its links from it.
    pub site: &'static str,
    /// When the judge says the round starts and ends; `None` when it did not say.
    pub round: Option<RoundWindow>,
    /// When the judge's participants were last read in full; `None` when they were not, or the last
    /// answer was a refusal.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub judge_read_at: Option<OffsetDateTime>,
    /// The contest is on and the judge was not read for [`STALE_AFTER`]: the lists below may miss
    /// submissions, so the page must not call them all clear.
    pub judge_stale: bool,
    /// The organiser's uploaded names for this contest; the page shows them next to handles.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<crate::store::RosterName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roster_note: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participants_refusal: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub submissions_not_from_a_stick: Vec<ContestRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roster_flags: Vec<crate::roster::StickFlags>,
    /// Newest first.
    pub submissions: Vec<ContestRow>,
    pub matched: usize,
    pub suspect: usize,
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum MatchedBy {
    /// The stick read the judge's id for its submission.
    Id,
    /// Same person, problem and time, because the stick did not know the id.
    Time,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ContestRow {
    /// The judge's id; `None` for a `VJudge` ranking row.
    pub submission_id: Option<u64>,
    /// The id the stick read for the submit that explains this row.
    pub stick_submission_id: Option<u64>,
    pub problem: String,
    pub handles: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub submitted_at: OffsetDateTime,
    /// The stick that reported it; `None` when none did.
    pub stick_id: Option<String>,
    pub matched_by: Option<MatchedBy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub weak_reasons: Vec<WeakReason>,
    /// Seconds between the stick's clock and the judge's, when a stick reported it.
    pub time_gap_s: Option<i64>,
    /// A stick reported it, but its time is further from the judge's than the window.
    pub time_off: bool,
    pub suspect: bool,
    pub reason: Option<Reason>,
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roster_flag: Option<&'static str>,
}

pub(crate) struct RosterScope<'a> {
    pub(crate) window: RoundWindow,
    pub(crate) earlier: &'a HashSet<String>,
    pub(crate) people: &'a HashSet<String>,
    pub(crate) venue_only: Option<bool>,
    pub(crate) ambiguous: bool,
}

/// With roster evidence, unmatched in-window strangers go in their own list. Outside that window
/// or without roster evidence, retain the previous matching and display rules.
#[must_use]
pub(crate) fn view(
    contest_id: u64,
    judge: &[JudgeSubmission],
    events: &[SubmitEvent],
    people: &HashSet<String>,
    roster: Option<&RosterScope<'_>>,
    evidence: &Evidence,
) -> ContestView {
    let judge = &without_ranking_repeats(judge.to_vec())[..];
    let verdicts = match_with_evidence(judge, events, WINDOW, evidence);
    let by_key: HashMap<&EventKey, &SubmitEvent> =
        events.iter().map(|event| (&event.key, event)).collect();
    let mut rows = Vec::with_capacity(judge.len());
    let mut unseen = Vec::new();
    for (submission, verdict) in judge.iter().zip(&verdicts) {
        let explained = verdict.key().and_then(|key| by_key.get(key).copied());
        let weak_reasons = verdict.weak_reasons();
        // A matched row stays whatever its names say: a team's row need not name who signed in.
        let within_roster =
            roster.filter(|r| (r.window.start..r.window.end).contains(&submission.submitted_at));
        let known = within_roster.map_or(people, |r| r.people);
        let stranger = explained.is_none()
            && !submission
                .handles
                .iter()
                .any(|handle| known.contains(&handle.to_ascii_lowercase()));
        if stranger && within_roster.is_none() {
            continue;
        }
        let roster_flag = if stranger {
            within_roster
                .filter(|r| {
                    !r.ambiguous
                        && (r.venue_only == Some(true)
                            || submission
                                .handles
                                .iter()
                                .any(|h| r.earlier.contains(&h.to_ascii_lowercase())))
                })
                .map(|_| "handle_not_on_any_stick")
        } else {
            None
        };
        let gap = explained.map(|event| event.at - submission.submitted_at);
        let time_gap_s = gap.map(Duration::whole_seconds);
        // An id that matches does not excuse a time that does not: both are checked, on the whole
        // duration, as the matcher does, not on the seconds shown.
        let time_off = gap.is_some_and(|gap| gap.abs() > WINDOW);
        let suspect = if stranger {
            roster_flag.is_some()
        } else {
            explained.is_none() || time_off || WeakReason::any_suspect(weak_reasons)
        };
        let (reason, detail) = if suspect || !weak_reasons.is_empty() {
            Reason::of(explained.is_some(), time_off, time_gap_s, weak_reasons)
        } else {
            (None, None)
        };
        let row = ContestRow {
            submission_id: submission.submission_id,
            stick_submission_id: explained.and_then(|event| event.submission_id),
            problem: submission.problem_index.clone(),
            handles: submission.handles.clone(),
            submitted_at: submission.submitted_at,
            stick_id: explained.map(|event| event.key.0.clone()),
            matched_by: explained.map(|event| {
                if submission.submission_id.is_some()
                    && event.submission_id == submission.submission_id
                {
                    MatchedBy::Id
                } else {
                    MatchedBy::Time
                }
            }),
            weak_reasons: weak_reasons.to_vec(),
            time_gap_s,
            time_off,
            suspect,
            reason,
            detail,
            roster_flag,
        };
        if stranger {
            unseen.push(row);
        } else {
            rows.push(row);
        }
    }
    for list in [&mut rows, &mut unseen] {
        list.sort_by_key(|row| std::cmp::Reverse((row.submitted_at, row.submission_id)));
    }
    ContestView {
        contest_id,
        site: "",
        round: None,
        judge_read_at: None,
        judge_stale: false,
        roster_note: roster.and_then(|r| match r.venue_only {
            _ if r.ambiguous => Some("Several organiser contests share this judge round. Unknown handles are listed without a flag."),
            Some(true) => None,
            Some(false) => Some("Public round: only handles seen on a stick in this or an earlier contest are checked."),
            None => Some("The judge did not confirm who can participate. Only handles seen on a stick in this or an earlier contest are checked."),
        }),
        names: Vec::new(),
        roster_flags: Vec::new(),
        participants_refusal: None,
        matched: rows.iter().filter(|row| row.stick_id.is_some() && !row.suspect).count(),
        suspect: rows.iter().chain(&unseen).filter(|row| row.suspect).count(),
        submissions_not_from_a_stick: unseen,
        submissions: rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds).expect("time")
    }

    fn judge(id: u64, handle: &str, seconds: i64) -> JudgeSubmission {
        JudgeSubmission {
            submission_id: Some(id),
            contest_id: 1,
            handles: vec![handle.to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: at(seconds),
        }
    }

    fn event(stick: &str, handle: &str, seconds: i64, id: Option<u64>) -> SubmitEvent {
        SubmitEvent {
            judge: crate::judge::JudgeKind::Codeforces,
            key: (stick.to_owned(), "boot".to_owned(), 1),
            handle: handle.to_owned(),
            contest_id: 1,
            problem_index: "A".to_owned(),
            at: at(seconds),
            submission_id: id,
            accepted: true,
            online_keyed: false,
            cloned: false,
        }
    }

    #[test]
    fn a_running_contest_is_stale_after_five_minutes_without_a_read() {
        let round = Some(RoundWindow {
            start: at(0),
            end: at(7200),
        });
        // Before the start, nothing is due.
        assert!(!judge_stale(round, None, at(-3600)));
        // Never read: stale five minutes after the start, not before.
        assert!(!judge_stale(round, None, at(300)));
        assert!(judge_stale(round, None, at(301)));
        // A read from before the start does not count.
        assert!(judge_stale(round, Some(at(-60)), at(301)));
        // A fresh read clears it; an old one does not.
        assert!(!judge_stale(round, Some(at(3000)), at(3300)));
        assert!(judge_stale(round, Some(at(3000)), at(3301)));
        // The judge gave no round: nothing can be said.
        assert!(!judge_stale(None, None, at(3301)));
        // Long after the follow period it is history.
        assert!(!judge_stale(round, None, at(7200 + 6 * 3600)));
    }

    #[test]
    fn id_time_and_a_stranger_are_told_apart() {
        let submissions = [
            judge(1, "ana", 0),   // by id, same time
            judge(2, "bob", 100), // by time, 3 s apart
            judge(3, "cy", 200),  // no stick reported it: suspect
            judge(4, "dan", 300), // by id, but the stick's time is 5 minutes off: suspect
        ];
        let events = [
            event("s1", "ana", 0, Some(1)),
            event("s2", "bob", 103, None),
            event("s3", "dan", 600, Some(4)),
        ];
        // "cy" signed in on a stick; "eve" never did.
        let people = ["ana", "bob", "cy", "dan"].map(str::to_owned).into();
        let mut everyone = submissions.to_vec();
        everyone.push(judge(5, "eve", 400));
        let view = view(1, &everyone, &events, &people, None, &Evidence::new());
        assert_eq!(view.submissions.len(), 4, "a stranger's row is not shown");

        let row = |id: u64| {
            view.submissions
                .iter()
                .find(|r| r.submission_id == Some(id))
                .unwrap()
        };
        assert_eq!(row(1).matched_by, Some(MatchedBy::Id));
        assert!(row(1).suspect);
        assert_eq!(row(2).matched_by, Some(MatchedBy::Time));
        assert_eq!(row(2).time_gap_s, Some(3));
        assert!(row(2).suspect);
        assert_eq!(row(3).stick_id, None);
        assert!(row(3).suspect);
        assert_eq!(row(3).reason, Some(Reason::NotReported));
        assert_eq!(row(1).reason, Some(Reason::WeakMatch));
        assert_eq!(row(4).matched_by, Some(MatchedBy::Id));
        assert!(row(4).time_off && row(4).suspect);
        assert_eq!(row(4).reason, Some(Reason::TimeOff));
        assert_eq!(view.matched, 0);
        assert_eq!(view.suspect, 4);
        assert_eq!(view.submissions[0].submission_id, Some(4), "newest first");
    }

    #[test]
    fn phone_rows_are_listed_and_only_participants_in_scope_are_flagged() {
        let submissions = [
            judge(1, "decoy", 10),
            judge(2, "phone", 20),
            judge(3, "former", 22),
            judge(4, "late", 30),
        ];
        let events = [event("s1", "decoy", 10, Some(1))];
        let people = HashSet::from(["decoy".to_owned()]);
        let earlier = HashSet::from(["former".to_owned()]);
        let scope = RosterScope {
            window: RoundWindow {
                start: at(0),
                end: at(30),
            },
            earlier: &earlier,
            people: &people,
            venue_only: Some(false),
            ambiguous: false,
        };
        let public = view(
            1,
            &submissions,
            &events,
            &people,
            Some(&scope),
            &Evidence::new(),
        );
        let unknown = &public.submissions_not_from_a_stick;
        assert_eq!(
            unknown
                .iter()
                .map(|r| (r.submission_id, r.roster_flag))
                .collect::<Vec<_>>(),
            [(Some(3), Some("handle_not_on_any_stick")), (Some(2), None)]
        );
        assert_eq!(public.matched, 0);
        assert_eq!(public.suspect, 2);

        let venue = view(
            1,
            &submissions,
            &events,
            &people,
            Some(&RosterScope {
                venue_only: Some(true),
                ..scope
            }),
            &Evidence::new(),
        );
        assert_eq!(venue.suspect, 3);
        assert!(venue.submissions_not_from_a_stick.iter().all(|r| r.suspect));
        let shared = view(
            1,
            &submissions,
            &events,
            &people,
            Some(&RosterScope {
                venue_only: Some(true),
                ambiguous: true,
                ..scope
            }),
            &Evidence::new(),
        );
        assert_eq!(shared.suspect, 1);
        assert_eq!(shared.submissions_not_from_a_stick.len(), 2);
    }

    #[test]
    fn a_gap_of_half_a_second_over_the_window_is_off_though_it_shows_as_the_window() {
        let mut seen = event("s1", "ana", 130, Some(1));
        seen.at += Duration::milliseconds(500);
        let view = view(
            1,
            &[judge(1, "ana", 100)],
            &[seen],
            &HashSet::new(),
            None,
            &Evidence::new(),
        );
        assert_eq!(view.submissions[0].time_gap_s, Some(30));
        assert!(view.submissions[0].time_off);
    }
}
