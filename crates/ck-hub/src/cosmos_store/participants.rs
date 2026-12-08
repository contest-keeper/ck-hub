//! The last participants read of each contest, in the partition of its organization. Id
//! `participants:<judge>:<contest id>`, so a new read replaces the one before it.

use serde::{Deserialize, Serialize};

use super::CosmosStore;
use crate::judge::JudgeKind;
use crate::store::{ParticipantsRead, StoreError};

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
        let doc = ParticipantsDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "participants".to_owned(),
            read: read.clone(),
        };
        self.upsert_doc(organization, &id, &doc)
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
