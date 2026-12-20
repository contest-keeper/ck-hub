//! How much a stick's report can establish about a judge submission.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::flags::BootStart;
use crate::judge::{JudgeKind, SubmitEvent};

pub(crate) type Evidence = HashMap<String, StickEvidence>;

#[derive(Debug, Default)]
pub(crate) struct StickEvidence {
    pub(crate) boots: Vec<BootStart>,
    pub(crate) cloned: bool,
    pub(crate) rounds: HashMap<(JudgeKind, u64), Continuity>,
}

#[derive(Debug)]
pub(crate) struct Continuity {
    pub(crate) fingerprint_changed: bool,
    pub(crate) network_changed: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WeakReason {
    Unprotected,
    Cloned,
    FingerprintChange,
    NetworkChange,
    UnexplainedReboot,
    NotOnlineKeyed,
    TimeMatch,
    UnknownContestWindow,
}

impl WeakReason {
    /// Whether this reason makes a matched submission suspect.
    ///
    /// Real warning signs (a copied stick, a changed PC or network, or an event not verified with
    /// the online key of that boot) stay suspect. Unexplained reboots and unknown contest windows
    /// stay visible as notes without turning a match into a suspect.
    #[must_use]
    pub const fn is_suspect(self) -> bool {
        matches!(
            self,
            Self::Cloned | Self::FingerprintChange | Self::NetworkChange | Self::NotOnlineKeyed
        )
    }

    pub(crate) fn any_suspect(reasons: &[Self]) -> bool {
        reasons.iter().copied().any(Self::is_suspect)
    }

    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::Unprotected => "The event's boot did not report full protection.",
            Self::Cloned => "The Hub detected a copy of the stick credential.",
            Self::FingerprintChange => "The stick's fingerprint changed during the contest.",
            Self::NetworkChange => "The stick reported from another network during the contest.",
            Self::UnexplainedReboot => {
                "The stick rebooted without a clean shutdown in the preceding two minutes."
            }
            Self::NotOnlineKeyed => "The Hub did not verify this event with an online boot key.",
            Self::TimeMatch => "The match is based on handle, problem and time.",
            Self::UnknownContestWindow => {
                "The Hub could not check continuity for the contest window."
            }
        }
    }
}

/// Warning signs and notes attached to a matched stick event.
///
/// Partial protection and time-only matches are normal matches (published images are built without
/// a custom signing key and cannot report full protection) and are not listed here. Only reasons
/// where [`WeakReason::is_suspect`] is true turn the match into a suspect; the rest stay visible
/// as notes.
pub(crate) fn weight(evidence: &Evidence, event: &SubmitEvent) -> Vec<WeakReason> {
    let stick = evidence.get(&event.key.0);
    let boots = stick.map_or(&[][..], |stick| stick.boots.as_slice());
    let mut reasons = Vec::new();
    if event.cloned || stick.is_some_and(|stick| stick.cloned) {
        reasons.push(WeakReason::Cloned);
    }
    if let Some(continuity) =
        stick.and_then(|stick| stick.rounds.get(&(event.judge, event.contest_id)))
    {
        if continuity.fingerprint_changed {
            reasons.push(WeakReason::FingerprintChange);
        }
        match continuity.network_changed {
            Some(true) => reasons.push(WeakReason::NetworkChange),
            Some(false) => {}
            None => reasons.push(WeakReason::UnknownContestWindow),
        }
    } else {
        reasons.push(WeakReason::UnknownContestWindow);
    }
    if crate::flags::unexplained_reboot(boots, event.at) {
        reasons.push(WeakReason::UnexplainedReboot);
    }
    if !event.online_keyed {
        reasons.push(WeakReason::NotOnlineKeyed);
    }
    reasons
}

impl crate::Hub {
    pub(crate) fn submission_evidence(
        &self,
        organization: &str,
        stick: &crate::Stick,
        stored: &[crate::StoredEvent],
        heard: &HashMap<String, time::OffsetDateTime>,
        contests: &[crate::store::Contest],
        rounds: impl IntoIterator<Item = (JudgeKind, u64)>,
    ) -> StickEvidence {
        let mut evidence = StickEvidence {
            boots: crate::flags::boot_starts_with(stored, heard),
            cloned: stick.sessions.cloned_at.is_some(),
            rounds: HashMap::new(),
        };
        let assigned = contests
            .iter()
            .find(|contest| contest.name == stick.contest);
        let credential_window = stick
            .credential_scope
            .as_ref()
            .map(|scope| (scope.valid_from, scope.valid_until));
        let profile_window = if let Some(contest) = assigned.filter(|_| credential_window.is_none())
        {
            match crate::contests::profile_window(&*self.store, organization, contest) {
                Ok(window) => window,
                Err(error) => {
                    tracing::warn!(%error, "the evidence contest window could not be read");
                    return evidence;
                }
            }
        } else {
            None
        };
        for (judge, round_id) in rounds.into_iter().collect::<HashSet<_>>() {
            let follows_round = assigned.is_some_and(|contest| {
                contest
                    .rounds
                    .contains(&crate::store::Round { judge, round_id })
            });
            let configured = profile_window.filter(|_| follows_round);
            let typed = assigned
                .and_then(crate::store::Contest::window)
                .filter(|_| follows_round);
            let window = credential_window.or_else(|| {
                configured
                    .or_else(|| self.known_round_of(judge, round_id))
                    .or(typed)
                    .map(|w| (w.start, w.end))
            });
            if let Some((start, end)) = window {
                let network_changed = self
                    .store
                    .heartbeat_network_changed(organization, &stick.stick_id, start, end)
                    .inspect_err(|error| {
                        tracing::warn!(%error, "the evidence network history could not be read");
                    })
                    .ok();
                evidence.rounds.insert(
                    (judge, round_id),
                    Continuity {
                        fingerprint_changed: crate::flags::fingerprint_change(
                            &evidence.boots,
                            (start, end),
                        )
                        .is_some(),
                        network_changed,
                    },
                );
            }
        }
        evidence
    }
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, EventKind, FIRST_PREV_HASH, StickId};
    use serde_json::{Value, json};
    use time::{Duration, OffsetDateTime};

    use super::*;
    use crate::judge::{JudgeSubmission, submit_event};
    use crate::matcher::{Verdict, match_with_evidence};
    use crate::store::StoredEvent;
    use crate::submissions::WINDOW;

    fn at(seconds: i64) -> OffsetDateTime {
        time::macros::datetime!(2026-12-09 10:00 UTC) + Duration::seconds(seconds)
    }

    fn stored(boot: &str, seq: u64, seconds: i64, kind: EventKind, payload: Value) -> StoredEvent {
        StoredEvent {
            received_at: at(seconds),
            integrity: None,
            online_keyed: true,
            event: Event {
                stick_id: StickId::parse("test-stick").expect("stick ID"),
                boot_id: boot.into(),
                seq,
                sent_at: at(seconds).into(),
                prev_hash: FIRST_PREV_HASH.into(),
                kind,
                payload,
            },
        }
    }

    fn boot(
        id: &str,
        seconds: i64,
        prior: Option<&str>,
        fingerprint: char,
        clean: bool,
    ) -> StoredEvent {
        stored(
            id,
            1,
            seconds,
            EventKind::Boot,
            json!({
                "image_version": "1",
                "fingerprint_sha256": fingerprint.to_string().repeat(64),
                "previous_boot_id": prior,
                "clean_shutdown": clean,
                "protection": { "secure_boot": true, "verity": true, "signed_uki": true, "boot_mode": "uefi" }
            }),
        )
    }

    fn reason_fixture(expected: Option<WeakReason>) -> ([StoredEvent; 3], Evidence) {
        use WeakReason::{
            Cloned, FingerprintChange, NetworkChange, NotOnlineKeyed, TimeMatch, UnexplainedReboot,
            UnknownContestWindow, Unprotected,
        };
        let recent_reboot = expected == Some(UnexplainedReboot);
        let fp = if expected == Some(FingerprintChange) {
            'b'
        } else {
            'a'
        };
        let mut current = boot(
            "b2",
            if recent_reboot { -120 } else { -121 },
            Some("b1"),
            fp,
            !recent_reboot,
        );
        if expected == Some(Unprotected) {
            current.event.payload["protection"]["secure_boot"] = json!(false);
        }
        let sub_id = if expected == Some(TimeMatch) {
            None
        } else {
            Some(12)
        };
        let mut submit = stored(
            "b2",
            2,
            0,
            EventKind::Submission,
            json!({
                "platform": "codeforces", "username": "ana", "contest_id": 7,
                "problem": "A", "submission_id": sub_id,
            }),
        );
        submit.online_keyed = expected != Some(NotOnlineKeyed);
        let all = [boot("b1", -1_000, None, 'a', false), current, submit];
        let boots = crate::flags::boot_starts(&all);
        let rounds = HashMap::from([(
            (JudgeKind::Codeforces, 7),
            Continuity {
                fingerprint_changed: crate::flags::fingerprint_change(&boots, (at(-900), at(90)))
                    .is_some(),
                network_changed: (expected != Some(UnknownContestWindow))
                    .then_some(expected == Some(NetworkChange)),
            },
        )]);
        let evidence = Evidence::from([(
            "test-stick".into(),
            StickEvidence {
                boots,
                rounds,
                cloned: expected == Some(Cloned),
            },
        )]);
        (all, evidence)
    }

    fn assert_reason_outcome(expected: Option<WeakReason>) {
        use WeakReason::{
            Cloned, FingerprintChange, NetworkChange, NotOnlineKeyed, TimeMatch, Unprotected,
        };

        let (all, evidence) = reason_fixture(expected);
        let rows = [JudgeSubmission {
            submission_id: Some(12),
            contest_id: 7,
            handles: vec!["ana".into()],
            problem_index: "A".into(),
            submitted_at: at(0),
        }];
        let events = [submit_event(&all[2]).expect("submission")];
        let verdict = &match_with_evidence(&rows, &events, WINDOW, &evidence)[0];
        assert_eq!(verdict.key(), Some(&events[0].key), "{expected:?}");
        let expected_weak: Vec<WeakReason> = match expected {
            None | Some(Unprotected | TimeMatch) => Vec::new(),
            Some(reason) => vec![reason],
        };
        let expect_suspect = matches!(
            expected,
            Some(Cloned | FingerprintChange | NetworkChange | NotOnlineKeyed)
        );
        let expect_detail = expected_weak.first().map(|r| r.text().to_owned());
        let expect_reason = expect_suspect.then_some(crate::submissions::Reason::WeakMatch);
        assert_eq!(verdict.weak_reasons(), expected_weak, "{expected:?}");
        assert_eq!(
            matches!(verdict, Verdict::Matched(_)),
            expected_weak.is_empty(),
            "{expected:?}"
        );
        let contest = crate::contest::view(7, &rows, &events, &HashSet::new(), None, &evidence);
        let submissions = crate::submissions::view_of(
            JudgeKind::Codeforces,
            &all,
            Some(&|_, _| Ok(rows.to_vec())),
            at(90),
            &evidence,
        );
        let (crow, srow) = (&contest.submissions[0], &submissions.judge[0]);
        assert_eq!(
            (&crow.weak_reasons, &srow.weak_reasons),
            (&expected_weak, &expected_weak),
            "{expected:?}"
        );
        assert_eq!(
            (crow.suspect, srow.suspect),
            (expect_suspect, expect_suspect),
            "{expected:?}"
        );
        assert_eq!(
            (crow.reason, srow.reason),
            (expect_reason, expect_reason),
            "{expected:?}"
        );
        assert_eq!(
            (&crow.detail, &srow.detail),
            (&expect_detail, &expect_detail),
            "{expected:?}"
        );
        assert_eq!(
            (contest.suspect, submissions.suspect),
            (usize::from(expect_suspect), usize::from(expect_suspect)),
            "{expected:?}"
        );
        assert_eq!(
            contest.matched,
            usize::from(!expect_suspect),
            "{expected:?}"
        );
    }

    #[test]
    fn every_weak_reason_reaches_the_matcher_contest_and_stick() {
        use WeakReason::{
            Cloned, FingerprintChange, NetworkChange, NotOnlineKeyed, TimeMatch, UnexplainedReboot,
            UnknownContestWindow, Unprotected,
        };
        for expected in [
            None,
            Some(Unprotected),
            Some(Cloned),
            Some(FingerprintChange),
            Some(NetworkChange),
            Some(UnexplainedReboot),
            Some(NotOnlineKeyed),
            Some(TimeMatch),
            Some(UnknownContestWindow),
        ] {
            assert_reason_outcome(expected);
        }
    }

    #[test]
    fn a_clean_reboot_or_a_move_before_the_window_keeps_an_id_match_strong() {
        let all = [
            boot("b1", -1_000, None, 'a', false),
            boot("b2", -110, Some("b1"), 'b', true),
            stored(
                "b2",
                2,
                0,
                EventKind::Submission,
                json!({
                    "platform": "codeforces", "username": "ana", "contest_id": 7,
                    "problem": "A", "submission_id": 12,
                }),
            ),
        ];
        let boots = crate::flags::boot_starts(&all);
        let fingerprint_changed =
            crate::flags::fingerprint_change(&boots, (at(-100), at(90))).is_some();
        let rounds = HashMap::from([(
            (JudgeKind::Codeforces, 7),
            Continuity {
                fingerprint_changed,
                network_changed: Some(false),
            },
        )]);
        let evidence = Evidence::from([(
            "test-stick".into(),
            StickEvidence {
                boots,
                rounds,
                cloned: false,
            },
        )]);
        let event = submit_event(&all[2]).expect("submission");
        assert_eq!(weight(&evidence, &event), Vec::<WeakReason>::new());
    }

    #[test]
    fn a_strong_event_beats_a_weak_one_for_the_same_submission() {
        let submission = |seq, keyed| {
            let mut event = stored(
                "b1",
                seq,
                0,
                EventKind::Submission,
                json!({
                    "platform": "codeforces", "username": "ana", "contest_id": 7,
                    "problem": "A", "submission_id": 12,
                }),
            );
            event.online_keyed = keyed;
            event
        };
        let all = [
            boot("b1", -1_000, None, 'a', false),
            submission(2, false),
            submission(3, true),
        ];
        let rounds = HashMap::from([(
            (JudgeKind::Codeforces, 7),
            Continuity {
                fingerprint_changed: false,
                network_changed: Some(false),
            },
        )]);
        let evidence = Evidence::from([(
            "test-stick".into(),
            StickEvidence {
                boots: crate::flags::boot_starts(&all),
                rounds,
                cloned: false,
            },
        )]);
        let rows = [JudgeSubmission {
            submission_id: Some(12),
            contest_id: 7,
            handles: vec!["ana".into()],
            problem_index: "A".into(),
            submitted_at: at(0),
        }];
        let events = [
            submit_event(&all[1]).expect("weak"),
            submit_event(&all[2]).expect("strong"),
        ];
        let verdict = &match_with_evidence(&rows, &events, WINDOW, &evidence)[0];
        assert_eq!(verdict, &Verdict::Matched(events[1].key.clone()));
        // Alone, the weak one is still only a weak match.
        let alone = &match_with_evidence(&rows, &events[..1], WINDOW, &evidence)[0];
        assert_eq!(alone.weak_reasons(), [WeakReason::NotOnlineKeyed]);
    }

    #[test]
    fn a_notice_combined_with_a_warning_stays_suspect_and_keeps_both_notes() {
        let mut submit = stored(
            "b2",
            2,
            0,
            EventKind::Submission,
            json!({
                "platform": "codeforces", "username": "ana", "contest_id": 7,
                "problem": "A", "submission_id": 12,
            }),
        );
        submit.online_keyed = false;
        let all = [
            boot("b1", -1_000, None, 'a', false),
            boot("b2", -60, Some("b1"), 'a', false),
            submit,
        ];
        let rounds = HashMap::from([(
            (JudgeKind::Codeforces, 7),
            Continuity {
                fingerprint_changed: false,
                network_changed: Some(false),
            },
        )]);
        let evidence = Evidence::from([(
            "test-stick".into(),
            StickEvidence {
                boots: crate::flags::boot_starts(&all),
                rounds,
                cloned: false,
            },
        )]);
        let rows = [JudgeSubmission {
            submission_id: Some(12),
            contest_id: 7,
            handles: vec!["ana".into()],
            problem_index: "A".into(),
            submitted_at: at(0),
        }];
        let events = [submit_event(&all[2]).expect("submission")];
        let contest = crate::contest::view(7, &rows, &events, &HashSet::new(), None, &evidence);
        let row = &contest.submissions[0];
        assert!(row.suspect);
        assert_eq!(contest.matched, 0);
        assert_eq!(contest.suspect, 1);
        assert_eq!(row.reason, Some(crate::submissions::Reason::WeakMatch));
        let detail = row.detail.as_deref().expect("detail");
        assert!(
            detail.contains(WeakReason::UnexplainedReboot.text()),
            "{detail}"
        );
        assert!(
            detail.contains(WeakReason::NotOnlineKeyed.text()),
            "{detail}"
        );
    }
}
