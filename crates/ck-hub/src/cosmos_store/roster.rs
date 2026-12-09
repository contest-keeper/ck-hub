use ck_protocol::StickId;
use serde::{Deserialize, Serialize};

use super::{CosmosStore, micros};
use crate::store::{BoundHandle, Round, StoreError};

#[derive(Serialize, Deserialize)]
struct BindingDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    seen_us: i64,
    binding: BoundHandle,
}

impl CosmosStore {
    pub(super) fn x_bound_handle(
        &self,
        organization: &str,
        stick: &StickId,
        contest: &str,
        round: Round,
        first: Option<&BoundHandle>,
    ) -> Result<Option<BoundHandle>, StoreError> {
        let contest = ck_crypto::sha256_hex(contest.as_bytes());
        let id = format!(
            "roster:{stick}:{contest}:{}:{}",
            round.judge.key(),
            round.round_id
        );
        let read = || {
            Ok(self
                .read::<BindingDoc>(organization, &id)?
                .map(|(doc, _)| doc.binding))
        };
        let existing = read()?;
        let Some(binding) = first.filter(|_| existing.is_none()) else {
            return Ok(existing);
        };
        let doc = BindingDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "roster_binding".to_owned(),
            stick: stick.to_string(),
            seen_us: micros(binding.at),
            binding: binding.clone(),
        };
        // Creation is conditional so a later sighting or a competing replica cannot replace it.
        if self.create_doc(organization, &id, &doc)? {
            Ok(Some(doc.binding))
        } else {
            read()
        }
    }
}
