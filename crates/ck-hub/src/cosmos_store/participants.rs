//! The last participants read of each contest, in the partition of its organization. Id
//! `participants:<judge>:<contest id>`, so a new read replaces the one before it.

use serde::{Deserialize, Serialize};

use super::{ATTEMPTS, CosmosStore, failed};
use crate::judge::JudgeKind;
use crate::store::{ParticipantsOutcome, ParticipantsRead, StoreError};

#[derive(Serialize, Deserialize)]
struct ParticipantsDoc {
    id: String,
    pk: String,
    kind: String,
    read: ParticipantsRead,
}

fn doc_id(judge: JudgeKind, contest_id: u64) -> String {
    format!("participants:{}:{contest_id}", judge.key())
}

impl CosmosStore {
    pub(super) fn x_put_participants_read(
        &self,
        organization: &str,
        read: &ParticipantsRead,
    ) -> Result<(), StoreError> {
        let id = doc_id(read.judge, read.contest_id);
        let read = read.safe();
        for _ in 0..ATTEMPTS {
            let wrote =
                if let Some((mut doc, etag)) = self.read::<ParticipantsDoc>(organization, &id)? {
                    let last_success = doc.read.last_success().max(read.last_success());
                    if read.read_at >= doc.read.read_at {
                        doc.read = read.clone();
                    }
                    // A failed read must keep the last successful read, even when two polls complete out of order.
                    if matches!(doc.read.outcome, ParticipantsOutcome::Refused { .. }) {
                        doc.read.last_success_at = last_success;
                    }
                    self.replace_doc(organization, &id, &doc, etag)?
                } else {
                    let doc = ParticipantsDoc {
                        id: id.clone(),
                        pk: organization.to_owned(),
                        kind: "participants".to_owned(),
                        read: read.clone(),
                    };
                    self.create_doc(organization, &id, &doc)?
                };
            if wrote {
                return Ok(());
            }
        }
        Err(failed(
            "the judge read could not be kept: too many writers at once",
        ))
    }

    pub(super) fn x_participants_read(
        &self,
        organization: &str,
        judge: JudgeKind,
        contest_id: u64,
    ) -> Result<Option<ParticipantsRead>, StoreError> {
        Ok(self
            .read::<ParticipantsDoc>(organization, &doc_id(judge, contest_id))?
            .map(|(doc, _)| doc.read))
    }
}
