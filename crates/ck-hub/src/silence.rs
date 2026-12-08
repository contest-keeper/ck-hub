//! The live silence alert (W1 1.6): a stick inside its contest window that sends no heartbeat for
//! [`OFFLINE_AFTER`] opens an `offline` alert, and its next heartbeat closes it, which leaves the
//! offline span on the stick.
//!
//! A silence the Hub itself caused is marked as a Hub outage, so it is not held against the
//! contestant: one that began before this Hub started (it was down or being deployed), or one in
//! which reports arrived through the ingress queue (the proxy could not reach the Hub).

use std::collections::BTreeSet;

use ck_protocol::StickId;
use time::{Duration, OffsetDateTime};

use crate::hub::Hub;
use crate::lock::Locked;
use crate::store::{Contest, OfflineSpan, Stick, StoreError};

/// Three heartbeat intervals of 15 s.
pub const OFFLINE_AFTER: Duration = Duration::seconds(45);
/// How long the closed spans of a stick are shown on its page.
const SPANS_SHOWN: Duration = Duration::hours(24);
/// How long the times of queued reports are remembered: longer than any silence worth an alert.
const QUEUED_KEPT: Duration = Duration::days(1);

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
        if stick
            .credential_scope
            .as_ref()
            .is_some_and(|scope| scope.valid_from <= now && now < scope.valid_until)
        {
            return true;
        }
        contests
            .iter()
            .filter(|contest| contest.name == stick.contest)
            .flat_map(|contest| &contest.rounds)
            .filter_map(|round| self.round_of(round.judge, round.round_id))
            .any(|window| window.start <= now && now < window.end)
    }

    /// Opens and closes the `offline` alerts of every organization. Runs every 10 s.
    ///
    /// # Errors
    /// [`StoreError`] when the sticks or the alerts cannot be read or kept.
    pub fn check_silence(&self) -> Result<(), StoreError> {
        for organization in self.store.organizations()? {
            self.check_silence_of(&organization.id)?;
        }
        Ok(())
    }

    fn check_silence_of(&self, organization: &str) -> Result<(), StoreError> {
        let now = (self.clock)();
        let contests = self.contests(organization)?;
        let open = self.store.open_offline_spans(organization)?;
        for stick in self.stick_entries(organization)? {
            let open_span = open.iter().find(|span| span.stick_id == stick.stick_id);
            let usable = !stick.token.expose().is_empty()
                && stick.retired_at.is_none()
                && stick.archived_at.is_none()
                && stick.deleted_at.is_none();
            let last = self
                .store
                .last_heartbeat(organization, &stick.stick_id)?
                .map(|seen| seen.received_at);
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
            let span = OfflineSpan {
                stick_id: stick.stick_id.clone(),
                from: heard,
                to: None,
                hub_outage: heard < self.started_at,
            };
            if self.store.open_offline(organization, &span)? {
                tracing::info!(stick = %stick.stick_id, "a stick went silent inside its contest window");
            }
        }
        Ok(())
    }

    /// The open alert of `stick` and its spans of the last day, newest first.
    pub(crate) fn offline_of(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<OfflineSpan>, StoreError> {
        self.store
            .offline_spans(organization, stick, (self.clock)() - SPANS_SHOWN)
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
}

impl From<OfflineSpan> for OfflineView {
    fn from(span: OfflineSpan) -> Self {
        Self {
            from: span.from,
            to: span.to,
            hub_outage: span.hub_outage,
        }
    }
}
