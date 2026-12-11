//! Retention (W7 7.2): the setting of an organization and the deletion of what is past it. Id
//! `retention` for the setting and `delrec:<microseconds>` for a deletion record, both in the
//! organization partition. A record has no `stick` field, so deleting a stick never sweeps it away.

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{CosmosStore, from_micros, micros};
use crate::judge::JudgeKind;
use crate::lock::Locked;
use crate::retention::{Counts, DeletionRecord, RetentionSettings};
use crate::store::{ScopedDoc, StoreError};

#[derive(Serialize, Deserialize)]
struct SettingsDoc {
    id: String,
    pk: String,
    kind: String,
    days: u16,
    holds: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct RecordDoc {
    id: String,
    pk: String,
    kind: String,
    at_us: i64,
    days: u16,
    counts: Counts,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

/// What a stick keeps that has a time of its own, as the name the deletion record counts it under
/// and the test that finds it before `@before`. The expected config (`cfg`) is here;
/// the disk record (`hw`) has no `stick` field and is deleted by its own query below. Both go with the
/// stick's other old data, because the records of processing list them.
const STICK_KINDS: [(&str, &str); 11] = [
    (
        "events",
        "STARTSWITH(c.id, 'ev:') AND c.received_us < @before",
    ),
    ("boots", "STARTSWITH(c.id, 'boot:') AND c.last_us < @before"),
    (
        "heartbeats",
        "STARTSWITH(c.id, 'hb:') AND c.received_us < @before",
    ),
    (
        "heartbeat_networks",
        "STARTSWITH(c.id, 'hb-net:') AND c.received_us < @before",
    ),
    ("holes", "c.kind = 'hole' AND c.last_asked_us < @before"),
    ("offline", "c.kind = 'offline' AND c.to_us < @before"),
    ("pauses", "c.kind = 'pause' AND c.until_us < @before"),
    ("refusals", "c.kind = 'refusals' AND c.hour_us < @before"),
    ("commands", "c.kind = 'command' AND c.created_us < @before"),
    (
        "roster_bindings",
        "c.kind = 'roster_binding' AND c.seen_us < @before",
    ),
    (
        "device_config",
        "STARTSWITH(c.id, 'cfg:') AND c.recorded_us < @before",
    ),
];

impl CosmosStore {
    pub(super) fn x_retention(&self, organization: &str) -> Result<RetentionSettings, StoreError> {
        Ok(self
            .read::<SettingsDoc>(organization, "retention")?
            .map_or_else(RetentionSettings::default, |(doc, _)| RetentionSettings {
                days: doc.days,
                holds: doc.holds,
            }))
    }

    pub(super) fn x_put_retention(
        &self,
        organization: &str,
        settings: &RetentionSettings,
    ) -> Result<(), StoreError> {
        let doc = SettingsDoc {
            id: "retention".to_owned(),
            pk: organization.to_owned(),
            kind: "retention".to_owned(),
            days: settings.days,
            holds: settings.holds.clone(),
        };
        self.upsert_doc(organization, "retention", &doc)
    }

    /// Deletes up to `limit` documents of one kind, found by `test`. Returns how many went.
    fn delete_found(
        &self,
        organization: &str,
        test: &str,
        extra: &[(&str, serde_json::Value)],
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<u64, StoreError> {
        let mut params = vec![
            ("@pk", serde_json::Value::from(organization)),
            ("@before", micros(before).into()),
        ];
        params.extend(extra.iter().cloned());
        // Oldest first, so a capped run leaves the newest and no gap in the middle. `test` ends in
        // `c.<time field> < @before`.
        let time_field = test
            .strip_suffix(" < @before")
            .and_then(|t| t.rsplit("c.").next())
            .ok_or_else(|| StoreError("a retention test names its time field".to_owned()))?;
        let found = self.query_docs::<IdOnly>(
            organization,
            &format!(
                "SELECT TOP {limit} c.id FROM c WHERE c.pk = @pk AND {test} \
                 ORDER BY c.{time_field}"
            ),
            &params,
        )?;
        let mut deleted = 0;
        for doc in found {
            deleted += u64::from(self.delete_doc(organization, &doc.id)?);
        }
        Ok(deleted)
    }

    /// The documents of one contestant: the one scope both the preview counts and the deletion
    /// removes, so the two can never differ. `kind` is the name the preview counts it under.
    #[allow(clippy::too_many_lines)] // One query per kind of record, kept together on purpose.
    pub(super) fn x_contestant_docs(
        &self,
        organization: &str,
        stick: &StickId,
        window: crate::judge::RoundWindow,
        who: &crate::store::ContestantKey<'_>,
    ) -> Result<Vec<ScopedDoc>, StoreError> {
        use crate::submissions::MAX_LATE;
        use ck_protocol::{EventKind, Timestamp};

        #[derive(Deserialize)]
        struct EventTime {
            id: String,
            received_us: i64,
            sent_at: Timestamp,
            event_kind: EventKind,
        }

        let begin = micros(window.start);
        let end = micros(window.end);
        let scope = [
            ("@pk", organization.into()),
            ("@stick", stick.as_str().into()),
        ];
        let mut docs = Vec::new();
        // Late reports are attributed by their timestamp. A report that could only fit by clamping
        // its time does not give enough evidence to attribute it to this contestant.
        let receipt_end = window.end.checked_add(MAX_LATE).unwrap_or(window.end);
        for row in self.query_docs::<EventTime>(
            organization,
            "SELECT c.id, c.received_us, c.event.sent_at, c.event.kind AS event_kind FROM c \
             WHERE c.pk = @pk AND c.stick = @stick AND STARTSWITH(c.id, 'ev:') \
             AND c.received_us >= @begin AND c.received_us < @receipt_end",
            &[
                scope[0].clone(),
                scope[1].clone(),
                ("@begin", begin.into()),
                ("@receipt_end", micros(receipt_end).into()),
            ],
        )? {
            let at = row.sent_at.as_offset_date_time();
            let received = from_micros(row.received_us)?;
            if !crate::contestant_preview::event_in_scope(window, at, received) {
                continue;
            }
            let kind = match row.event_kind {
                EventKind::Evidence => "evidence_refs",
                EventKind::SelfTest => "self_test_results",
                _ => "events",
            };
            docs.push(ScopedDoc { kind, id: row.id });
        }

        // Media needs a capture time, and video needs a known end, to attribute it to a contest.
        let mut find = |kind: &'static str,
                        test: &str,
                        times: [(&str, serde_json::Value); 2]|
         -> Result<(), StoreError> {
            let found = self.query_docs::<IdOnly>(
                organization,
                &format!("SELECT c.id FROM c WHERE c.pk = @pk AND c.stick = @stick AND {test}"),
                &[
                    scope[0].clone(),
                    scope[1].clone(),
                    times[0].clone(),
                    times[1].clone(),
                ],
            )?;
            docs.extend(found.into_iter().map(|doc| ScopedDoc { kind, id: doc.id }));
            Ok(())
        };
        let capture_window = [("@begin", begin.into()), ("@end", end.into())];
        find(
            "recording_uploads",
            "c.kind = 'recording' AND c.media = 'video' AND IS_NUMBER(c.started_us) \
             AND c.started_us >= @begin AND c.started_us < @end \
             AND IS_NUMBER(c.duration_s) AND c.duration_s >= 0 \
             AND c.started_us + c.duration_s * 1000000 <= @end",
            capture_window.clone(),
        )?;
        find(
            "screenshot_uploads",
            "c.kind = 'recording' AND c.media = 'snapshot' AND IS_NUMBER(c.started_us) \
             AND c.started_us >= @begin AND c.started_us < @end",
            capture_window,
        )?;
        find(
            "organizer_notes",
            "c.kind = 'organizer_note' AND c.ord >= @note_begin AND c.ord < @note_end",
            [
                ("@note_begin", super::commands::ord(begin, "").into()),
                ("@note_end", super::commands::ord(end, "").into()),
            ],
        )?;
        // The organiser's reason is free text and can name the contestant.
        find(
            "pauses",
            "c.kind = 'pause' AND c.from_us >= @begin AND c.from_us < @end",
            [("@begin", begin.into()), ("@end", end.into())],
        )?;
        // What the stick kept about itself while this contestant used it: boots, the last heartbeat
        // and its masked address, and the silences that overlap the window.
        let timed: [(&str, serde_json::Value); 3] = [
            ("@begin", begin.into()),
            ("@end", end.into()),
            ("@receipt_end", micros(receipt_end).into()),
        ];
        let mut stick_docs = |kind: &'static str, test: &str| -> Result<(), StoreError> {
            let mut params = vec![scope[0].clone(), scope[1].clone()];
            params.extend(timed.iter().cloned());
            let found = self.query_docs::<IdOnly>(
                organization,
                &format!("SELECT c.id FROM c WHERE c.pk = @pk AND c.stick = @stick AND {test}"),
                &params,
            )?;
            docs.extend(found.into_iter().map(|doc| ScopedDoc { kind, id: doc.id }));
            Ok(())
        };
        stick_docs(
            "boots",
            "STARTSWITH(c.id, 'boot:') AND c.last_us >= @begin AND c.first_us < @end",
        )?;
        stick_docs(
            "heartbeats",
            "STARTSWITH(c.id, 'hb:') AND c.received_us >= @begin AND c.received_us < @receipt_end",
        )?;
        stick_docs(
            "heartbeats",
            "STARTSWITH(c.id, 'hb-net:') AND c.received_us >= @begin \
             AND c.received_us < @receipt_end",
        )?;
        stick_docs(
            "offline_spans",
            "c.kind = 'offline' AND c.from_us < @end \
             AND (NOT IS_NUMBER(c.to_us) OR c.to_us > @begin)",
        )?;
        // Kept by contest and handle: the organiser's name list and the judge's submissions.
        if let Some(handle) = who.handle {
            if self
                .x_contest_names(organization, who.contest)?
                .iter()
                .any(|name| name.handle.eq_ignore_ascii_case(handle))
            {
                docs.push(ScopedDoc {
                    kind: "contest_names",
                    id: format!("{}\u{1f}{handle}", who.contest),
                });
            }
            if let Some(round) = who.round {
                let found = self.query_docs::<IdOnly>(
                    organization,
                    "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'judge_submission' \
                     AND c.judge = @judge AND c.contest_id = @contest AND ARRAY_LENGTH(c.handles) = 1 \
                     AND EXISTS(SELECT VALUE h FROM h IN c.handles WHERE LOWER(h) = @handle)",
                    &[
                        scope[0].clone(),
                        ("@judge", round.judge.key().into()),
                        ("@contest", round.round_id.into()),
                        ("@handle", handle.to_lowercase().into()),
                    ],
                )?;
                docs.extend(found.into_iter().map(|doc| ScopedDoc {
                    kind: "judge_submissions",
                    id: doc.id,
                }));
            }
        }
        // Export ZIPs already made for this contestant (see `dispute_export`): decrypted media.
        let exports = self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'recording' \
             AND c.stick = @marker AND STARTSWITH(c.file, @prefix)",
            &[
                scope[0].clone(),
                ("@marker", crate::dispute_export::MARKER_STICK.into()),
                (
                    "@prefix",
                    format!("{}:{}:", stick.as_str(), window.start.unix_timestamp()).into(),
                ),
            ],
        )?;
        docs.extend(exports.into_iter().map(|doc| ScopedDoc {
            kind: "dispute_exports",
            id: doc.id,
        }));
        Ok(docs)
    }

    /// Removes one document found by [`Self::x_contestant_docs`]. A recording goes with its file
    /// name lock, so the name is free again. `false` when it was already gone.
    pub(super) fn x_delete_contestant_doc(
        &self,
        organization: &str,
        doc: &ScopedDoc,
    ) -> Result<bool, StoreError> {
        match doc.kind {
            "recording_uploads" | "screenshot_uploads" | "evidence_logs" | "dispute_exports" => {
                let id = doc.id.strip_prefix("rec:").unwrap_or(&doc.id);
                let was_there = self.x_recording(organization, id)?.is_some();
                self.x_delete_recording(organization, id)?;
                Ok(was_there)
            }
            "contest_names" => {
                // The entry is a line in the contest's name list, not a document of its own.
                let (contest, handle) = doc.id.split_once('\u{1f}').unwrap_or_default();
                self.x_remove_contest_name(organization, contest, handle)
            }
            "judge_submissions" => {
                // A cached judge summary may have counted this row.
                let gone = self.delete_doc(organization, &doc.id)?;
                if gone {
                    *self
                        .judge_revisions
                        .locked()
                        .entry(organization.to_owned())
                        .or_insert(0) += 1;
                }
                Ok(gone)
            }
            _ => self.delete_doc(organization, &doc.id),
        }
    }

    pub(super) fn x_delete_stick_data_before(
        &self,
        organization: &str,
        stick: &StickId,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<Counts, StoreError> {
        let mut counts = Counts::new();
        let mut left = limit;
        for (name, test) in STICK_KINDS {
            if left == 0 {
                break;
            }
            let test = format!("c.stick = @stick AND {test}");
            let deleted = self.delete_found(
                organization,
                &test,
                &[("@stick", stick.as_str().into())],
                before,
                left,
            )?;
            if deleted > 0 {
                counts.insert(name.to_owned(), deleted);
                left = left.saturating_sub(usize::try_from(deleted).unwrap_or(usize::MAX));
            }
        }
        if left > 0 {
            // Notes sort by `ord` text, not by a number, so they cannot go through `delete_found`.
            let old = self.query_docs::<IdOnly>(
                organization,
                &format!(
                    "SELECT TOP {left} c.id FROM c WHERE c.pk = @pk AND c.kind = 'organizer_note' \
                     AND c.stick = @stick AND c.ord < @ord ORDER BY c.ord"
                ),
                &[
                    ("@pk", organization.into()),
                    ("@stick", stick.as_str().into()),
                    ("@ord", super::commands::ord(micros(before), "").into()),
                ],
            )?;
            let mut deleted = 0_u64;
            for doc in old {
                deleted += u64::from(self.delete_doc(organization, &doc.id)?);
            }
            if deleted > 0 {
                counts.insert("organizer_notes".to_owned(), deleted);
                left = left.saturating_sub(usize::try_from(deleted).unwrap_or(usize::MAX));
            }
        }
        // The disk record has no `stick` field: it names the stick it was last written for.
        if left > 0 {
            let disks = self.delete_found(
                organization,
                "c.kind = 'hw' AND c.current = @stick AND c.last_us < @before",
                &[("@stick", stick.as_str().into())],
                before,
                left,
            )?;
            if disks > 0 {
                counts.insert("device_hardware".to_owned(), disks);
                left = left.saturating_sub(usize::try_from(disks).unwrap_or(usize::MAX));
            }
        }
        let secrets = self.x_prune_stick_sessions(organization, stick, before, left)?;
        if secrets > 0 {
            counts.insert(
                "stick_secrets".to_owned(),
                u64::try_from(secrets).unwrap_or(u64::MAX),
            );
        }
        Ok(counts)
    }

    pub(super) fn x_judge_rounds(
        &self,
        organization: &str,
    ) -> Result<Vec<(JudgeKind, u64)>, StoreError> {
        #[derive(Deserialize)]
        struct Round {
            judge: String,
            contest_id: u64,
        }
        let mut rounds: Vec<(JudgeKind, u64)> = self
            .query_docs::<Round>(
                organization,
                "SELECT DISTINCT c.judge, c.contest_id FROM c \
                 WHERE c.pk = @pk AND c.kind = 'judge_submission'",
                &[("@pk", organization.into())],
            )?
            .into_iter()
            .filter_map(|r| Some((JudgeKind::from_key(&r.judge)?, r.contest_id)))
            .collect();
        for doc in self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'participants'",
            &[("@pk", organization.into())],
        )? {
            // `participants:<judge>:<contest id>`
            let mut parts = doc.id.splitn(3, ':').skip(1);
            if let (Some(judge), Some(id)) = (parts.next(), parts.next())
                && let (Some(judge), Ok(id)) = (JudgeKind::from_key(judge), id.parse::<u64>())
                && !rounds.contains(&(judge, id))
            {
                rounds.push((judge, id));
            }
        }
        Ok(rounds)
    }

    pub(super) fn x_delete_judge_data_before(
        &self,
        organization: &str,
        judge: JudgeKind,
        contest_id: u64,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<Counts, StoreError> {
        let mut counts = Counts::new();
        let deleted = self.delete_found(
            organization,
            "c.kind = 'judge_submission' AND c.judge = @judge AND c.contest_id = @id \
             AND c.received_us < @before",
            &[("@judge", judge.key().into()), ("@id", contest_id.into())],
            before,
            limit,
        )?;
        if deleted > 0 {
            counts.insert("judge_submissions".to_owned(), deleted);
        }
        // The stick summaries are cached by this number: rows gone means they are stale.
        let revised = deleted > 0;
        // The read keeps its time inside the document, so it is compared here.
        if limit > usize::try_from(deleted).unwrap_or(usize::MAX)
            && let Some(read) = self.x_participants_read(organization, judge, contest_id)?
            && read.read_at < before
            && self.delete_doc(
                organization,
                &format!("participants:{}:{contest_id}", judge.key()),
            )?
        {
            counts.insert("participants".to_owned(), 1);
        }
        if revised {
            *self
                .judge_revisions
                .locked()
                .entry(organization.to_owned())
                .or_insert(0) += 1;
        }
        Ok(counts)
    }

    pub(super) fn x_add_deletion_record(
        &self,
        organization: &str,
        record: &DeletionRecord,
    ) -> Result<(), StoreError> {
        let at_us = micros(record.at);
        let id = format!("delrec:{at_us}");
        let doc = RecordDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "delrec".to_owned(),
            at_us,
            days: record.days,
            counts: record.counts.clone(),
        };
        self.upsert_doc(organization, &id, &doc)
    }

    pub(super) fn x_deletion_records(
        &self,
        organization: &str,
        limit: u32,
    ) -> Result<Vec<DeletionRecord>, StoreError> {
        self.query_docs::<RecordDoc>(
            organization,
            &format!(
                "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'delrec' \
                 ORDER BY c.at_us DESC"
            ),
            &[("@pk", organization.into())],
        )?
        .into_iter()
        .map(|doc| {
            Ok(DeletionRecord {
                at: from_micros(doc.at_us)?,
                days: doc.days,
                counts: doc.counts,
            })
        })
        .collect()
    }
}
