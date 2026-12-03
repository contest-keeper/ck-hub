//! A batch: one or more actions for each of several sticks. It is the single command send done in a
//! loop, so the queue, the signature, the limits and the acknowledgement are the ones of a single
//! command; this module only decides which stick gets which action and says why one does not.
//! Progress is read from the commands themselves (`GET .../commands/{id}`), so nothing else is kept.

use std::collections::HashSet;

use ck_protocol::{Action, StickId};
use serde::Serialize;

use crate::accounts::Account;
use crate::commands::{CommandError, action_type};
use crate::hub::{Hub, ONLINE_WINDOW_SECONDS};
use crate::messages::MAX_RECIPIENTS;

/// Actions in one batch.
pub const MAX_ACTIONS: usize = 5;

/// What a batch may be made of: sticks by id, or every stick of one contest.
#[derive(Debug)]
pub enum Targets {
    Sticks(Vec<String>),
    Contest(String),
}

#[derive(Debug, Serialize, PartialEq)]
pub struct BatchItem {
    pub stick_id: String,
    pub name: String,
    pub action: &'static str,
    /// `queued` (a command exists; read it for its state) or `skipped`.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct BatchResult {
    /// Sticks the batch was for.
    pub targets: usize,
    pub queued: usize,
    pub skipped: usize,
    pub items: Vec<BatchItem>,
}

/// An action that ends something a contestant or an organizer relies on: the caller must confirm the
/// number of sticks.
#[must_use]
pub fn needs_confirmation(action: &Action) -> bool {
    matches!(
        action,
        Action::Shutdown | Action::UnlockScreen | Action::StopRecording
    )
}

impl Hub {
    /// Queues every action for every target stick that can take it. A stick that cannot is listed
    /// with the reason and the others still get theirs. The whole batch counts once against the
    /// sender's commands per minute.
    ///
    /// `confirm` must equal the number of target sticks when an action needs confirmation.
    ///
    /// # Errors
    /// [`CommandError::BadRequest`] for a list that is not allowed or a missing confirmation,
    /// [`CommandError::RateLimited`] past the limit, [`CommandError::Store`] for a store failure.
    pub fn run_batch(
        &self,
        organization: &str,
        sender: &Account,
        targets: &Targets,
        actions: &[Action],
        confirm: Option<usize>,
        lifetime_seconds: Option<i64>,
    ) -> Result<BatchResult, CommandError> {
        let bad = |why: &str| CommandError::BadRequest(why.to_owned());
        if actions.is_empty() {
            return Err(bad("Choose at least one action."));
        }
        if actions.len() > MAX_ACTIONS {
            return Err(bad("Too many actions were chosen for one batch."));
        }
        let mut kinds = HashSet::new();
        if !actions.iter().all(|a| kinds.insert(action_type(a))) {
            return Err(bad("Each action may appear once in a batch."));
        }
        let ids = self.target_ids(organization, targets)?;
        if ids.is_empty() {
            return Err(bad("There is no stick to send to."));
        }
        if ids.len() > MAX_RECIPIENTS {
            return Err(bad("Too many sticks were chosen for one batch."));
        }
        // Guards against a script or a stale page ending something on more sticks than meant.
        if actions.iter().any(needs_confirmation) && confirm != Some(ids.len()) {
            return Err(CommandError::BadRequest(format!(
                "This batch needs confirming for {} sticks.",
                ids.len()
            )));
        }
        let now = (self.clock)();
        self.command_rate_limit(&sender.id, now)?;
        let mut items = Vec::new();
        for id in &ids {
            let name = self.stick_name(organization, id);
            let item = |action: &Action, command: Result<String, String>| {
                let (status, reason, command_id) = match command {
                    Ok(command_id) => ("queued", None, Some(command_id)),
                    Err(why) => ("skipped", Some(why), None),
                };
                BatchItem {
                    stick_id: id.clone(),
                    name: name.clone(),
                    action: action_type(action),
                    status,
                    reason,
                    command_id,
                }
            };
            if let Some(why) = self.cannot_receive(organization, id)? {
                items.extend(actions.iter().map(|action| item(action, Err(why.clone()))));
                continue;
            }
            for action in actions {
                // The capability is checked inside the single send, so a stick that does not
                // advertise it is never sent the command.
                match self.queue_command_for(
                    organization,
                    sender,
                    id,
                    action.clone(),
                    lifetime_seconds,
                    false,
                ) {
                    Ok(command) => items.push(item(action, Ok(command.id))),
                    Err(CommandError::Store(error)) => return Err(CommandError::Store(error)),
                    Err(error) => items.push(item(action, Err(error.to_string()))),
                }
            }
        }
        let queued = items.iter().filter(|i| i.status == "queued").count();
        Ok(BatchResult {
            targets: ids.len(),
            queued,
            skipped: items.len() - queued,
            items,
        })
    }

    /// The sticks of a contest that can be sent to, or the chosen ones without repeats.
    fn target_ids(
        &self,
        organization: &str,
        targets: &Targets,
    ) -> Result<Vec<String>, CommandError> {
        match targets {
            Targets::Sticks(ids) => {
                let mut seen = HashSet::new();
                Ok(ids
                    .iter()
                    .filter(|id| seen.insert(id.as_str()))
                    .cloned()
                    .collect())
            }
            Targets::Contest(name) => Ok(self
                .stick_entries(organization)?
                .into_iter()
                .filter(|s| s.contest == *name && s.archived_at.is_none() && s.retired_at.is_none())
                .map(|s| s.stick_id.to_string())
                .collect()),
        }
    }

    /// Why nothing can be sent to this stick now, or `None`. A command to a stick that is not
    /// online would sit in the queue and run when it is next switched on, which is not what a batch
    /// for the sticks in the room means.
    fn cannot_receive(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<String>, CommandError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(Some(CommandError::NotFound.to_string()));
        };
        let entry = self
            .stick_entries(organization)?
            .into_iter()
            .find(|entry| entry.stick_id == id);
        let Some(entry) = entry else {
            return Ok(Some(CommandError::NotFound.to_string()));
        };
        if entry.archived_at.is_some() {
            return Ok(Some("The stick is archived.".to_owned()));
        }
        if entry.retired_at.is_some() {
            return Ok(Some("The credential of the stick is retired.".to_owned()));
        }
        let now = (self.clock)();
        let online = self
            .store
            .last_heartbeat(organization, &id)?
            .is_some_and(|seen| (now - seen.received_at).whole_seconds() <= ONLINE_WINDOW_SECONDS);
        Ok((!online).then(|| "The stick is offline.".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::Features;

    #[test]
    fn only_the_actions_that_end_something_need_confirming() {
        assert!(needs_confirmation(&Action::Shutdown));
        assert!(needs_confirmation(&Action::UnlockScreen));
        assert!(needs_confirmation(&Action::StopRecording));
        assert!(!needs_confirmation(&Action::LockScreen));
        assert!(!needs_confirmation(&Action::Screenshot));
        assert!(!needs_confirmation(&Action::StartRecording));
        assert!(!needs_confirmation(&Action::Message { text: "x".into() }));
    }

    #[test]
    fn a_missing_capability_is_named_and_a_plain_action_needs_none() {
        let none = Features::default();
        assert!(none.missing(&Action::Shutdown).is_none());
        assert!(none.missing(&Action::LockScreen).is_none());
        for action in [
            Action::UnlockScreen,
            Action::Screenshot,
            Action::StartRecording,
            Action::StopRecording,
        ] {
            assert!(none.missing(&action).is_some());
        }
        let all = Features {
            screen_unlock: true,
            screenshot: true,
            recording_control: true,
            allowed_sites: false,
        };
        assert!(all.missing(&Action::StartRecording).is_none());
    }
}
