//! Reads of one kind for every stick of an organization at once, for the stick list: one query in
//! place of one per stick. The partition is the organization, so each is a single-partition query.

use std::collections::HashMap;

use ck_protocol::StickId;
use serde::Deserialize;
use time::OffsetDateTime;

use super::{BootDoc, CosmosStore, LatestDoc, failed, from_micros, micros, seen_heartbeat};
use crate::store::{BootSpan, EventCursor, SeenHeartbeat, StoreError};

#[derive(Deserialize)]
struct Count {
    stick: String,
    n: u64,
    ord: String,
}

#[derive(Deserialize)]
struct Last {
    stick: String,
    ord: String,
    boot: String,
    seq: u64,
    received_us: i64,
}

impl CosmosStore {
    pub(super) fn x_last_heartbeats(
        &self,
        organization: &str,
    ) -> Result<HashMap<StickId, SeenHeartbeat>, StoreError> {
        self.query_docs::<LatestDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND STARTSWITH(c.id, 'hb:')",
            &[("@pk", organization.into())],
        )?
        .into_iter()
        .map(|doc| {
            Ok((
                StickId::parse(&doc.stick).map_err(failed)?,
                seen_heartbeat(doc)?,
            ))
        })
        .collect()
    }

    pub(super) fn x_boot_spans_of_sticks(
        &self,
        organization: &str,
        heard_since: OffsetDateTime,
    ) -> Result<HashMap<StickId, Vec<BootSpan>>, StoreError> {
        let mut by_stick: HashMap<StickId, Vec<BootSpan>> = HashMap::new();
        for doc in self.query_docs::<BootDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND STARTSWITH(c.id, 'boot:') AND c.last_us >= @since",
            &[
                ("@pk", organization.into()),
                ("@since", micros(heard_since).into()),
            ],
        )? {
            by_stick
                .entry(StickId::parse(&doc.stick).map_err(failed)?)
                .or_default()
                .push(BootSpan {
                    boot_id: doc.boot,
                    first_seen: from_micros(doc.first_us)?,
                    last_seen: from_micros(doc.last_us)?,
                });
        }
        Ok(by_stick)
    }

    /// The count of events of every stick and its newest one, in two queries: the count and the
    /// highest `ord` of each stick, then those events.
    pub(super) fn x_event_cursors(
        &self,
        organization: &str,
    ) -> Result<HashMap<StickId, EventCursor>, StoreError> {
        let counts = self.query_docs::<Count>(
            organization,
            "SELECT c.stick, COUNT(1) AS n, MAX(c.ord) AS ord FROM c WHERE c.pk = @pk \
             AND STARTSWITH(c.id, 'ev:') GROUP BY c.stick",
            &[("@pk", organization.into())],
        )?;
        if counts.is_empty() {
            return Ok(HashMap::new());
        }
        let ords: Vec<&str> = counts.iter().map(|count| count.ord.as_str()).collect();
        let last: HashMap<(String, String), Last> = self
            .query_docs::<Last>(
                organization,
                "SELECT c.stick, c.ord, c.boot, c.seq, c.received_us FROM c WHERE c.pk = @pk \
                 AND STARTSWITH(c.id, 'ev:') AND ARRAY_CONTAINS(@ords, c.ord)",
                &[("@pk", organization.into()), ("@ords", ords.into())],
            )?
            .into_iter()
            .map(|doc| ((doc.stick.clone(), doc.ord.clone()), doc))
            .collect();
        counts
            .into_iter()
            .map(|count| {
                let last = last
                    .get(&(count.stick.clone(), count.ord))
                    .map(|doc| -> Result<_, StoreError> {
                        Ok((
                            doc.boot.clone(),
                            doc.seq,
                            from_micros(doc.received_us)?.unix_timestamp_nanos(),
                        ))
                    })
                    .transpose()?;
                Ok((
                    StickId::parse(&count.stick).map_err(failed)?,
                    EventCursor { len: count.n, last },
                ))
            })
            .collect()
    }
}
