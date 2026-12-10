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
        let docs = self
            .store
            .contestant_docs(organization, &selected.stick, selected.window)?;
        let mut counts = Counts::new();
        let result = self.remove_docs(organization, &docs, &mut counts);
        self.forget_event_total(&selected.stick);
        let binding_is_left = selected.binding.is_some();
        if result.is_ok() && binding_is_left {
            // Counted before it is removed: the entry must exist before the last step, so a crash
            // between them cannot leave a deletion without its entry.
            counts.insert("roster_bindings".to_owned(), 1);
        }
        let total: u64 = counts.values().sum();
        if total > 0 {
            // Counts per kind and the contest name; never the stick, the handle or any content.
            let what = format!(
                "deleted one contestant of contest \"{name}\": {}",
                counts
                    .iter()
                    .map(|(kind, count)| format!("{kind} {count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if let Err(error) =
                self.try_note(organization, actor, what.clone(), None, (self.clock)())
            {
                // The documents are gone: keep the counts somewhere, and a retry will not repeat them.
                tracing::error!("the deletion entry was not kept ({what}): {error}");
                return Err(error.into());
            }
        }
        result?;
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
            let is_media = matches!(doc.kind, "recording_uploads" | "screenshot_uploads");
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
