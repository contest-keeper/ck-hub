//! Reads of one kind for every stick of an organization at once, for the stick list: one query in
//! place of one per stick. The partition is the organization, so each is a single-partition query.

use std::collections::HashMap;

use ck_protocol::StickId;
use serde::Deserialize;
use time::OffsetDateTime;

use super::{BootDoc, CosmosStore, LatestDoc, failed, from_micros, micros, seen_heartbeat};
use crate::store::{BootSpan, NewEvents, SeenHeartbeat, StoreError};

#[derive(Deserialize)]
struct WindowRow {
    stick: String,
    newest: i64,
    n: u64,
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

    /// The sticks that stored an event after `stored_after`, with how many and the latest time: one
    /// query over the new events only (it needs `/stored_us/?` and `/stick/?` in the index).
    pub(super) fn x_sticks_with_events_since(
        &self,
        organization: &str,
        stored_after: i64,
    ) -> Result<HashMap<StickId, NewEvents>, StoreError> {
        self.query_docs::<WindowRow>(
            organization,
            "SELECT c.stick, MAX(c.stored_us) AS newest, COUNT(1) AS n FROM c WHERE c.pk = @pk \
             AND STARTSWITH(c.id, 'ev:') AND c.stored_us > @after GROUP BY c.stick",
            &[
                ("@pk", organization.into()),
                ("@after", stored_after.into()),
            ],
        )?
        .into_iter()
        .map(|doc| {
            Ok((
                StickId::parse(&doc.stick).map_err(failed)?,
                NewEvents {
                    newest: doc.newest,
                    count: doc.n,
                },
            ))
        })
        .collect()
    }
}
