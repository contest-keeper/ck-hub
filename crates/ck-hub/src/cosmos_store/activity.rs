//! The activity log, in the partition of its organization. Id `act:<entry id>`. The stick is kept
//! as `stick_id`, not `stick`, so deleting a stick does not remove what was said about it.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::commands::ord;
use super::{CosmosStore, failed, micros};
use crate::activity::Activity;
use crate::store::StoreError;

#[derive(Serialize, Deserialize)]
struct ActivityDoc {
    id: String,
    pk: String,
    kind: String,
    created_us: i64,
    ord: String,
    entry: Activity,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

impl CosmosStore {
    pub(super) fn x_add_activity(
        &self,
        organization: &str,
        entry: Activity,
    ) -> Result<(), StoreError> {
        let created_us = micros(entry.at);
        let doc = ActivityDoc {
            id: format!("act:{}", entry.id),
            pk: organization.to_owned(),
            kind: "activity".to_owned(),
            created_us,
            ord: ord(created_us, &entry.id),
            entry,
        };
        if self.create_doc(organization, &doc.id, &doc)? {
            Ok(())
        } else {
            Err(failed("an activity entry with this id exists"))
        }
    }

    pub(super) fn x_activity_of(
        &self,
        organization: &str,
        limit: u32,
    ) -> Result<Vec<Activity>, StoreError> {
        Ok(self
            .query_docs::<ActivityDoc>(
                organization,
                &format!(
                    "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'activity' \
                     ORDER BY c.ord DESC"
                ),
                &[("@pk", organization.into())],
            )?
            .into_iter()
            .map(|doc| doc.entry)
            .collect())
    }

    pub(super) fn x_delete_activity_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let old = self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'activity' AND c.created_us < @before",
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
