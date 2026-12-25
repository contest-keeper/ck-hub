//! Recordings, in the partition of their organization. Id `rec:<recording id>`. A second
//! document, `recfile:<hash of stick and file name>`, is created in the same batch: it is what
//! keeps one file name of a stick to one recording. Both carry the `stick` field.

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use time::OffsetDateTime;

use super::commands::ord;
use super::{CosmosStore, failed, from_micros, micros};
use crate::recordings::{Kind, Recording};
use crate::store::StoreError;
use azure_data_cosmos::TransactionalBatch;
use azure_data_cosmos::options::{BatchDeleteOptions, BatchReplaceOptions, Precondition};

#[derive(Serialize, Deserialize)]
struct RecordingDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    file: String,
    media: String,
    size: u64,
    sha256: String,
    started_us: Option<i64>,
    duration_s: Option<u64>,
    next_chunk: u32,
    created_us: i64,
    completed_us: Option<i64>,
    expires_us: Option<i64>,
    ord: String,
}

#[derive(Serialize, Deserialize)]
struct FileDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
}

fn doc_id(id: &str) -> String {
    super::hashed_id("rec", id, "")
}

/// File names can hold characters an id may not, so the id uses a hash of stick and name.
fn file_id(stick: &str, file: &str) -> String {
    let hash = Sha256::digest(format!("{stick}\n{file}"));
    let hex = hash.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    format!("recfile:{hex}")
}

fn from_doc(doc: RecordingDoc) -> Result<Recording, StoreError> {
    Ok(Recording {
        id: doc.id.strip_prefix("rec:").unwrap_or(&doc.id).to_owned(),
        stick_id: doc.stick,
        file: doc.file,
        kind: Kind::parse(&doc.media).ok_or_else(|| failed("a recording has an unknown kind"))?,
        size: doc.size,
        sha256: doc.sha256,
        started_at: doc.started_us.map(from_micros).transpose()?,
        duration_s: doc.duration_s,
        next_chunk: doc.next_chunk,
        created_at: from_micros(doc.created_us)?,
        completed_at: doc.completed_us.map(from_micros).transpose()?,
        expires_at: doc.expires_us.map(from_micros).transpose()?,
    })
}

impl CosmosStore {
    // Cosmos has no row-level security: every call below uses `organization` as the partition.
    pub(super) fn x_add_recording(
        &self,
        organization: &str,
        recording: &Recording,
    ) -> Result<bool, StoreError> {
        let created_us = micros(recording.created_at);
        let doc = RecordingDoc {
            id: doc_id(&recording.id),
            pk: organization.to_owned(),
            kind: "recording".to_owned(),
            stick: recording.stick_id.clone(),
            file: recording.file.clone(),
            media: recording.kind.as_str().to_owned(),
            size: recording.size,
            sha256: recording.sha256.clone(),
            started_us: recording.started_at.map(micros),
            duration_s: recording.duration_s,
            next_chunk: recording.next_chunk,
            created_us,
            completed_us: recording.completed_at.map(micros),
            expires_us: recording.expires_at.map(micros),
            ord: ord(created_us, &recording.id),
        };
        let lookup = FileDoc {
            id: file_id(&recording.stick_id, &recording.file),
            pk: organization.to_owned(),
            kind: "recfile".to_owned(),
            stick: recording.stick_id.clone(),
        };
        let batch = TransactionalBatch::new(organization.to_owned())
            .create_item(&lookup)
            .and_then(|batch| batch.create_item(&doc))
            .map_err(failed)?;
        if self.commit(batch)? {
            return Ok(true);
        }
        // Either the file name is taken (the answer), or the batch failed for another reason.
        if self.read::<FileDoc>(organization, &lookup.id)?.is_some() {
            Ok(false)
        } else {
            Err(failed("the recording could not be kept"))
        }
    }

    pub(super) fn x_recording(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Recording>, StoreError> {
        self.read::<RecordingDoc>(organization, &doc_id(id))?
            .map(|(doc, _)| from_doc(doc))
            .transpose()
    }

    pub(super) fn x_recordings_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<Recording>, StoreError> {
        self.query_docs::<RecordingDoc>(
            organization,
            &format!(
                "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'recording' \
                 AND c.stick = @stick ORDER BY c.ord DESC"
            ),
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
            ],
        )?
        .into_iter()
        .map(from_doc)
        .collect()
    }

    pub(super) fn x_recording_of_file(
        &self,
        organization: &str,
        stick: &StickId,
        file: &str,
    ) -> Result<Option<Recording>, StoreError> {
        self.query_docs::<RecordingDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'recording' AND c.stick = @stick \
             AND c.file = @file",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
                ("@file", file.into()),
            ],
        )?
        .into_iter()
        .next()
        .map(from_doc)
        .transpose()
    }

    /// Counted by the database: a stick has thousands of recordings, and every upload asks.
    pub(super) fn x_upload_totals(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<(u64, u64), StoreError> {
        let one = |what: &str, extra: &str| {
            self.query_docs::<u64>(
                organization,
                &format!(
                    "SELECT VALUE {what} FROM c WHERE c.pk = @pk AND c.kind = 'recording' \
                     AND c.stick = @stick{extra}"
                ),
                &[
                    ("@pk", organization.into()),
                    ("@stick", stick.as_str().into()),
                ],
            )
            .map(|found| found.first().copied().unwrap_or(0))
        };
        Ok((
            one("COUNT(1)", " AND IS_NULL(c.completed_us)")?,
            one("SUM(c.size)", "")?,
        ))
    }

    pub(super) fn x_evidence_recordings_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<Recording>, StoreError> {
        self.query_docs::<RecordingDoc>(
            organization,
            &format!(
                "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'recording' \
                 AND c.stick = @stick AND c.media IN ('log', 'snapshot') ORDER BY c.ord DESC"
            ),
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
            ],
        )?
        .into_iter()
        .map(from_doc)
        .collect()
    }

    pub(super) fn x_last_recording_upload(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Option<OffsetDateTime>, StoreError> {
        self.query_docs::<i64>(
            organization,
            "SELECT TOP 1 VALUE c.completed_us FROM c WHERE c.pk = @pk AND c.kind = 'recording' \
             AND c.stick = @stick AND IS_NUMBER(c.completed_us) ORDER BY c.completed_us DESC",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
            ],
        )?
        .into_iter()
        .next()
        .map(from_micros)
        .transpose()
    }

    pub(super) fn x_advance_recording(
        &self,
        organization: &str,
        id: &str,
        index: u32,
    ) -> Result<bool, StoreError> {
        let changed = self.update_doc::<RecordingDoc, _>(organization, &doc_id(id), |doc| {
            if doc.next_chunk != index || doc.completed_us.is_some() {
                return false;
            }
            doc.next_chunk = index.saturating_add(1);
            true
        })?;
        Ok(changed == Some(true))
    }

    pub(super) fn x_complete_recording(
        &self,
        organization: &str,
        id: &str,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let changed = self.update_doc::<RecordingDoc, _>(organization, &doc_id(id), |doc| {
            if doc.completed_us.is_some() {
                return false;
            }
            doc.completed_us = Some(micros(now));
            doc.expires_us = Some(micros(expires_at));
            true
        })?;
        Ok(changed == Some(true))
    }

    pub(super) fn x_due_recordings(
        &self,
        organization: &str,
        now: OffsetDateTime,
        abandoned_before: OffsetDateTime,
    ) -> Result<Vec<Recording>, StoreError> {
        self.query_docs::<RecordingDoc>(
            organization,
            "SELECT TOP 200 * FROM c WHERE c.pk = @pk AND c.kind = 'recording' \
             AND ((NOT IS_NULL(c.completed_us) AND c.expires_us < @now) \
                  OR (IS_NULL(c.completed_us) AND c.created_us < @abandoned)) \
             ORDER BY c.ord ASC",
            &[
                ("@pk", organization.into()),
                ("@now", micros(now).into()),
                ("@abandoned", micros(abandoned_before).into()),
            ],
        )?
        .into_iter()
        .map(from_doc)
        .collect()
    }

    pub(super) fn x_delete_recording(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<(), StoreError> {
        let Some((doc, _)) = self.read::<RecordingDoc>(organization, &doc_id(id))? else {
            return Ok(());
        };
        // Both documents go together, so the file name is free again.
        let batch = TransactionalBatch::new(organization.to_owned())
            .delete_item(file_id(&doc.stick, &doc.file), None)
            .delete_item(doc.id, None);
        // `false`: somebody else deleted it first, which is what was asked for.
        self.commit(batch).map(|_| ())
    }

    pub(super) fn x_replace_recording(
        &self,
        organization: &str,
        old_id: &str,
        new_id: &str,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let Some((old_doc, old_etag)) = self.read::<RecordingDoc>(organization, &doc_id(old_id))?
        else {
            return Ok(false);
        };
        let Some((mut new_doc, new_etag)) =
            self.read::<RecordingDoc>(organization, &doc_id(new_id))?
        else {
            return Ok(false);
        };
        // Guard: only an open staged row of the same stick under a distinct name may replace `old_id`,
        // otherwise we would delete the target file-name lock or overwrite another stick's recording.
        if old_doc.completed_us.is_none()
            || new_doc.completed_us.is_some()
            || new_doc.stick != old_doc.stick
            || new_doc.file == old_doc.file
        {
            return Ok(false);
        }
        let staging_lock = file_id(&new_doc.stick, &new_doc.file);
        new_doc.file = old_doc.file;
        new_doc.created_us = old_doc.created_us;
        new_doc.ord = ord(old_doc.created_us, new_id);
        new_doc.completed_us = Some(micros(now));
        new_doc.expires_us = Some(micros(expires_at));
        let old_match =
            BatchDeleteOptions::default().with_precondition(Precondition::if_match(old_etag));
        let new_match =
            BatchReplaceOptions::default().with_precondition(Precondition::if_match(new_etag));
        let batch = TransactionalBatch::new(organization.to_owned())
            .delete_item(old_doc.id, Some(old_match))
            .delete_item(staging_lock, None)
            .replace_item(new_doc.id.clone(), &new_doc, Some(new_match))
            .map_err(failed)?;
        self.commit(batch)
    }
}
