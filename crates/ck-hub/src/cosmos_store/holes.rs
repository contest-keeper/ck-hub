//! Holes in the event chains of sticks (W1 1.4), in the partition of the stick's organization.
//! Id `hole:<stick>:<boot>:<found_from as 20 digits>`, with the boot hashed when the id would be too
//! long for Cosmos (`hashed_id`). The stick is kept as `stick`, so deleting
//! the stick removes them with its other documents.

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};

use super::{CosmosStore, failed, from_micros, hashed_id, micros};
use crate::store::{Hole, HoleState, StoreError};

#[derive(Serialize, Deserialize, PartialEq)]
struct HoleDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    boot: String,
    found_from: u64,
    from_seq: u64,
    to_seq: u64,
    attempts: u32,
    last_asked_us: i64,
    state: HoleState,
}

fn hole_id(stick: &StickId, boot: &str, found_from: u64) -> String {
    hashed_id(
        &format!("hole:{}", stick.as_str()),
        boot,
        &format!(":{found_from:020}"),
    )
}

fn doc(organization: &str, hole: &Hole) -> HoleDoc {
    HoleDoc {
        id: hole_id(&hole.stick_id, &hole.boot_id, hole.found_from),
        pk: organization.to_owned(),
        kind: "hole".to_owned(),
        stick: hole.stick_id.as_str().to_owned(),
        boot: hole.boot_id.clone(),
        found_from: hole.found_from,
        from_seq: hole.from_seq,
        to_seq: hole.to_seq,
        attempts: hole.attempts,
        last_asked_us: micros(hole.last_asked),
        state: hole.state,
    }
}

fn hole(doc: HoleDoc) -> Result<Hole, StoreError> {
    Ok(Hole {
        stick_id: StickId::parse(&doc.stick).map_err(failed)?,
        boot_id: doc.boot,
        found_from: doc.found_from,
        from_seq: doc.from_seq,
        to_seq: doc.to_seq,
        attempts: doc.attempts,
        last_asked: from_micros(doc.last_asked_us)?,
        state: doc.state,
    })
}

impl CosmosStore {
    pub(super) fn x_add_hole(&self, organization: &str, hole: &Hole) -> Result<bool, StoreError> {
        let doc = doc(organization, hole);
        self.create_doc(organization, &doc.id, &doc)
    }

    pub(super) fn x_replace_hole(
        &self,
        organization: &str,
        seen: &Hole,
        hole: &Hole,
    ) -> Result<bool, StoreError> {
        let (seen, new) = (doc(organization, seen), doc(organization, hole));
        // The name of a hole never changes: a new range is a new hole.
        if seen.id != new.id {
            return Err(failed("a hole cannot be renamed"));
        }
        match self.read::<HoleDoc>(organization, &seen.id)? {
            // Two writers that read the same hole: only the first one's change is kept.
            Some((kept, etag)) if kept == seen => {
                self.replace_doc(organization, &new.id, &new, etag)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn x_holes(
        &self,
        organization: &str,
        stick: &StickId,
        open_only: bool,
    ) -> Result<Vec<Hole>, StoreError> {
        let open = if open_only {
            " AND c.state = 'open'"
        } else {
            ""
        };
        let mut holes = self
            .query_docs::<HoleDoc>(
                organization,
                &format!(
                    "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'hole' AND c.stick = @stick{open}"
                ),
                &[
                    ("@pk", organization.into()),
                    ("@stick", stick.as_str().into()),
                ],
            )?
            .into_iter()
            .map(hole)
            .collect::<Result<Vec<_>, _>>()?;
        // Sorted here: the id order is not the boot order once a boot is escaped or hashed.
        holes.sort_by(|a, b| (&a.boot_id, a.found_from).cmp(&(&b.boot_id, b.found_from)));
        Ok(holes)
    }

    /// The holes of every stick of the organization, one query.
    pub(super) fn x_holes_of_sticks(
        &self,
        organization: &str,
    ) -> Result<std::collections::HashMap<StickId, Vec<Hole>>, StoreError> {
        let mut by_stick: std::collections::HashMap<StickId, Vec<Hole>> =
            std::collections::HashMap::new();
        for doc in self.query_docs::<HoleDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'hole'",
            &[("@pk", organization.into())],
        )? {
            let hole = hole(doc)?;
            by_stick
                .entry(hole.stick_id.clone())
                .or_default()
                .push(hole);
        }
        for holes in by_stick.values_mut() {
            holes.sort_by(|a, b| (&a.boot_id, a.found_from).cmp(&(&b.boot_id, b.found_from)));
        }
        Ok(by_stick)
    }
}
