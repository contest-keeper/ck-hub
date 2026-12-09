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
use crate::store::StoreError;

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
/// and the test that finds it before `@before`. Device configuration (`hw`, `cfg`) is not here: it
/// says what a stick should look like, is compared with later, and holds nothing about a person.
const STICK_KINDS: [(&str, &str); 9] = [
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
    ("refusals", "c.kind = 'refusals' AND c.hour_us < @before"),
    ("commands", "c.kind = 'command' AND c.created_us < @before"),
    (
        "roster_bindings",
        "c.kind = 'roster_binding' AND c.seen_us < @before",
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
