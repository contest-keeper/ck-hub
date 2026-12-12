//! Deleting one contestant (W7 7.3): exactly the documents the preview counts, found by the same
//! query, and an audit entry that holds counts and no personal data.

use crate::contestant_preview::{PreviewError, Selector};
use crate::hub::Hub;
use crate::retention::Counts;
use crate::store::{ScopedDoc, StoreError};

impl Hub {
    /// Deletes what the preview counts for the contestant, and returns what went, per kind.
    /// Running it again finds nothing more and returns zeros, so a retry after a failure is safe.
    ///
    /// The stored handle binding goes last: a retry by handle still finds the contestant until
    /// everything else is gone. Recordings go file first, then the row, and a file that cannot be
    /// removed stops the run, so no row is left without its file being known to exist.
    ///
    /// # Errors
    /// [`PreviewError`] when the contestant is not found, ambiguous, in a contest whose records
    /// cannot be attributed, or in a contest that is not over; [`PreviewError::Store`] when a
    /// read, a delete or the audit entry failed (nothing after it ran).
    pub(crate) fn delete_contestant(
        &self,
        organization: &str,
        include_registry: bool,
        actor: &str,
        name: &str,
        selector: &Selector,
    ) -> Result<Counts, PreviewError> {
        let selected = self.contestant_scope(organization, include_registry, name, selector)?;
        // Late reports (up to a day) would arrive after the deletion, which would then be a lie.
        if !self.window_is_over(selected.contest_end) {
            return Err(PreviewError::NotOver);
        }
        let docs = self.contestant_docs(
            organization,
            &selected.stick,
            selected.window,
            &selected.key(name),
        )?;
        // The entry goes first, with what this run is about to delete: if the entry cannot be kept
        // nothing is deleted, and a run that fails halfway has already recorded its work, so a
        // retry (which only finds what is left) cannot leave a deletion without a record.
        let mut planned = Counts::new();
        for doc in &docs {
            *planned.entry(doc.kind.to_owned()).or_insert(0) += 1;
        }
        if selected.binding.is_some() {
            planned.insert("roster_bindings".to_owned(), 1);
        }
        if !planned.is_empty() {
            // Counts per kind and the contest name; never the stick, the handle or any content.
            let what = format!(
                "deleted one contestant of contest \"{name}\": {}",
                planned
                    .iter()
                    .filter(|(_, count)| **count > 0)
                    .map(|(kind, count)| format!("{kind} {count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            self.try_note(organization, actor, what, None, (self.clock)())?;
        }
        // Every name the preview shows is there, also with none, so the two can be compared.
        let mut counts = crate::contestant_preview::count_docs(&[]);
        let result = self.remove_docs(organization, &docs, &mut counts);
        let forgot = self.forget_event_total(organization, &selected.stick, true);
        if result.is_ok() {
            counts.insert(
                "roster_bindings".to_owned(),
                u64::from(selected.binding.is_some()),
            );
        }
        result?;
        forgot?;
        if let Some(round) = selected.binding {
            self.store
                .delete_roster_binding(organization, &selected.stick, name, round)?;
        }
        Ok(counts)
    }

    fn remove_docs(
        &self,
        organization: &str,
        docs: &[ScopedDoc],
        counts: &mut Counts,
    ) -> Result<(), StoreError> {
        for doc in docs {
            let is_media = matches!(
                doc.kind,
                "recording_uploads" | "screenshot_uploads" | "evidence_logs" | "dispute_exports"
            );
            if is_media {
                let id = doc.id.strip_prefix("rec:").unwrap_or(&doc.id);
                if let Some(recording) = self.store.recording(organization, id)? {
                    let Some((blobs, _)) = self.recordings.as_ref() else {
                        return Err(StoreError(
                            "recording storage is not set up, so the files cannot be removed"
                                .to_owned(),
                        ));
                    };
                    blobs
                        .delete(&recording.blob(organization))
                        .map_err(|_| StoreError("a recording file was not removed".to_owned()))?;
                }
            }
            if self.store.delete_contestant_doc(organization, doc)? {
                *counts.entry(doc.kind.to_owned()).or_insert(0) += 1;
            }
        }
        Ok(())
    }
}
