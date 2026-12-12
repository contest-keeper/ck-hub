//! Counts the bodies the Hub refused from each known stick, per hour (W1 1.2), so lost reports
//! show on the stick page instead of only in the log.
//!
//! The counts are kept in memory and written to the store every few seconds by
//! [`Hub::flush_refusals`], so a stick (or someone holding a stick id) that sends refused bodies
//! all the time costs one store write per stick and hour per flush, not one per body.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use ck_protocol::StickId;
use time::{Duration, OffsetDateTime};

use crate::hub::{Hub, Rejection};
use crate::lock::Locked;
use crate::store::{RefusalCounts, RefusalReason, StoreError};

/// The counts of one hour: what the store has, what is being written and what is still to be
/// written. All three are shown, so a flush never hides a count while its write is under way.
#[derive(Default, Clone, Copy)]
struct HourCounts {
    kept: RefusalCounts,
    writing: RefusalCounts,
    pending: RefusalCounts,
}

impl HourCounts {
    /// Stored, being written and still to write: a count is shown from the refusal on.
    fn shown(&self) -> RefusalCounts {
        let mut all = self.kept;
        all.merge(&self.writing);
        all.merge(&self.pending);
        all
    }

    fn unwritten(&self) -> bool {
        !self.pending.is_empty() || !self.writing.is_empty()
    }
}

#[derive(Default)]
struct StickRefusals {
    /// The store's counts were read once; before that `kept` holds only what this Hub wrote.
    loaded: bool,
    hours: BTreeMap<OffsetDateTime, HourCounts>,
}

#[derive(Default)]
pub(crate) struct RefusalBook {
    sticks: Mutex<HashMap<(String, StickId), StickRefusals>>,
    /// One flush, load or stick deletion at a time, so a load never reads a write it then counts
    /// again and a flush never writes the counts of a stick deleted meanwhile.
    pub(crate) io: Mutex<()>,
}

/// The start of the hour `at` is in.
pub(crate) fn hour_of(at: OffsetDateTime) -> OffsetDateTime {
    let into = at.unix_timestamp().rem_euclid(3600);
    at.replace_nanosecond(0).unwrap_or(at) - Duration::seconds(into)
}

/// The hours [`Hub::refused_last_hour`] adds up: the current one and the one before, so a refusal
/// stays visible for at least an hour.
fn window_start(now: OffsetDateTime) -> OffsetDateTime {
    hour_of(now) - Duration::hours(1)
}

/// What a refusal is counted as, or `None` when it is not one to count.
fn reason(rejection: &Rejection, queued: bool) -> Option<RefusalReason> {
    match (rejection, queued) {
        // The stick (or the queue) tries again later, or a queued copy of what the Hub already has
        // or an older heartbeat came in: nothing is lost.
        (Rejection::Unavailable, _)
        | (Rejection::TooManyRequests, false)
        | (Rejection::Conflict(_), true) => None,
        // The proxy answered 202 for it, so the stick dropped its copy.
        (_, true) => Some(RefusalReason::Queued),
        (Rejection::Unauthorized, false) => Some(RefusalReason::BadSignature),
        (Rejection::BadRequest(_), false) => Some(RefusalReason::Malformed),
        (Rejection::Conflict(_), false) => Some(RefusalReason::Replay),
    }
}

impl Hub {
    /// Counts a refused body of the stick named in `stick_header`. Only a stick the Hub knows is
    /// counted: anyone can name an id, and counting unknown ones would let them fill the store.
    pub(crate) fn count_refusal<T>(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        result: &Result<T, Rejection>,
        queued: bool,
    ) {
        let Err(rejection) = result else { return };
        let Some(reason) = reason(rejection, queued) else {
            return;
        };
        let Some(id) = stick_header.and_then(|header| StickId::parse(header).ok()) else {
            return;
        };
        let organization = match self.stick_secret(&id) {
            // Signed by the stick, but outside its credential's window or for another contest: a
            // stick left on after its contest sends these all the time, and none is lost or forged.
            Ok(Some((_, token, _)))
                if matches!(rejection, Rejection::Unauthorized)
                    && !token.expose().is_empty()
                    && signature
                        .is_some_and(|signature| ck_crypto::verify(&token, body, signature)) =>
            {
                return;
            }
            Ok(Some((organization, _, _))) => organization,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!("a refusal was not counted: {error}");
                return;
            }
        };
        self.metrics.count(crate::metrics::Metric::RefusedBodies);
        let now = (self.clock)();
        let mut sticks = self.refusals.sticks.locked();
        let stick = sticks.entry((organization, id)).or_default();
        stick
            .hours
            .entry(hour_of(now))
            .or_default()
            .pending
            .add(reason, 1);
        // Only written hours are let go; a pending one waits for the next flush.
        let oldest = window_start(now);
        stick
            .hours
            .retain(|hour, counts| *hour >= oldest || counts.unwritten());
    }

    /// Writes the counted refusals to the store. A count that cannot be written stays for the
    /// next flush.
    ///
    /// # Errors
    /// [`StoreError`] when a count could not be written; the others were.
    pub fn flush_refusals(&self) -> Result<(), StoreError> {
        let _one = self.refusals.io.locked();
        let taken: Vec<_> = {
            let mut sticks = self.refusals.sticks.locked();
            sticks
                .iter_mut()
                .flat_map(|(key, stick)| {
                    stick.hours.iter_mut().filter_map(move |(hour, counts)| {
                        (!counts.pending.is_empty()).then(|| {
                            counts.writing = std::mem::take(&mut counts.pending);
                            (key.clone(), *hour, counts.writing)
                        })
                    })
                })
                .collect()
        };
        let mut first_error = None;
        let oldest = window_start((self.clock)());
        // Written hours outside the window are let go. A stick with none left goes too, unless the
        // page has read its counts: then it stays, so a stick without refusals is not read again.
        self.refusals.sticks.locked().retain(|_, stick| {
            stick
                .hours
                .retain(|hour, counts| *hour >= oldest || counts.unwritten());
            stick.loaded || !stick.hours.is_empty()
        });
        for ((organization, id), hour, counts) in taken {
            // A count made just before its stick was archived or deleted is dropped, not written
            // back: only a stick that would still be counted is written.
            let written = match self.stick_secret(&id) {
                Ok(Some((owner, _, _))) if owner == organization => {
                    self.store.add_refusals(&organization, &id, hour, counts)
                }
                Ok(_) => {
                    self.forget_refusals(&organization, &id);
                    continue;
                }
                Err(error) => Err(error),
            };
            let mut sticks = self.refusals.sticks.locked();
            let Some(slot) = sticks
                .get_mut(&(organization, id))
                .and_then(|stick| stick.hours.get_mut(&hour))
            else {
                continue;
            };
            slot.writing = RefusalCounts::default();
            match written {
                Ok(()) => slot.kept.merge(&counts),
                Err(error) => {
                    slot.pending.merge(&counts);
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// The bodies of `stick` refused in the current and the previous hour, written or not.
    ///
    /// # Errors
    /// [`StoreError`] when the stored counts cannot be read.
    pub fn refused_last_hour(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<RefusalCounts, StoreError> {
        let since = window_start((self.clock)());
        let key = (organization.to_owned(), stick.clone());
        let loaded = self
            .refusals
            .sticks
            .locked()
            .get(&key)
            .is_some_and(|stick| stick.loaded);
        if !loaded {
            let _one = self.refusals.io.locked();
            let stored = self.store.refusals(organization, stick, since)?;
            let mut sticks = self.refusals.sticks.locked();
            let entry = sticks.entry(key.clone()).or_default();
            if !entry.loaded {
                // The store has every flushed count, including the ones this Hub wrote.
                for counts in entry.hours.values_mut() {
                    counts.kept = RefusalCounts::default();
                }
                for row in stored {
                    entry.hours.entry(row.hour).or_default().kept = row.counts;
                }
                entry.loaded = true;
            }
        }
        let mut total = RefusalCounts::default();
        if let Some(entry) = self.refusals.sticks.locked().get(&key) {
            for counts in entry.hours.range(since..).map(|(_, counts)| counts) {
                total.merge(&counts.shown());
            }
        }
        Ok(total)
    }
}

impl Hub {
    /// Forgets the counts of a deleted stick, so a later flush does not write them back.
    pub(crate) fn forget_refusals(&self, organization: &str, stick: &StickId) {
        self.refusals
            .sticks
            .locked()
            .remove(&(organization.to_owned(), stick.clone()));
    }
}

/// The warning a stick page shows when reports may be lost. Replays are left out: the stick
/// counts those as sent.
pub(crate) fn refusal_warning(counts: &RefusalCounts) -> Option<String> {
    if counts.lost() == 0 {
        return None;
    }
    let parts: Vec<String> = [
        (counts.bad_signature, "bad signature"),
        (counts.malformed, "unreadable"),
        (counts.queued, "refused from the queue"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect();
    Some(format!(
        "reports refused in the last hour: {}",
        parts.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_hour_starts_on_the_hour() {
        let at = time::macros::datetime!(2026-12-08 10:41:07.5 UTC);
        assert_eq!(hour_of(at), time::macros::datetime!(2026-12-08 10:00 UTC));
    }

    #[test]
    fn only_refusals_that_lose_or_repeat_a_body_are_counted() {
        let conflict = Rejection::Conflict(String::new());
        assert_eq!(reason(&Rejection::Unavailable, false), None);
        assert_eq!(reason(&Rejection::Unavailable, true), None);
        assert_eq!(reason(&Rejection::TooManyRequests, false), None);
        assert_eq!(reason(&conflict, true), None);
        assert_eq!(
            reason(&Rejection::TooManyRequests, true),
            Some(RefusalReason::Queued)
        );
        assert_eq!(
            reason(&Rejection::Unauthorized, true),
            Some(RefusalReason::Queued)
        );
        assert_eq!(
            reason(&Rejection::Unauthorized, false),
            Some(RefusalReason::BadSignature)
        );
        assert_eq!(
            reason(&Rejection::BadRequest("x"), false),
            Some(RefusalReason::Malformed)
        );
        assert_eq!(reason(&conflict, false), Some(RefusalReason::Replay));
    }

    #[test]
    fn a_count_being_written_is_still_shown() {
        let mut counts = HourCounts::default();
        counts.kept.add(RefusalReason::Malformed, 1);
        counts.writing.add(RefusalReason::BadSignature, 2);
        counts.pending.add(RefusalReason::Queued, 3);
        assert!(counts.unwritten());
        let shown = counts.shown();
        assert_eq!(
            (shown.malformed, shown.bad_signature, shown.queued),
            (1, 2, 3)
        );
        counts.pending = RefusalCounts::default();
        assert!(counts.unwritten(), "a write under way is not yet written");
    }

    #[test]
    fn a_replay_alone_is_no_warning() {
        let mut counts = RefusalCounts::default();
        counts.add(RefusalReason::Replay, 3);
        assert_eq!(refusal_warning(&counts), None);
        counts.add(RefusalReason::Queued, 1);
        assert_eq!(
            refusal_warning(&counts).as_deref(),
            Some("reports refused in the last hour: 1 refused from the queue")
        );
    }
}
