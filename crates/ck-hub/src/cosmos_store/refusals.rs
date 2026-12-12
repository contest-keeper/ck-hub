//! The bodies refused per stick and hour, in the partition of the stick's organization. Id
//! `refused:<stick>:<hour start, unix seconds>`. The stick is kept as `stick`, so deleting the
//! stick removes them with its other documents.

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{ATTEMPTS, CosmosStore, failed, from_micros, micros};
use crate::store::{RefusalCounts, RefusalHour, StoreError};

#[derive(Serialize, Deserialize)]
struct RefusalDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    hour_us: i64,
    counts: RefusalCounts,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

impl CosmosStore {
    pub(super) fn x_add_refusals(
        &self,
        organization: &str,
        stick: &StickId,
        hour: OffsetDateTime,
        counts: RefusalCounts,
    ) -> Result<(), StoreError> {
        let id = format!("refused:{}:{}", stick.as_str(), hour.unix_timestamp());
        for _ in 0..ATTEMPTS {
            let written = match self.read::<RefusalDoc>(organization, &id)? {
                Some((mut doc, etag)) => {
                    doc.counts.merge(&counts);
                    self.replace_doc(organization, &id, &doc, etag)?
                }
                None => self.create_doc(
                    organization,
                    &id,
                    &RefusalDoc {
                        id: id.clone(),
                        pk: organization.to_owned(),
                        kind: "refusals".to_owned(),
                        stick: stick.as_str().to_owned(),
                        hour_us: micros(hour),
                        counts,
                    },
                )?,
            };
            if written {
                return Ok(());
            }
        }
        Err(failed(
            "the refusals could not be counted: too many writers at once",
        ))
    }

    pub(super) fn x_refusals(
        &self,
        organization: &str,
        stick: &StickId,
        since: OffsetDateTime,
    ) -> Result<Vec<RefusalHour>, StoreError> {
        self.query_docs::<RefusalDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'refusals' AND c.stick = @stick \
             AND c.hour_us >= @since ORDER BY c.hour_us ASC",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
                ("@since", micros(since).into()),
            ],
        )?
        .into_iter()
        .map(|doc| {
            Ok(RefusalHour {
                hour: from_micros(doc.hour_us)?,
                counts: doc.counts,
            })
        })
        .collect()
    }

    pub(super) fn x_delete_refusals_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let old = self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'refusals' AND c.hour_us < @before",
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
