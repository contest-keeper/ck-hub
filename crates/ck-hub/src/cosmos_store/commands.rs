//! Commands, in the partition of their organization. Id `cmd:<command id>`. Every document has
//! the `stick` field, so deleting a stick can remove them with one query.

use ck_protocol::{CommandAck, Refusal, StickId};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{CosmosStore, failed, from_micros, micros};
use crate::commands::{CommandState, StoredCommand, action_type, settled};
use crate::store::StoreError;

#[derive(Serialize, Deserialize)]
struct CommandDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    action: String,
    signed: serde_json::Value,
    sent_by_user_id: String,
    sent_by_email: String,
    state: String,
    refusal: Option<Refusal>,
    created_us: i64,
    delivered_us: Option<i64>,
    finished_us: Option<i64>,
    expires_us: i64,
    /// Commands kept before batches have neither.
    #[serde(default)]
    batch: Option<String>,
    #[serde(default)]
    batch_size: u32,
    /// Sorts the way the other stores do: by creation, then by id.
    ord: String,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

fn doc_id(id: &str) -> String {
    super::hashed_id("cmd", id, "")
}

/// Sortable text of a time and an id. Times before 1970 still sort, because of the offset.
pub(super) fn ord(created_us: i64, id: &str) -> String {
    format!("{:020}:{id}", i128::from(created_us) + (1_i128 << 63))
}

fn from_doc(doc: CommandDoc) -> Result<StoredCommand, StoreError> {
    Ok(StoredCommand {
        signed: serde_json::from_value(doc.signed).map_err(failed)?,
        sent_by_user_id: doc.sent_by_user_id,
        sent_by_email: doc.sent_by_email,
        state: CommandState::parse(&doc.state)
            .ok_or_else(|| failed(format!("unknown command state {}", doc.state)))?,
        refusal: doc.refusal,
        created_at: from_micros(doc.created_us)?,
        delivered_at: doc.delivered_us.map(from_micros).transpose()?,
        finished_at: doc.finished_us.map(from_micros).transpose()?,
        batch: doc.batch,
        batch_size: doc.batch_size,
    })
}

impl CosmosStore {
    /// The order key of a command: its time, then a number from this store. Commands queued at
    /// the same instant (a batch) so keep the order they were queued in, instead of the order of
    /// their ids; any other order is the time, as in the memory store. Two Hub replicas queueing in
    /// the same microsecond still tie on the number, and either order is fine then.
    fn command_order(&self, created_us: i64, id: &str) -> String {
        let seq = self
            .command_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!(
            "{:020}:{seq:020}:{id}",
            i128::from(created_us) + (1_i128 << 63)
        )
    }

    // Cosmos has no row-level security: every call below uses `organization` as the partition.
    pub(super) fn x_queue_command(
        &self,
        organization: &str,
        command: StoredCommand,
    ) -> Result<(), StoreError> {
        let id = command.id().to_owned();
        let created_us = micros(command.created_at);
        let doc = CommandDoc {
            id: doc_id(&id),
            pk: organization.to_owned(),
            kind: "command".to_owned(),
            stick: command.signed.command.stick_id.as_str().to_owned(),
            action: action_type(&command.signed.command.action).to_owned(),
            signed: serde_json::to_value(&command.signed).map_err(failed)?,
            sent_by_user_id: command.sent_by_user_id,
            sent_by_email: command.sent_by_email,
            state: command.state.as_str().to_owned(),
            refusal: command.refusal,
            created_us,
            delivered_us: command.delivered_at.map(micros),
            finished_us: command.finished_at.map(micros),
            expires_us: micros(command.signed.command.expires_at.as_offset_date_time()),
            batch: command.batch,
            batch_size: command.batch_size,
            ord: self.command_order(created_us, &id),
        };
        if self.create_doc(organization, &doc.id, &doc)? {
            Ok(())
        } else {
            Err(failed("a command with this id exists"))
        }
    }

    pub(super) fn x_pending_commands(
        &self,
        organization: &str,
        stick: &StickId,
        now: OffsetDateTime,
    ) -> Result<Vec<StoredCommand>, StoreError> {
        self.query_docs::<CommandDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'command' AND c.stick = @stick \
             AND c.state IN ('queued', 'delivered') AND c.expires_us > @now ORDER BY c.ord ASC",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
                ("@now", micros(now).into()),
            ],
        )?
        .into_iter()
        .map(from_doc)
        .collect()
    }

    pub(super) fn x_mark_commands_delivered(
        &self,
        organization: &str,
        ids: &[String],
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        for id in ids {
            self.update_doc::<CommandDoc, _>(organization, &doc_id(id), |doc| {
                if doc.state == CommandState::Queued.as_str() {
                    CommandState::Delivered.as_str().clone_into(&mut doc.state);
                    doc.delivered_us = Some(micros(now));
                }
            })?;
        }
        Ok(())
    }

    pub(super) fn x_record_command_ack(
        &self,
        organization: &str,
        stick: &StickId,
        ack: &CommandAck,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let (state, refusal) = settled(ack);
        let changed =
            self.update_doc::<CommandDoc, _>(organization, &doc_id(&ack.command_id), |doc| {
                let open = CommandState::parse(&doc.state).is_some_and(CommandState::is_open);
                if !open || doc.stick != stick.as_str() {
                    return false;
                }
                state.as_str().clone_into(&mut doc.state);
                doc.refusal = refusal;
                doc.finished_us = Some(micros(now));
                true
            })?;
        Ok(changed == Some(true))
    }

    pub(super) fn x_commands_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
        also: &'static str,
    ) -> Result<Vec<StoredCommand>, StoreError> {
        self.query_docs::<CommandDoc>(
            organization,
            &format!(
                "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'command' \
                 AND c.stick = @stick {also} ORDER BY c.ord DESC"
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

    pub(super) fn x_command(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<StoredCommand>, StoreError> {
        self.read::<CommandDoc>(organization, &doc_id(id))?
            .map(|(doc, _)| from_doc(doc))
            .transpose()
    }

    pub(super) fn x_delete_commands_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let old = self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'command' AND c.created_us < @before",
            &[
                ("@pk", organization.into()),
                ("@before", micros(before).into()),
            ],
        )?;
        for doc in old {
            self.delete_doc(organization, &doc.id)?;
        }
        Ok(())
    }
}
