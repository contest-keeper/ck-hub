//! Counts-only contestant preview. The selected stick and time window must belong to the same contest.

use ck_protocol::StickId;

use crate::contests::profile_window;
use crate::hub::Hub;
use crate::judge::RoundWindow;
use crate::retention::Counts;
use crate::roster::contest_of;
use crate::store::StoreError;
use crate::submissions::roster_sightings;

pub(crate) enum Selector {
    Stick(StickId),
    Handle(String),
}

pub(crate) enum PreviewError {
    NotFound,
    Ambiguous,
    MultipleRounds,
    UnknownWindow,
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
        let mut counts = self
            .store
            .contestant_counts(organization, &scope.stick, scope.window)?;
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
            selected = Some((stick.stick_id, window, bound.map(|bound| bound.handle)));
        }
        let (stick, window, handle) = selected.ok_or(PreviewError::NotFound)?;
        if another_sighting {
            return Err(PreviewError::Ambiguous);
        }
        Ok(Scope {
            stick,
            window,
            handle,
        })
    }
}
