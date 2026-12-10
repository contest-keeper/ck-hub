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
    /// A note about a stick has `stick`, one about a contest has `contest`: never both.
    #[serde(skip_serializing_if = "Option::is_none")]
    stick: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contest: Option<String>,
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
        self.create_note(organization, Some(stick.as_str().to_owned()), None, note)
    }

    pub(super) fn x_add_contest_note(
        &self,
        organization: &str,
        contest: &str,
        note: &OrganizerNote,
    ) -> Result<(), StoreError> {
        self.create_note(organization, None, Some(contest.to_owned()), note)
    }

    fn create_note(
        &self,
        organization: &str,
        stick: Option<String>,
        contest: Option<String>,
        note: &OrganizerNote,
    ) -> Result<(), StoreError> {
        let doc = NoteDoc {
            id: format!("onote:{}", note.id),
            pk: organization.to_owned(),
            kind: "organizer_note".to_owned(),
            stick,
            contest,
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

    pub(super) fn x_contest_notes_of(
        &self,
        organization: &str,
        contest: &str,
        limit: u32,
    ) -> Result<Vec<OrganizerNote>, StoreError> {
        Ok(self
            .query_docs::<NoteDoc>(
                organization,
                &format!(
                    "SELECT TOP {limit} * FROM c WHERE c.pk = @pk AND c.kind = 'organizer_note' \
                     AND c.contest = @contest ORDER BY c.ord DESC"
                ),
                &[("@pk", organization.into()), ("@contest", contest.into())],
            )?
            .into_iter()
            .map(|doc| doc.note)
            .collect())
    }

    /// Removes every note of a contest, for the contest's deletion.
    pub(super) fn x_delete_contest_notes(
        &self,
        organization: &str,
        contest: &str,
    ) -> Result<(), StoreError> {
        for doc in self.query_docs::<NoteDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @pk AND c.kind = 'organizer_note' AND c.contest = @contest",
            &[("@pk", organization.into()), ("@contest", contest.into())],
        )? {
            self.delete_doc(organization, &doc.id)?;
        }
        Ok(())
    }
}
