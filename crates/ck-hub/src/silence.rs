//! The live silence alert (W1 1.6): a stick inside its contest window that sends no heartbeat for
//! [`OFFLINE_AFTER`] opens an `offline` alert, and its next heartbeat closes it, which leaves the
//! offline span on the stick.
//!
//! A silence the Hub itself caused is marked as a Hub outage, so it is not held against the
//! contestant: one that began before this Hub started (it was down or being deployed), or one in
//! which reports arrived through the ingress queue (the proxy could not reach the Hub).

use std::collections::{BTreeSet, HashMap};

use ck_protocol::StickId;
use time::{Duration, OffsetDateTime};

use crate::hub::Hub;
use crate::judge::{JudgeKind, RoundWindow};
use crate::lock::Locked;
use crate::store::{ApprovedPause, Contest, OfflineSpan, Stick, StoreError};

/// Three heartbeat intervals of 15 s.
pub const OFFLINE_AFTER: Duration = Duration::seconds(45);
/// How long the closed spans of a stick are shown on its page.
const SPANS_SHOWN: Duration = Duration::hours(24);
/// How long the times of queued reports are remembered: longer than any silence worth an alert.
const QUEUED_KEPT: Duration = Duration::days(1);

/// The windows `stick` is expected to run in: its credential's, then the rounds of its Hub contest
/// as `round` knows them. The silence alert and the stick's flags both read them from here, so
/// they never disagree about what inside the window means.
pub(crate) fn windows_of<'a>(
    stick: &Stick,
    contests: &'a [Contest],
    round: impl Fn(JudgeKind, u64) -> Option<RoundWindow> + 'a,
) -> impl Iterator<Item = (OffsetDateTime, OffsetDateTime)> + 'a {
    let scope = stick
        .credential_scope
        .as_ref()
        .map(|scope| (scope.valid_from, scope.valid_until));
    let name = stick.contest.clone();
    // Lazy: a credential window that holds `now` must not wait for a judge to say its rounds.
    let rounds = contests
        .iter()
        .filter(move |contest| contest.name == name)
        .flat_map(move |contest| {
            let mut windows: Vec<(OffsetDateTime, OffsetDateTime)> = contest
                .rounds
                .iter()
                .filter_map(|r| round(r.judge, r.round_id))
                .map(|window| (window.start, window.end))
                .collect();
            if windows.is_empty()
                && let Some(window) = contest.window()
            {
                windows.push((window.start, window.end));
            }
            windows
        });
    scope.into_iter().chain(rounds)
}

impl Hub {
    /// Remembers that a report arrived through the ingress queue as of `received_at`.
    pub(crate) fn saw_queued(&self, received_at: OffsetDateTime) {
        let minute = received_at.replace_second(0).unwrap_or(received_at);
        let minute = minute.replace_nanosecond(0).unwrap_or(minute);
        let mut marks = self.queued_marks.locked();
        marks.insert(minute);
        let oldest = (self.clock)() - QUEUED_KEPT;
        marks.retain(|mark| *mark >= oldest);
    }

    /// Whether reports came through the queue between `from` and `to`, to the minute.
    fn queued_between(&self, from: OffsetDateTime, to: OffsetDateTime) -> bool {
        let from = from.replace_second(0).unwrap_or(from);
        let from = from.replace_nanosecond(0).unwrap_or(from);
        self.queued_marks.locked().range(from..=to).next().is_some()
    }

    /// Whether `stick` is inside its contest window at `now`: its credential's window, or a round
    /// of its Hub contest as the judge reports it.
    fn in_contest_window(&self, stick: &Stick, contests: &[Contest], now: OffsetDateTime) -> bool {
        windows_of(stick, contests, |kind, id| self.round_of(kind, id))
            .any(|(start, end)| start <= now && now < end)
    }

    /// Opens and closes the `offline` alerts of every organization. Runs every 10 s.
    ///
    /// # Errors
    /// [`StoreError`] when the sticks or the alerts cannot be read or kept.
    pub fn check_silence(&self) -> Result<(), StoreError> {
        // One organization or stick that cannot be read must not stop the others: the first error
        // is returned after all were tried.
        let mut first = None;
        for organization in self.store.organizations()? {
            if let Err(error) = self.check_silence_of(&organization.id) {
                tracing::warn!(organization = %organization.id, "silence check failed: {error}");
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    fn check_silence_of(&self, organization: &str) -> Result<(), StoreError> {
        let now = (self.clock)();
        let contests = self.contests(organization)?;
        let open = self.store.open_offline_spans(organization)?;
        // Three hours back: a pause lasts at most two, and one that ended while the stick was silent
        // still moves the start of its alert.
        let pauses = self.store.pauses(organization, now - Duration::hours(3))?;
        // One read for every stick, not one per stick.
        let heartbeats = self.store.last_heartbeats(organization)?;
        for stick in self.stick_entries(organization)? {
            let open_span = open.iter().find(|span| span.stick_id == stick.stick_id);
            let usable = stick.activated()
                && stick.retired_at.is_none()
                && stick.archived_at.is_none()
                && stick.deleted_at.is_none();
            let last = heartbeats.get(&stick.stick_id).map(|seen| seen.received_at);
            if let Some(span) = open_span {
                if let Some(heard) = last.filter(|heard| *heard > span.from) {
                    // The stick is back: the span ends at the heartbeat that ended it.
                    let outage = self.queued_between(span.from, heard);
                    self.store
                        .close_offline(organization, &stick.stick_id, heard, outage)?;
                } else if !usable || !self.in_contest_window(&stick, &contests, now) {
                    // The window closed, or the stick was retired, while it was silent.
                    let outage = self.queued_between(span.from, now);
                    self.store
                        .close_offline(organization, &stick.stick_id, now, outage)?;
                }
                continue;
            }
            // A stick that never sent a heartbeat is not set up yet, not silent.
            let Some(heard) = last else { continue };
            // Right after a start every stick looks silent: wait for them to reach this Hub.
            if !usable
                || now - self.started_at < OFFLINE_AFTER
                || now - heard <= OFFLINE_AFTER
                || !self.in_contest_window(&stick, &contests, now)
            {
                continue;
            }
            // Guard: inside a pause the organiser approved (a power cut, a bathroom break) silence
            // is expected. Once it ends the normal rule applies, so a stick still silent is alerted.
            if pauses
                .iter()
                .any(|pause| pause.stick_id == stick.stick_id && pause.covers(now))
            {
                continue;
            }
            // The silence a pause approved is not held against the stick: if a pause ran during it (the
            // organiser approved it after the last heartbeat), the alert starts where the pause ends.
            let from = pauses
                .iter()
                .filter(|pause| pause.stick_id == stick.stick_id && pause.end() > heard)
                .map(ApprovedPause::end)
                .fold(heard, OffsetDateTime::max);
            let span = OfflineSpan {
                stick_id: stick.stick_id.clone(),
                from,
                to: None,
                hub_outage: heard < self.started_at,
            };
            if self.store.open_offline(organization, &span)? {
                tracing::info!(stick = %stick.stick_id, "a stick went silent inside its contest window");
            }
        }
        Ok(())
    }

    /// The open alert and the spans of the last day of every stick of the organization, newest
    /// first, read once for the whole list.
    pub(crate) fn offline_by_stick(
        &self,
        organization: &str,
    ) -> Result<HashMap<StickId, Vec<OfflineSpan>>, StoreError> {
        let mut by_stick: HashMap<StickId, Vec<OfflineSpan>> = HashMap::new();
        for span in self
            .store
            .offline_spans(organization, (self.clock)() - SPANS_SHOWN)?
        {
            by_stick
                .entry(span.stick_id.clone())
                .or_default()
                .push(span);
        }
        Ok(by_stick)
    }
}

/// The times reports arrived through the queue, to the minute.
pub(crate) type QueuedMarks = BTreeSet<OffsetDateTime>;

/// A silence as the page shows it. `to` is missing while the `offline` alert is open.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct OfflineView {
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub to: Option<OffsetDateTime>,
    /// The Hub was down or unreachable during it: not held against the contestant.
    pub hub_outage: bool,
    /// A pause an organiser approved covers all of it: not held against the contestant (W5c).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approved: bool,
}

impl OfflineView {
    /// `span` as shown, approved when one of `approved` covers all of it, the `(from, end)` spans an
    /// organiser approved for the stick.
    pub(crate) fn of(span: &OfflineSpan, approved: &[(OffsetDateTime, OffsetDateTime)]) -> Self {
        Self {
            // A silence that outlasts the pause is not approved, so only one the pause covers whole.
            approved: span.to.is_some_and(|to| {
                approved
                    .iter()
                    .any(|(from, end)| *from <= span.from && to <= *end)
            }),
            from: span.from,
            to: span.to,
            hub_outage: span.hub_outage,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Round;
    use std::cell::Cell;

    #[test]
    fn a_credential_window_that_holds_now_does_not_ask_for_the_rounds() {
        let stick: Stick = serde_json::from_value(serde_json::json!({
            "stick_id": "stick-a", "token": "t", "team": "A", "site": "Lab", "contest": "Spring",
            "image": "x.img", "created_at": "2026-11-10T15:22:00",
            "credential_scope": { "contest_id": "7", "valid_from": "2026-11-12T10:00:00Z",
                                  "valid_until": "2026-11-12T15:00:00Z" }
        }))
        .expect("stick");
        let contests = [Contest {
            name: "Spring".to_owned(),
            default_profile_id: None,
            rounds: vec![Round {
                judge: JudgeKind::Codeforces,
                round_id: 7,
            }],
            notice_language: None,
            starts_at: None,
            ends_at: None,
        }];
        let asked = Cell::new(0);
        let now = OffsetDateTime::from_unix_timestamp(1_794_481_200).expect("11:00");
        let inside = windows_of(&stick, &contests, |_, _| {
            asked.set(asked.get() + 1);
            None
        })
        .any(|(start, end)| start <= now && now < end);
        assert!(inside);
        assert_eq!(
            asked.get(),
            0,
            "the judge was asked although the credential window held now"
        );
    }
}
