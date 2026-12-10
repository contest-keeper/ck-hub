//! A dispute export (W7 7.6): one contestant's evidence as a ZIP in recording storage, handed over
//! through a short read-only link and removed after 24 hours.

use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::Mutex;

use serde_json::json;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::commands::new_command_id;
use crate::contestant_preview::{PreviewError, Selector};
use crate::hub::Hub;
use crate::lock::Locked;
use crate::recordings::{Blobs, CHUNK_BYTES, Kind, Recording, block_id};
use crate::report::ContestReport;
use crate::store::StoreError;

/// How long a finished export stays in storage.
const KEEP: Duration = Duration::hours(24);

/// The marker rows of exports sit under this stick name. The underscore makes it no stick ID, so no
/// stick route can list or zip them, and the hourly recording purge removes blob and row together,
/// retrying a failed delete (so "24 hours" is up to 25).
pub(crate) const MARKER_STICK: &str = "dispute_export";

const NOT_IN_EXPORT: &[&str] = &[
    "Submissions",
    "Roster flags",
    "Roster CSV names",
    "Approved pauses",
];

pub(crate) enum ExportError {
    Scope(PreviewError),
    /// No recording storage, or one that cannot sign a read-only link.
    NoStorage,
    Failed,
    /// This organization's other export is still being built.
    Busy,
}

/// Holds the one export slot of an organization until dropped.
struct Slot<'a>(&'a Mutex<HashSet<String>>, String);

impl<'a> Slot<'a> {
    fn take(set: &'a Mutex<HashSet<String>>, organization: &str) -> Option<Self> {
        set.locked()
            .insert(organization.to_owned())
            .then(|| Self(set, organization.to_owned()))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.locked().remove(&self.1);
    }
}

impl From<PreviewError> for ExportError {
    fn from(error: PreviewError) -> Self {
        Self::Scope(error)
    }
}

impl From<StoreError> for ExportError {
    fn from(error: StoreError) -> Self {
        tracing::error!("{error}");
        Self::Failed
    }
}

/// Streams a ZIP into storage one block at a time, so memory stays at one block.
struct BlobWriter<'a> {
    blobs: &'a dyn Blobs,
    blob: &'a str,
    buffer: Vec<u8>,
    ids: Vec<String>,
}

impl BlobWriter<'_> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        let id = block_id(u32::try_from(self.ids.len()).map_err(io::Error::other)?);
        self.blobs
            .put_block(self.blob, &id, bytes)
            .map_err(|_| io::Error::other("storage refused a block"))?;
        self.ids.push(id);
        Ok(())
    }

    /// Storage ignores a delete of a blob that was never committed, and its blocks would linger for
    /// days, so what was staged is committed first and then deleted by the caller.
    fn abort(&mut self) {
        let _ = self.blobs.commit(self.blob, &self.ids, "application/zip");
    }

    fn finish(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            let last = std::mem::take(&mut self.buffer);
            self.put(&last)?;
        }
        self.blobs
            .commit(self.blob, &self.ids, "application/zip")
            .map_err(|_| io::Error::other("storage refused the archive"))
    }
}

impl Write for BlobWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        while self.buffer.len() >= CHUNK_BYTES {
            let rest = self.buffer.split_off(CHUNK_BYTES);
            let full = std::mem::replace(&mut self.buffer, rest);
            self.put(&full)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn rfc3339(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).expect("a valid time")
}

impl Hub {
    /// Builds the export of the contestant `selector` names and returns its signed link.
    ///
    /// Only what the deletion preview counts goes in: the verified stick and window, and no binding is
    /// inferred or written. The marker row is kept before the first block, so a failure anywhere
    /// leaves something for the purge to retry.
    pub(crate) fn dispute_export(
        &self,
        organization: &str,
        include_registry: bool,
        contest: &str,
        selector: &Selector,
        actor: &str,
    ) -> Result<String, ExportError> {
        let result =
            self.build_dispute_export(organization, include_registry, contest, selector, actor);
        if let Err(error) = &result {
            let why = match error {
                ExportError::Scope(_) => "refused",
                ExportError::NoStorage => "failed: no storage",
                ExportError::Failed => "failed",
                ExportError::Busy => "refused: another export is running",
            };
            // A refused or failed export is logged too; the entry is best effort, the error stands.
            self.note(
                organization,
                actor,
                format!(
                    "a dispute export in contest {} {why}",
                    contest.chars().take(80).collect::<String>()
                ),
                None,
            );
        }
        result
    }

    fn build_dispute_export(
        &self,
        organization: &str,
        include_registry: bool,
        contest: &str,
        selector: &Selector,
        actor: &str,
    ) -> Result<String, ExportError> {
        let scope = self.contestant_scope(organization, include_registry, contest, selector)?;
        let (blobs, _) = self.recordings.as_ref().ok_or(ExportError::NoStorage)?;
        // shortcut: one export at a time per organization on this instance, no daily cap; add one
        // when a store count of the markers is possible (the marker stick is no StickId).
        let _slot = Slot::take(&self.exporting, organization).ok_or(ExportError::Busy)?;
        let stick = &scope.stick;
        let now = (self.clock)();
        let id = new_command_id();
        let marker = Recording {
            id: id.clone(),
            stick_id: MARKER_STICK.to_owned(),
            // `<stick>:<window start>:<id>` ties the export to its contestant and contest, so a deletion finds it.
            file: format!("{stick}:{}:{id}", scope.window.start.unix_timestamp()),
            kind: Kind::Video,
            size: 0,
            sha256: "0".repeat(64),
            started_at: None,
            duration_s: None,
            next_chunk: 0,
            created_at: now,
            completed_at: Some(now),
            expires_at: Some(now + KEEP),
        };
        let blob = marker.blob(organization);
        // A storage that cannot sign a link is refused before anything is written.
        let sign = |at| {
            blobs.attachment_link(&blob, "attachment; filename*=UTF-8''dispute-export.zip", at)
        };
        sign(now)
            .map_err(|_| ExportError::Failed)?
            .ok_or(ExportError::NoStorage)?;
        if !self.store.add_recording(organization, &marker)? {
            return Err(ExportError::Failed);
        }
        let built = self.write_export(organization, include_registry, contest, &scope, &blob, now);
        if let Err(error) = built {
            tracing::warn!("a dispute export failed: {error}");
            // Remove what was written now; if storage refuses, the marker stays for the purge.
            if blobs.delete(&blob).is_ok() {
                self.store.delete_recording(organization, &marker.id)?;
            }
            return Err(ExportError::Failed);
        }
        // Signed only now: a big export must not use up the five minutes while it is built.
        let url = sign((self.clock)())
            .map_err(|_| ExportError::Failed)?
            .ok_or(ExportError::NoStorage)?;
        // The link is handed out only once the audit entry is stored.
        if let Err(error) = self.try_note(
            organization,
            actor,
            format!("exported the dispute evidence of stick {stick} in contest {contest}"),
            Some(stick.as_str()),
            (self.clock)(),
        ) {
            tracing::warn!("the dispute export audit entry failed: {}", error.0);
            if blobs.delete(&blob).is_ok() {
                self.store.delete_recording(organization, &marker.id)?;
            }
            return Err(ExportError::Failed);
        }
        Ok(url)
    }

    /// The deletion and the preview count this scope in the store; an export that holds another
    /// number of reports or notes is logged. Logged, not refused: a late report can land between
    /// the two reads. Media stays outside the check: an unfinished upload is counted there but
    /// cannot be exported.
    fn same_scope_as_deletion(
        &self,
        organization: &str,
        stick: &ck_protocol::StickId,
        window: crate::judge::RoundWindow,
        who: &crate::store::ContestantKey<'_>,
        events: usize,
        notes: usize,
    ) -> io::Result<()> {
        let docs = self
            .store
            .contestant_docs(organization, stick, window, who)
            .map_err(|error| io::Error::other(error.0))?;
        let counted = |kinds: &[&str]| docs.iter().filter(|doc| kinds.contains(&doc.kind)).count();
        if counted(&["events", "evidence_refs", "self_test_results"]) != events
            || counted(&["organizer_notes"]) != notes
        {
            tracing::warn!("the dispute export scope differs from the deletion scope");
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // Writes the archive in one pass, in file order.
    fn write_export(
        &self,
        organization: &str,
        include_registry: bool,
        contest: &str,
        scope: &crate::contestant_preview::Scope,
        blob: &str,
        now: OffsetDateTime,
    ) -> io::Result<()> {
        let (stick, window) = (&scope.stick, scope.window);
        let failed = |error: StoreError| io::Error::other(error.0);
        // The same rule as the preview's event count: a report with a doubtful time is not attributed.
        let events: Vec<_> = self
            .store
            .events(organization, stick)
            .map_err(failed)?
            .into_iter()
            .filter(|item| {
                crate::contestant_preview::event_in_scope(
                    window,
                    item.event.sent_at.as_offset_date_time(),
                    item.received_at,
                )
            })
            .map(|item| {
                json!({"received_at": rfc3339(item.received_at), "integrity": item.integrity,
                       "event": item.event})
            })
            .collect();
        let notes: Vec<_> = self
            .store
            .organizer_notes_of(organization, stick, u32::MAX)
            .map_err(failed)?
            .into_iter()
            .filter(|note| (window.start..window.end).contains(&note.at))
            .collect();
        self.same_scope_as_deletion(
            organization,
            stick,
            window,
            &scope.key(contest),
            events.len(),
            notes.len(),
        )?;
        let sticks = self
            .stick_entries_with_registry(organization, include_registry)
            .map_err(failed)?;
        let entry = sticks
            .iter()
            .find(|entry| entry.stick_id == *stick)
            .ok_or_else(|| io::Error::other("the stick is gone"))?;
        let offline = self
            .store
            .offline_spans(organization, OffsetDateTime::UNIX_EPOCH)
            .map_err(failed)?;
        // shortcut: no roster flags (they need the binding-writing evidence read) and no
        // submissions; the report says so in `unavailable`. Add both when that read is split.
        let report_stick = self
            .jury_stick(
                organization,
                entry,
                Some(window),
                now,
                &offline,
                &[],
                scope.handle.clone(),
            )
            .map_err(failed)?;
        let mut report = ContestReport::assemble(
            contest.to_owned(),
            Some(window),
            Vec::new(),
            vec![report_stick],
            now,
        );
        report.rehearsal = scope.rehearsal;
        report.unavailable = NOT_IN_EXPORT;
        let archive = self
            .scoped_recordings(organization, stick, window)
            .map_err(failed)?
            .ok_or_else(|| io::Error::other("no recording storage"))?;
        let files: Vec<_> = ["events.json", "notes.json", "report.json", "index.json"]
            .into_iter()
            .chain(archive.names())
            .collect();
        let index = json!({
            "contest": contest,
            "stick_id": stick,
            "handle": scope.handle,
            "window": window,
            "created_at": rfc3339(now),
            "files": files,
        });
        let archive = archive.with_extras(vec![
            (
                "events.json".to_owned(),
                serde_json::to_vec_pretty(&events)?,
            ),
            ("notes.json".to_owned(), serde_json::to_vec_pretty(&notes)?),
            (
                "report.json".to_owned(),
                serde_json::to_vec_pretty(&report)?,
            ),
            ("index.json".to_owned(), serde_json::to_vec_pretty(&index)?),
        ]);
        let (blobs, _) = self
            .recordings
            .as_ref()
            .ok_or_else(|| io::Error::other("no recording storage"))?;
        let mut out = BlobWriter {
            blobs: blobs.as_ref(),
            blob,
            buffer: Vec::new(),
            ids: Vec::new(),
        };
        if let Err(error) = archive.write_zip(&mut out).and_then(|()| out.finish()) {
            out.abort();
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_organization_has_one_export_slot() {
        let set = super::Mutex::default();
        let first = super::Slot::take(&set, "a").expect("free");
        assert!(super::Slot::take(&set, "a").is_none());
        assert!(super::Slot::take(&set, "b").is_some());
        drop(first);
        assert!(super::Slot::take(&set, "a").is_some());
    }

    #[test]
    fn the_marker_stick_is_no_stick_id() {
        assert!(ck_protocol::StickId::parse(super::MARKER_STICK).is_err());
    }
}
