//! Silences of sticks inside their contest window (W1 1.6), in the partition of the stick's
//! organization. The open one of a stick has the id `offline:<stick>:open`, so a stick can have only
//! one; closing it moves it to `offline:<stick>:<from, microseconds>` in one batch. The stick is
//! kept as `stick`, so deleting the stick removes them with its other documents.

use azure_data_cosmos::TransactionalBatch;
use azure_data_cosmos::options::{BatchDeleteOptions, Precondition};
use ck_protocol::StickId;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{ATTEMPTS, CosmosStore, failed, from_micros, micros};
use crate::store::{OfflineSpan, StoreError};

#[derive(Serialize, Deserialize)]
struct OfflineDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    from_us: i64,
    to_us: Option<i64>,
    hub_outage: bool,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

fn open_id(stick: &StickId) -> String {
    format!("offline:{}:open", stick.as_str())
}

fn span(doc: &OfflineDoc) -> Result<OfflineSpan, StoreError> {
    Ok(OfflineSpan {
        stick_id: StickId::parse(&doc.stick).map_err(failed)?,
        from: from_micros(doc.from_us)?,
        to: doc.to_us.map(from_micros).transpose()?,
        hub_outage: doc.hub_outage,
    })
}

impl CosmosStore {
    pub(super) fn x_open_offline(
        &self,
        organization: &str,
        span: &OfflineSpan,
    ) -> Result<bool, StoreError> {
        let id = open_id(&span.stick_id);
        let doc = OfflineDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "offline".to_owned(),
            stick: span.stick_id.as_str().to_owned(),
            from_us: micros(span.from),
            to_us: None,
            hub_outage: span.hub_outage,
        };
        self.create_doc(organization, &id, &doc)
    }

    pub(super) fn x_close_offline(
        &self,
        organization: &str,
        stick: &StickId,
        to: OffsetDateTime,
        hub_outage: bool,
    ) -> Result<Option<OfflineSpan>, StoreError> {
        let id = open_id(stick);
        for _ in 0..ATTEMPTS {
            let Some((open, etag)) = self.read::<OfflineDoc>(organization, &id)? else {
                return Ok(None);
            };
            let closed = OfflineDoc {
                id: format!("offline:{}:{:020}", stick.as_str(), open.from_us),
                to_us: Some(micros(to)),
                hub_outage: open.hub_outage || hub_outage,
                ..open
            };
            // The open one goes only if nobody changed it, so two closers cannot both close it.
            let batch = TransactionalBatch::new(organization.to_owned())
                .delete_item(
                    id.clone(),
                    Some(
                        BatchDeleteOptions::default()
                            .with_precondition(Precondition::if_match(etag)),
                    ),
                )
                .create_item(&closed)
                .map_err(failed)?;
            if self.commit(batch)? {
                return span(&closed).map(Some);
            }
        }
        Err(failed(
            "the silence could not be closed: too many writers at once",
        ))
    }

    /// The spans a query of this organization answers with.
    fn spans_of(
        &self,
        organization: &str,
        condition: &str,
        extra: &[(&str, serde_json::Value)],
    ) -> Result<Vec<OfflineSpan>, StoreError> {
        let mut params = vec![("@pk", serde_json::Value::from(organization))];
        params.extend_from_slice(extra);
        self.query_docs::<OfflineDoc>(
            organization,
            &format!(
                "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'offline' AND {condition} ORDER BY c.from_us DESC"
            ),
            &params,
        )?
        .iter()
        .map(span)
        .collect()
    }

    pub(super) fn x_offline_spans(
        &self,
        organization: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<OfflineSpan>, StoreError> {
        self.spans_of(
            organization,
            "(c.to_us = null OR c.from_us >= @since)",
            &[("@since", micros(since).into())],
        )
    }

    pub(super) fn x_open_offline_spans(
        &self,
        organization: &str,
    ) -> Result<Vec<OfflineSpan>, StoreError> {
        self.spans_of(organization, "c.to_us = null", &[])
    }

    pub(super) fn x_delete_offline_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let old = self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'offline' AND c.to_us != null \
             AND c.from_us < @before",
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
