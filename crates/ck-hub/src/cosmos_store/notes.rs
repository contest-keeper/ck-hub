//! Organizer notes, in the partition of their organization. Id `onote:<note id>`, created and
//! never replaced. Every document has the `stick` field, so deleting a stick removes its notes.

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};

use super::commands::ord;
use super::{CosmosStore, failed, micros};
use crate::notes::OrganizerNote;
use crate::store::StoreError;

#[derive(Serialize, Deserialize)]
struct NoteDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    ord: String,
    note: OrganizerNote,
}

impl CosmosStore {
    pub(super) fn x_add_organizer_note(
        &self,
        organization: &str,
        stick: &StickId,
        note: &OrganizerNote,
    ) -> Result<(), StoreError> {
        let doc = NoteDoc {
            id: format!("onote:{}", note.id),
            pk: organization.to_owned(),
            kind: "organizer_note".to_owned(),
            stick: stick.as_str().to_owned(),
            ord: ord(micros(note.at), &note.id),
            note: note.clone(),
        };
        if self.create_doc(organization, &doc.id, &doc)? {
            Ok(())
        } else {
            Err(failed("a note with this id exists"))
        }
    }

    pub(super) fn x_organizer_notes_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<OrganizerNote>, StoreError> {
        Ok(self
            .query_docs::<NoteDoc>(
                organization,
                &format!(
                    "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'organizer_note' \
                     AND c.stick = @stick ORDER BY c.ord DESC"
                ),
                &[
                    ("@pk", organization.into()),
                    ("@stick", stick.as_str().into()),
                ],
            )?
            .into_iter()
            .map(|doc| doc.note)
            .collect())
    }
}
