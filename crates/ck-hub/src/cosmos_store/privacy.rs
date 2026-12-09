//! The privacy notice of an organization (W7 7.4). Id `privacy` in the organization partition.

use serde::{Deserialize, Serialize};

use super::{CosmosStore, StoreError};

#[derive(Serialize, Deserialize)]
struct NoticeDoc {
    id: String,
    pk: String,
    kind: String,
    text: String,
}

impl CosmosStore {
    pub(super) fn x_privacy_notice(
        &self,
        organization: &str,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .read::<NoticeDoc>(organization, "privacy")?
            .map(|(doc, _)| doc.text))
    }

    pub(super) fn x_put_privacy_notice(
        &self,
        organization: &str,
        text: Option<&str>,
    ) -> Result<(), StoreError> {
        let Some(text) = text else {
            return self.delete_doc(organization, "privacy").map(|_| ());
        };
        let doc = NoticeDoc {
            id: "privacy".to_owned(),
            pk: organization.to_owned(),
            kind: "privacy".to_owned(),
            text: text.to_owned(),
        };
        self.upsert_doc(organization, "privacy", &doc)
    }
}
