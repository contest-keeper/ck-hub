//! Approved pauses of sticks (W5c), in the partition of the stick's organization. The id is
//! `pause:<stick>:<from, microseconds>`; the stick is kept as `stick`, so deleting the stick removes
//! them with its other documents.

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{CosmosStore, failed, from_micros, micros};
use crate::store::{ApprovedPause, StoreError};

#[derive(Serialize, Deserialize)]
struct PauseDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    from_us: i64,
    until_us: i64,
    ended_us: Option<i64>,
    reason: Option<String>,
    by_email: String,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

fn pause_id(stick: &StickId, from_us: i64) -> String {
    format!("pause:{}:{from_us:020}", stick.as_str())
}

fn pause(doc: &PauseDoc) -> Result<ApprovedPause, StoreError> {
    Ok(ApprovedPause {
        stick_id: StickId::parse(&doc.stick).map_err(failed)?,
        from: from_micros(doc.from_us)?,
        until: from_micros(doc.until_us)?,
        ended_at: doc.ended_us.map(from_micros).transpose()?,
        reason: doc.reason.clone(),
        by_email: doc.by_email.clone(),
    })
}

impl CosmosStore {
    pub(super) fn x_add_pause(
        &self,
        organization: &str,
        pause: &ApprovedPause,
    ) -> Result<bool, StoreError> {
        let from_us = micros(pause.from);
        let id = pause_id(&pause.stick_id, from_us);
        let doc = PauseDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "pause".to_owned(),
            stick: pause.stick_id.as_str().to_owned(),
            from_us,
            until_us: micros(pause.until),
            ended_us: pause.ended_at.map(micros),
            reason: pause.reason.clone(),
            by_email: pause.by_email.clone(),
        };
        self.create_doc(organization, &id, &doc)
    }

    pub(super) fn x_end_pause(
        &self,
        organization: &str,
        stick: &StickId,
        at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let at_us = micros(at);
        // Not ended yet and still running at `at`.
        let running = self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @pk AND c.kind = 'pause' AND c.stick = @stick \
             AND c.from_us <= @at AND c.until_us > @at AND IS_NULL(c.ended_us)",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
                ("@at", at_us.into()),
            ],
        )?;
        let mut ended = false;
        for doc in running {
            let done = self.update_doc::<PauseDoc, _>(organization, &doc.id, |doc| {
                if doc.ended_us.is_some() {
                    return false;
                }
                doc.ended_us = Some(at_us);
                true
            })?;
            ended |= done.unwrap_or(false);
        }
        Ok(ended)
    }

    pub(super) fn x_pauses(
        &self,
        organization: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<ApprovedPause>, StoreError> {
        self.query_docs::<PauseDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'pause' AND c.until_us >= @since \
             AND (NOT IS_DEFINED(c.ended_us) OR IS_NULL(c.ended_us) OR c.ended_us >= @since) \
             ORDER BY c.from_us DESC",
            &[
                ("@pk", organization.into()),
                ("@since", micros(since).into()),
            ],
        )?
        .iter()
        .map(pause)
        .collect()
    }
}
