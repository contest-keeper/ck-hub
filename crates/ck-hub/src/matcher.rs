//! Decides which judge submissions came from a stick.
//!
//! First by submission id, then, when the event or the judge's row has none, by handle, problem and time. A stick event explains at most one
//! judge submission, so one submit cannot cover two.

use time::Duration;

use crate::evidence::{Evidence, WeakReason, weight};
use crate::judge::{EventKey, JudgeSubmission, SubmitEvent};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Came from the stick event with this key.
    Matched(EventKey),
    /// A stick reported it, with warning signs or notes that remain attached to the match.
    MatchedWeak(EventKey, Vec<WeakReason>),
    /// No stick reported it. This is what the Hub flags.
    Unmatched,
}

impl Verdict {
    pub fn key(&self) -> Option<&EventKey> {
        match self {
            Self::Matched(key) | Self::MatchedWeak(key, _) => Some(key),
            Self::Unmatched => None,
        }
    }

    pub fn weak_reasons(&self) -> &[WeakReason] {
        match self {
            Self::MatchedWeak(_, reasons) => reasons,
            _ => &[],
        }
    }

    fn from_event(evidence: &Evidence, event: &SubmitEvent) -> Self {
        let reasons = weight(evidence, event);
        if reasons.is_empty() {
            Self::Matched(event.key.clone())
        } else {
            Self::MatchedWeak(event.key.clone(), reasons)
        }
    }
}

/// One verdict per judge submission, in the order given.
#[must_use]
pub(crate) fn match_submissions(
    judge: &[JudgeSubmission],
    events: &[SubmitEvent],
    window: Duration,
) -> Vec<Verdict> {
    match_with_evidence(judge, events, window, &Evidence::new())
}

pub(crate) fn match_with_evidence(
    judge: &[JudgeSubmission],
    events: &[SubmitEvent],
    window: Duration,
    evidence: &Evidence,
) -> Vec<Verdict> {
    let mut verdicts = vec![Verdict::Unmatched; judge.len()];
    let mut claimed = vec![false; events.len()];

    // By id first, so a precise match is never taken by a looser one.
    for (i, submission) in judge.iter().enumerate() {
        let mut best = None;
        for (e, event) in events.iter().enumerate() {
            if !claimed[e]
                && submission.submission_id.is_some()
                && event.submission_id == submission.submission_id
                && event.contest_id == submission.contest_id
            {
                let verdict = Verdict::from_event(evidence, event);
                if matches!(verdict, Verdict::Matched(_)) {
                    best = Some((e, verdict));
                    break;
                }
                best.get_or_insert((e, verdict));
            }
        }
        if let Some((e, verdict)) = best {
            claimed[e] = true;
            verdicts[i] = verdict;
        }
    }

    // The rest by handle, problem and time, oldest submission first, closest event first. An event
    // that names a submission is for that one only: another submission close in time is not it. A
    // row without an id (a ranking's) cannot be told by id, so any event may be it.
    let mut rest: Vec<usize> = (0..judge.len())
        .filter(|i| verdicts[*i] == Verdict::Unmatched)
        .collect();
    rest.sort_by_key(|i| judge[*i].submitted_at);
    for i in rest {
        let submission = &judge[i];
        let mut best: Option<(usize, Duration)> = None;
        for (e, event) in events.iter().enumerate() {
            if claimed[e]
                || (event.submission_id.is_some() && submission.submission_id.is_some())
                || event.contest_id != submission.contest_id
                || event.problem_index != submission.problem_index
                || !submission
                    .handles
                    .iter()
                    .any(|handle| handle.eq_ignore_ascii_case(&event.handle))
            {
                continue;
            }
            let gap = (event.at - submission.submitted_at).abs();
            if gap <= window && best.is_none_or(|(_, closest)| gap < closest) {
                best = Some((e, gap));
            }
        }
        if let Some((e, _)) = best {
            claimed[e] = true;
            verdicts[i] = Verdict::from_event(evidence, &events[e]);
        }
    }
    verdicts
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;

    use super::*;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds).expect("time")
    }

    fn judge(id: u64, handle: &str, problem: &str, seconds: i64) -> JudgeSubmission {
        JudgeSubmission {
            submission_id: Some(id),
            contest_id: 1,
            handles: vec![handle.to_owned()],
            problem_index: problem.to_owned(),
            submitted_at: at(seconds),
        }
    }

    fn event(seq: u64, handle: &str, problem: &str, seconds: i64, id: Option<u64>) -> SubmitEvent {
        SubmitEvent {
            judge: crate::judge::JudgeKind::Codeforces,
            key: ("stick".to_owned(), "boot".to_owned(), seq),
            handle: handle.to_owned(),
            contest_id: 1,
            problem_index: problem.to_owned(),
            at: at(seconds),
            submission_id: id,
            accepted: true,
            online_keyed: false,
            cloned: false,
        }
    }

    fn key(seq: u64) -> EventKey {
        ("stick".to_owned(), "boot".to_owned(), seq)
    }

    fn matched_keys(
        judge: &[JudgeSubmission],
        events: &[SubmitEvent],
        window: Duration,
    ) -> Vec<Option<EventKey>> {
        match_submissions(judge, events, window)
            .into_iter()
            .map(|verdict| verdict.key().cloned())
            .collect()
    }

    const WINDOW: Duration = Duration::seconds(10);

    #[test]
    fn matches_by_id_even_far_apart_in_time() {
        let verdicts = matched_keys(
            &[judge(99, "a", "A", 0)],
            &[event(1, "a", "A", 600, Some(99))],
            WINDOW,
        );
        assert_eq!(verdicts, vec![Some(key(1))]);
    }

    #[test]
    fn a_time_only_match_is_not_flagged_as_time_match() {
        let mut seen = event(1, "a", "A", 2, None);
        seen.online_keyed = true;
        let verdicts = match_submissions(&[judge(99, "a", "A", 0)], &[seen], WINDOW);
        assert_eq!(verdicts[0].key(), Some(&key(1)));
        assert!(!verdicts[0].weak_reasons().contains(&WeakReason::TimeMatch));
        assert!(
            verdicts[0]
                .weak_reasons()
                .iter()
                .copied()
                .all(|reason| !reason.is_suspect())
        );
    }

    #[test]
    fn falls_back_to_handle_problem_and_window() {
        let verdicts = matched_keys(
            &[judge(99, "Tourist", "B", 0)],
            &[event(1, "tourist", "B", 4, None)],
            WINDOW,
        );
        assert_eq!(verdicts, vec![Some(key(1))]);
    }

    #[test]
    fn an_event_that_names_another_submission_is_not_matched_by_time() {
        // The judge list may only lack submission 7 for now; 99 was not made on that stick.
        let verdicts = matched_keys(
            &[judge(99, "a", "A", 0)],
            &[event(1, "a", "A", 2, Some(7))],
            WINDOW,
        );
        assert_eq!(verdicts, vec![None]);
    }

    #[test]
    fn a_row_without_an_id_takes_an_event_that_has_one_by_time() {
        let mut ranked = judge(0, "a", "A", 0);
        ranked.submission_id = None;
        let verdicts = matched_keys(&[ranked], &[event(1, "a", "A", 2, Some(7))], WINDOW);
        assert_eq!(verdicts, vec![Some(key(1))]);
    }

    #[test]
    fn outside_the_window_or_for_another_problem_is_unmatched() {
        let verdicts = matched_keys(
            &[judge(1, "a", "A", 0), judge(2, "a", "B", 100)],
            &[event(1, "a", "A", 11, None), event(2, "a", "C", 100, None)],
            WINDOW,
        );
        assert_eq!(verdicts, vec![None, None]);
    }

    #[test]
    fn one_event_cannot_explain_two_submissions() {
        let verdicts = matched_keys(
            &[judge(1, "a", "A", 0), judge(2, "a", "A", 3)],
            &[event(1, "a", "A", 1, None)],
            WINDOW,
        );
        assert_eq!(verdicts, vec![Some(key(1)), None]);
    }

    #[test]
    fn an_id_match_is_not_taken_by_a_looser_match() {
        // Submission 1 is earlier and would take event 1 by time, but event 1 names submission 2.
        let verdicts = matched_keys(
            &[judge(1, "a", "A", 0), judge(2, "a", "A", 5)],
            &[event(1, "a", "A", 5, Some(2))],
            WINDOW,
        );
        assert_eq!(verdicts, vec![None, Some(key(1))]);
    }

    #[test]
    fn any_member_of_a_team_matches() {
        let mut team = judge(1, "x", "A", 0);
        team.handles.push("y".to_owned());
        let verdicts = matched_keys(&[team], &[event(1, "Y", "A", 1, None)], WINDOW);
        assert_eq!(verdicts, vec![Some(key(1))]);
    }

    #[test]
    fn no_events_means_everything_is_unmatched() {
        assert_eq!(
            matched_keys(&[judge(1, "a", "A", 0)], &[], WINDOW),
            vec![None]
        );
    }
}
