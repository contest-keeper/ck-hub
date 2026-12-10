//! Counts-only contestant preview. The selected stick and time window must belong to the same contest.

use ck_protocol::StickId;

use crate::contests::profile_window;
use crate::hub::Hub;
use crate::judge::RoundWindow;
use crate::retention::Counts;
use crate::roster::contest_of;
use crate::store::{Round, StoreError};
use crate::submissions::MAX_LATE;
use crate::submissions::roster_sightings;

/// Whether a report belongs to the contestant of `window`: sent inside it, and not later than the
/// grace for late reports. The one rule of the preview, the deletion and the dispute export; a report
/// with a doubtful time is not attributed.
pub(crate) fn event_in_scope(
    window: RoundWindow,
    sent_at: time::OffsetDateTime,
    received_at: time::OffsetDateTime,
) -> bool {
    (window.start..window.end).contains(&sent_at)
        && sent_at <= received_at
        && received_at - sent_at <= MAX_LATE
}

pub(crate) enum Selector {
    Stick(StickId),
    Handle(String),
}

pub(crate) enum PreviewError {
    NotFound,
    Ambiguous,
    MultipleRounds,
    UnknownWindow,
    /// Reports may still arrive for this contest, so a deletion would not be complete.
    NotOver,
    Store(StoreError),
}

impl From<StoreError> for PreviewError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// The one verified stick of a contestant, with the time window their evidence is read from.
pub(crate) struct Scope {
    pub stick: StickId,
    pub window: RoundWindow,
    /// The judge handle bound to the stick, when there is a stored binding.
    pub handle: Option<String>,
    /// The round of the stored handle binding, when there is one.
    pub binding: Option<Round>,
    /// The round of the contest, when it has exactly one.
    pub round: Option<Round>,
    /// The handle the contestant is known by: the bound one, or the first one seen.
    pub person: Option<String>,
    /// The end of the contest itself, before a stick's credential scope narrowed the window.
    pub contest_end: time::OffsetDateTime,
    /// The contest is a practice run; the export report says so.
    pub rehearsal: bool,
}

impl Scope {
    pub(crate) fn key<'a>(&'a self, contest: &'a str) -> crate::store::ContestantKey<'a> {
        crate::store::ContestantKey {
            contest,
            round: self.round,
            handle: self.person.as_deref(),
        }
    }
}

impl Hub {
    pub(crate) fn contestant_preview(
        &self,
        organization: &str,
        include_registry: bool,
        name: &str,
        selector: &Selector,
    ) -> Result<Counts, PreviewError> {
        let scope = self.contestant_scope(organization, include_registry, name, selector)?;
        let docs = self.contestant_docs(
            organization,
            &scope.stick,
            scope.window,
            &scope.key(name),
        )?;
        let mut counts = count_docs(&docs);
        counts.insert(
            "roster_bindings".to_owned(),
            u64::from(scope.handle.is_some()),
        );
        Ok(counts)
    }

    /// Reads only: it never infers or writes a binding.
    pub(crate) fn contestant_scope(
        &self,
        organization: &str,
        include_registry: bool,
        name: &str,
        selector: &Selector,
    ) -> Result<Scope, PreviewError> {
        let contests = self.store.contests(organization)?;
        let contest = contests
            .iter()
            .find(|contest| contest.name == name)
            .ok_or(PreviewError::NotFound)?;
        let round = match contest.rounds.as_slice() {
            [] if matches!(selector, Selector::Stick(_)) => None,
            [] => return Err(PreviewError::NotFound),
            [round] => Some(*round),
            _ => return Err(PreviewError::MultipleRounds),
        };
        let window = profile_window(&*self.store, organization, contest)?
            .or_else(|| round.and_then(|round| self.round_of(round.judge, round.round_id)))
            .filter(|window| window.start < window.end && window.start <= (self.clock)())
            .ok_or(PreviewError::UnknownWindow)?;
        let contest_end = window.end;
        let mut selected = None;
        let mut another_sighting = false;
        for stick in self.stick_entries_with_registry(organization, include_registry)? {
            if contest_of(&stick, &contests).is_none_or(|assigned| assigned.name != name)
                || matches!(selector, Selector::Stick(wanted) if *wanted != stick.stick_id)
            {
                continue;
            }
            let window = stick
                .credential_scope
                .as_ref()
                .map_or(window, |scope| RoundWindow {
                    start: window.start.max(scope.valid_from),
                    end: window.end.min(scope.valid_until),
                });
            if window.start >= window.end {
                if matches!(selector, Selector::Stick(_)) {
                    return Err(PreviewError::UnknownWindow);
                }
                continue;
            }
            let id = &stick.stick_id;
            let (bound, seen) = if let Some(round) = round {
                // A preview reads existing bindings, even when there is an unbound sighting.
                let bound = self
                    .store
                    .bound_handle(organization, id, name, round, None)?
                    .filter(|bound| (window.start..window.end).contains(&bound.at));
                let seen = roster_sightings(
                    &self.store.roster_events(organization, id)?,
                    round,
                    (window.start, window.end),
                );
                (bound, seen)
            } else {
                (None, Vec::new())
            };
            if let Selector::Handle(wanted) = selector
                && !bound
                    .as_ref()
                    .is_some_and(|bound| bound.handle.eq_ignore_ascii_case(wanted))
            {
                another_sighting |= seen
                    .iter()
                    .any(|entry| entry.handle.eq_ignore_ascii_case(wanted));
                continue;
            }
            let mut handles = bound.iter().chain(&seen);
            let switched = handles.next().is_some_and(|first| {
                handles.any(|entry| !entry.handle.eq_ignore_ascii_case(&first.handle))
            });
            if switched || selected.is_some() {
                return Err(PreviewError::Ambiguous);
            }
            let binding = bound.is_some().then_some(round).flatten();
            let person = bound.iter().chain(&seen).next().map(|b| b.handle.clone());
            selected = Some((
                stick.stick_id,
                window,
                bound.map(|bound| bound.handle),
                binding,
                person,
            ));
        }
        let (stick, window, handle, binding, person) = selected.ok_or(PreviewError::NotFound)?;
        if another_sighting {
            return Err(PreviewError::Ambiguous);
        }
        Ok(Scope {
            stick,
            window,
            handle,
            binding,
            round,
            person,
            contest_end,
            rehearsal: contest.rehearsal,
        })
    }

    /// Whether late reports of a contest that ended at `end` can no longer arrive.
    pub(crate) fn window_is_over(&self, end: time::OffsetDateTime) -> bool {
        end.checked_add(MAX_LATE)
            .is_some_and(|last| last <= (self.clock)())
    }
}

/// Documents per preview name; every name is there, also with none (`pauses` only when found).
pub(crate) fn count_docs(docs: &[crate::store::ScopedDoc]) -> Counts {
    let mut counts = Counts::new();
    for name in [
        "events",
        "evidence_refs",
        "self_test_results",
        "recording_uploads",
        "screenshot_uploads",
        "evidence_logs",
        "organizer_notes",
        "dispute_exports",
        "contest_names",
        "judge_submissions",
        "heartbeats",
        "boots",
        "offline_spans",
    ] {
        counts.insert(name.to_owned(), 0);
    }
    for doc in docs {
        *counts.entry(doc.kind.to_owned()).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
#[test]
fn a_report_is_in_scope_only_inside_the_window_and_the_late_grace() {
    use time::macros::datetime;
    let window = RoundWindow {
        start: datetime!(2026-01-01 10:00 UTC),
        end: datetime!(2026-01-01 12:00 UTC),
    };
    let inside = datetime!(2026-01-01 11:00 UTC);
    assert!(event_in_scope(window, inside, inside));
    assert!(!event_in_scope(
        window,
        datetime!(2026-01-01 09:59 UTC),
        inside
    ));
    assert!(!event_in_scope(window, window.end, window.end));
    assert!(event_in_scope(window, inside, inside + MAX_LATE));
    assert!(!event_in_scope(
        window,
        inside,
        inside - time::Duration::SECOND
    ));
    assert!(!event_in_scope(
        window,
        inside,
        inside + MAX_LATE + time::Duration::SECOND
    ));
}
