//! The account history of each stick in the contest its credential belongs to.

use std::collections::{BTreeSet, HashMap};

use ck_protocol::{EventKind, StickId};
use serde::Serialize;
use time::OffsetDateTime;

use crate::contests::profile_window;
use crate::flags::Flag;
use crate::hub::Hub;
use crate::judge::{JudgeSubmission, RoundWindow, SubmitEvent, without_ranking_repeats};
use crate::matcher::{Verdict, match_submissions};
use crate::store::{BoundHandle, Contest, Round, Stick, StoreError};
use crate::submissions::{WINDOW, roster_sightings};

pub(crate) struct StickRoster {
    pub(crate) stick: StickId,
    pub(crate) contest: String,
    pub(crate) round: Round,
    pub(crate) window: RoundWindow,
    pub(crate) bound: Option<BoundHandle>,
    pub(crate) seen: Vec<BoundHandle>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct StickFlags {
    pub stick_id: String,
    pub flags: Vec<Flag>,
}

/// The handle the stick is bound to in the round running at `now`: none before the round starts
/// or after it ends, so the room board does not name a finished contestant.
pub(crate) fn current_handle(
    roster: &[StickRoster],
    stick: &StickId,
    now: OffsetDateTime,
) -> Option<String> {
    roster
        .iter()
        .filter(|binding| {
            binding.stick == *stick && binding.window.start <= now && now < binding.window.end
        })
        .max_by_key(|binding| binding.window.start)
        .and_then(|binding| binding.bound.as_ref())
        .map(|bound| bound.handle.clone())
}

impl StickRoster {
    pub(crate) fn handles(&self) -> impl Iterator<Item = &str> {
        self.seen
            .iter()
            .chain(self.bound.iter())
            .map(|seen| seen.handle.as_str())
    }

    fn logged_in(&self) -> bool {
        self.seen
            .iter()
            .chain(self.bound.iter())
            .any(|seen| seen.source == EventKind::Login)
    }

    fn contains(&self, at: OffsetDateTime) -> bool {
        (self.window.start..self.window.end).contains(&at)
    }
}

/// A profile's numeric scope names the judge round; the Hub contest name distinguishes venues
/// using the same round. An unrelated label must not override a credential's contest.
pub(crate) fn contest_of<'a>(stick: &Stick, contests: &'a [Contest]) -> Option<&'a Contest> {
    let Some(scope) = &stick.credential_scope else {
        return contests.iter().find(|c| c.name == stick.contest);
    };
    let Ok(id) = scope.contest_id.parse::<u64>() else {
        return contests.iter().find(|c| c.name == scope.contest_id);
    };
    let matching = |c: &&Contest| c.rounds.iter().any(|r| r.round_id == id);
    let mut candidates = contests.iter().filter(matching);
    candidates
        .clone()
        .find(|c| c.name == stick.contest)
        .or_else(|| {
            let only = candidates.next()?;
            candidates.next().is_none().then_some(only)
        })
}

fn stick_flags(
    entry: &StickRoster,
    roster: &[&StickRoster],
    unmatched: &[&JudgeSubmission],
    heard_without_login: bool,
) -> Vec<Flag> {
    let mut flags = Vec::new();
    if let Some(bound) = &entry.bound {
        let handle = &bound.handle;
        let switched: BTreeSet<_> = entry
            .seen
            .iter()
            .filter(|seen| !handle.eq_ignore_ascii_case(&seen.handle))
            .map(|seen| seen.handle.to_ascii_lowercase())
            .collect();
        if !switched.is_empty() {
            flags.push(Flag {
                kind: "second_handle",
                text: format!(
                    "The stick was bound to {handle} and also used {}.",
                    switched.into_iter().collect::<Vec<_>>().join(", ")
                ),
            });
        }
        let shared = roster.iter().any(|other| {
            other.stick != entry.stick
                && other.contest == entry.contest
                && other
                    .bound
                    .as_ref()
                    .is_some_and(|b| handle.eq_ignore_ascii_case(&b.handle))
        });
        if shared {
            flags.push(Flag {
                kind: "handle_on_two_sticks",
                text: format!("{handle} is bound to another stick in this contest."),
            });
        }
        let missing = unmatched
            .iter()
            .filter(|row| {
                entry.contains(row.submitted_at)
                    && row.handles.iter().any(|h| handle.eq_ignore_ascii_case(h))
            })
            .count();
        if missing > 0 {
            flags.push(Flag {
                kind: "bound_handle_submits_elsewhere",
                text: format!("The judge shows {missing} submission(s) by {handle} without a matching stick report."),
            });
        }
    }
    if heard_without_login {
        flags.push(Flag {
            kind: "no_login",
            text: "The stick sent heartbeats during the contest but reported no login.".to_owned(),
        });
    }
    flags
}

impl Hub {
    pub(crate) fn roster_flags(
        &self,
        organization: &str,
        roster: &[&StickRoster],
        judged: &[JudgeSubmission],
        events: &[SubmitEvent],
    ) -> Result<Vec<StickFlags>, StoreError> {
        let judged = without_ranking_repeats(judged.to_vec());
        let verdicts = match_submissions(&judged, events, WINDOW);
        let unmatched: Vec<_> = judged
            .iter()
            .zip(verdicts)
            .filter_map(|(row, verdict)| (verdict == Verdict::Unmatched).then_some(row))
            .collect();
        let mut flags = Vec::new();
        for entry in roster {
            let heard_without_login = !entry.logged_in()
                && judged.iter().any(|row| entry.contains(row.submitted_at))
                && self
                    .store
                    .boot_spans(organization, &entry.stick, entry.window.start)?
                    .iter()
                    .any(|boot| entry.contains(boot.first_seen) || entry.contains(boot.last_seen));
            let found = stick_flags(entry, roster, &unmatched, heard_without_login);
            if !found.is_empty() {
                flags.push(StickFlags {
                    stick_id: entry.stick.to_string(),
                    flags: found,
                });
            }
        }
        Ok(flags)
    }

    pub(crate) fn roster(
        &self,
        organization: &str,
        sticks: &[Stick],
        contests: &[Contest],
        now: OffsetDateTime,
    ) -> Result<Vec<StickRoster>, StoreError> {
        let mut roster = Vec::new();
        let mut profiles = HashMap::new();
        for stick in sticks {
            let Some(contest) = contest_of(stick, contests) else {
                continue;
            };
            let scope = stick.credential_scope.as_ref();
            let configured = if let Some(window) = profiles.get(&contest.name) {
                *window
            } else {
                let window = profile_window(&*self.store, organization, contest)?;
                profiles.insert(contest.name.clone(), window);
                window
            };
            let mut stored = None;
            for &round in &contest.rounds {
                if scope.is_some_and(|s| {
                    s.contest_id
                        .parse::<u64>()
                        .is_ok_and(|id| id != round.round_id)
                }) {
                    continue;
                }
                let window = configured
                    .or_else(|| self.known_round_of(round.judge, round.round_id))
                    .or_else(|| contest.window())
                    .or_else(|| {
                        scope.map(|scope| RoundWindow {
                            start: scope.valid_from,
                            end: scope.valid_until,
                        })
                    });
                let Some(window) = window.filter(|w| w.start <= now) else {
                    continue;
                };
                if stored.is_none() {
                    stored = Some(self.store.roster_events(organization, &stick.stick_id)?);
                }
                let seen = roster_sightings(
                    stored.as_deref().unwrap_or_default(),
                    round,
                    (window.start, window.end),
                );
                let bound = self.store.bound_handle(
                    organization,
                    &stick.stick_id,
                    &contest.name,
                    round,
                    seen.first(),
                )?;
                roster.push(StickRoster {
                    stick: stick.stick_id.clone(),
                    contest: contest.name.clone(),
                    round,
                    window,
                    bound,
                    seen,
                });
            }
        }
        Ok(roster)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::judge::JudgeKind;
    use time::Duration;

    #[test]
    fn a_bound_handle_is_current_only_while_its_round_runs() {
        let start = OffsetDateTime::UNIX_EPOCH;
        let stick = StickId::parse("stick-a").expect("stick");
        let binding = StickRoster {
            stick: stick.clone(),
            contest: "Here".to_owned(),
            round: Round {
                judge: JudgeKind::Codeforces,
                round_id: 7,
            },
            window: RoundWindow {
                start,
                end: start + Duration::hours(1),
            },
            bound: Some(BoundHandle {
                handle: "ana".to_owned(),
                at: start,
                source: EventKind::Login,
            }),
            seen: Vec::new(),
        };
        let roster = [binding];
        let handle = |at| current_handle(&roster, &stick, at);
        assert_eq!(handle(start - Duration::minutes(1)), None);
        assert_eq!(
            handle(start + Duration::minutes(30)).as_deref(),
            Some("ana")
        );
        assert_eq!(handle(start + Duration::hours(1)), None);
    }

    #[test]
    fn shared_bindings_and_switches_are_case_insensitive_and_contest_local() {
        let start = OffsetDateTime::UNIX_EPOCH;
        let window = RoundWindow {
            start,
            end: start + Duration::hours(1),
        };
        let round = Round {
            judge: JudgeKind::Codeforces,
            round_id: 7,
        };
        let entry = |stick, contest: &str, handle: &str| StickRoster {
            stick: StickId::parse(stick).expect("stick"),
            contest: contest.to_owned(),
            round,
            window,
            bound: Some(BoundHandle {
                handle: handle.to_owned(),
                at: start,
                source: EventKind::Login,
            }),
            seen: Vec::new(),
        };
        let mut first = entry("stick-a", "Here", "Decoy");
        let second = entry("stick-b", "Here", "decoy");
        let normal = entry("stick-c", "Here", "normal");
        let elsewhere = entry("stick-d", "Away", "Decoy");
        let row = JudgeSubmission {
            submission_id: Some(11),
            contest_id: 7,
            handles: vec!["DECOY".to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: start,
        };
        for handle in ["DECOY", "other", "Other"] {
            first.seen.push(BoundHandle {
                handle: handle.to_owned(),
                at: start,
                source: EventKind::Login,
            });
        }
        let roster = [&first, &second, &normal, &elsewhere];
        let first = stick_flags(&first, &roster, &[&row], false);
        assert_eq!(
            first.iter().map(|f| f.kind).collect::<Vec<_>>(),
            [
                "second_handle",
                "handle_on_two_sticks",
                "bound_handle_submits_elsewhere"
            ]
        );
        assert!(first[0].text.ends_with("also used other."));
        assert_eq!(
            stick_flags(&normal, &roster, &[&row], false),
            Vec::<Flag>::new()
        );
        assert_eq!(
            stick_flags(&elsewhere, &roster, &[], false),
            Vec::<Flag>::new()
        );
    }
}
