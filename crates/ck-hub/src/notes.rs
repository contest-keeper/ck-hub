//! Notes an organizer writes about a stick (W6 6.4). They are only appended and listed: no
//! route edits or removes one, so what was written stays as written.

use ck_protocol::{Action, StickId};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::accounts::Account;
use crate::commands::{CommandError, new_command_id};
use crate::hub::Hub;
use crate::lock::Locked;
use crate::store::StoreError;

/// How many notes the page is given.
const LIST_LIMIT: u32 = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganizerNote {
    pub id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The address of the organizer who wrote it.
    pub author: String,
    pub text: String,
    /// The command that carried it to the stick, when the organizer chose to send it.
    pub command_id: Option<String>,
}

impl Hub {
    /// Keeps a note about `stick`; with `send` also queues it as a `Note` command, which only a stick
    /// that lists the `evidence` capability takes. The note is stored first; a refused send takes it back.
    ///
    /// # Errors
    /// [`CommandError::NotFound`] for a stick of another organization, `BadRequest` for text the
    /// protocol refuses (empty, over 500 characters, control characters) or a stick without the
    /// capability.
    pub fn add_organizer_note(
        &self,
        organization: &str,
        author: &Account,
        stick: &str,
        text: &str,
        send: bool,
    ) -> Result<OrganizerNote, CommandError> {
        let text = text.trim();
        if !ck_protocol::command::is_valid_message_text(text) {
            return Err(CommandError::BadRequest(
                "A note is 1 to 500 characters of plain text.".to_owned(),
            ));
        }
        let id = StickId::parse(stick).map_err(|_| CommandError::NotFound)?;
        if !self.is_stick_of(organization, &id)? {
            return Err(CommandError::NotFound);
        }
        // The note is stored before anything is sent, so an answer of success always means a listed
        // note: a stick must never get a note the organizer cannot see.
        let command_id = send.then(new_command_id);
        let note = OrganizerNote {
            id: new_command_id(),
            at: (self.clock)(),
            author: author.email.clone(),
            text: text.to_owned(),
            command_id: command_id.clone(),
        };
        self.store.add_organizer_note(organization, &id, &note)?;
        if let Some(command_id) = command_id {
            let action = Action::Note {
                text: text.to_owned(),
            };
            if let Err(error) = self.queue_command_as(
                organization,
                author,
                stick,
                action,
                None,
                true,
                command_id,
                None,
            ) {
                // A refused send leaves no note.
                if let Err(undo) = self.store.remove_organizer_note(organization, &note.id) {
                    tracing::error!("a note whose send was refused was not removed: {undo}");
                }
                return Err(error);
            }
        }
        // The kind only, as with a message: the text does not belong in the activity log.
        let name = self.stick_name(organization, stick);
        self.note(
            organization,
            &author.email,
            format!("added a note to {name}"),
            Some(stick),
        );
        Ok(note)
    }

    /// Keeps a note about a contest of the organization. It is never sent to a stick.
    ///
    /// # Errors
    /// [`CommandError::NotFound`] for a contest that does not exist, `BadRequest` for bad text.
    pub fn add_contest_note(
        &self,
        organization: &str,
        author: &Account,
        contest: &str,
        text: &str,
    ) -> Result<OrganizerNote, CommandError> {
        let text = text.trim();
        // Notes are shown to every organizer: no control characters, no wall of text.
        if !ck_protocol::command::is_valid_message_text(text) {
            return Err(CommandError::BadRequest(
                "A note is 1 to 500 characters of plain text.".to_owned(),
            ));
        }
        // Held across the check and the write: `delete_contest` waits on it, so no note outlives its contest.
        let _no_site_changes = self.site_changes.locked();
        // A note under a contest the organization does not have would show up when the name is used later.
        if !self
            .contests(organization)?
            .iter()
            .any(|c| c.name == contest)
        {
            return Err(CommandError::NotFound);
        }
        let note = OrganizerNote {
            id: new_command_id(),
            at: (self.clock)(),
            author: author.email.clone(),
            text: text.to_owned(),
            command_id: None,
        };
        self.store.add_contest_note(organization, contest, &note)?;
        self.note(
            organization,
            &author.email,
            format!("added a note to the contest {contest}"),
            None,
        );
        Ok(note)
    }

    /// The notes of a contest of the organization, newest first; `None` for any other contest.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    pub fn contest_notes_of(
        &self,
        organization: &str,
        contest: &str,
    ) -> Result<Option<Vec<OrganizerNote>>, StoreError> {
        if !self
            .contests(organization)?
            .iter()
            .any(|c| c.name == contest)
        {
            return Ok(None);
        }
        self.store
            .contest_notes_of(organization, contest, LIST_LIMIT)
            .map(Some)
    }

    /// The notes of a stick of the organization, newest first; `None` for any other stick.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    pub fn organizer_notes_of(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<Vec<OrganizerNote>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        if !self.is_stick_of(organization, &id)? {
            return Ok(None);
        }
        self.store
            .organizer_notes_of(organization, &id, LIST_LIMIT)
            .map(Some)
    }

    /// Whether the stick is one of the organization, archived or not yet booted too: unlike
    /// `stick_secret`, which only answers for a stick that can authenticate.
    pub(crate) fn is_stick_of(&self, organization: &str, id: &StickId) -> Result<bool, StoreError> {
        Ok(self
            .stick_entries(organization)?
            .iter()
            .any(|stick| stick.stick_id == *id && stick.deleted_at.is_none()))
    }
}
