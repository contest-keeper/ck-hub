//! A batch: one or more actions for each of several sticks. It is the single command send done in a
//! loop, so the queue, the signature, the limits and the acknowledgement are the ones of a single
//! command; this module only decides which stick gets which action and says why one does not.
//! Progress is read from the commands themselves (`GET .../commands/{id}`), so nothing else is kept.

use std::collections::HashSet;

use ck_protocol::{Action, StickId};
use serde::Serialize;

use crate::accounts::Account;
use crate::activity::{BatchRef, Mark};
use crate::commands::{CommandError, action_type};
use crate::hub::{Hub, ONLINE_WINDOW_SECONDS};
use crate::messages::{MAX_RECIPIENTS, NOT_CONFIRMED};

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
    /// Ties the log entries and the commands of this batch together; none for a single stick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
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
    #[allow(clippy::too_many_lines)] // One pass over the sticks; splitting it would hide the part-way failure rule.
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
        let batch = BatchRef::of(ids.len());
        let mut items: Vec<BatchItem> = Vec::new();
        // Once something is queued, a store failure must not hide it: a 503 would invite sending
        // the whole batch again. The rest is listed as skipped instead, and nothing more is tried.
        let mut down = false;
        for id in &ids {
            // The name is read from the store, so a stick left out after a failure goes by its id.
            let name = if down {
                format!("stick {id}")
            } else {
                self.stick_name(organization, id)
            };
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
            let why_not = if down {
                Some(NOT_CONFIRMED.to_owned())
            } else {
                match self.cannot_receive(organization, id) {
                    Err(CommandError::Store(error))
                        if items.iter().any(|i| i.status == "queued") =>
                    {
                        tracing::error!("a batch stopped part way: {error}");
                        down = true;
                        Some(NOT_CONFIRMED.to_owned())
                    }
                    other => other?,
                }
            };
            if let Some(why) = why_not {
                items.extend(actions.iter().map(|action| item(action, Err(why.clone()))));
                continue;
            }
            for action in actions {
                if down {
                    items.push(item(action, Err(NOT_CONFIRMED.to_owned())));
                    continue;
                }
                // The capability is checked inside the single send, so a stick that does not
                // advertise it is never sent the command.
                match self.queue_command_for(
                    organization,
                    sender,
                    id,
                    action.clone(),
                    lifetime_seconds,
                    false,
                    batch.as_ref(),
                ) {
                    Ok(command) => items.push(item(action, Ok(command.id))),
                    Err(CommandError::Store(error)) => {
                        if !items.iter().any(|i| i.status == "queued") {
                            return Err(CommandError::Store(error));
                        }
                        tracing::error!("a batch stopped part way: {error}");
                        down = true;
                        items.push(item(action, Err(NOT_CONFIRMED.to_owned())));
                    }
                    Err(error) => items.push(item(action, Err(error.to_string()))),
                }
            }
        }
        self.note_items(organization, sender, &items, batch.as_ref());
        let queued = items.iter().filter(|i| i.status == "queued").count();
        Ok(BatchResult {
            batch: batch.map(|b| b.id),
            targets: ids.len(),
            queued,
            skipped: items.len() - queued,
            items,
        })
    }

    /// One line per stick and action, so each stick's own history says what reached it.
    fn note_items(
        &self,
        organization: &str,
        sender: &Account,
        items: &[BatchItem],
        batch: Option<&BatchRef>,
    ) {
        for item in items {
            let kind = item.action.replace('_', " ");
            let (what, result) = match &item.reason {
                None => (
                    format!("sent the {kind} command to {}", item.name),
                    "queued",
                ),
                Some(why) => (
                    format!("could not send the {kind} command to {}: {why}", item.name),
                    "skipped",
                ),
            };
            self.note_marked(
                organization,
                &sender.email,
                what,
                Some(&item.stick_id),
                Mark {
                    batch,
                    result: Some(result),
                },
            );
        }
    }

    /// The sticks of a contest that can be sent to, or the chosen ones without repeats.
    pub(crate) fn target_ids(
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
    fn a_store_failure_part_way_keeps_what_was_queued() {
        use crate::store::Store;
        use ck_protocol::{Heartbeat, RecorderState, RecorderStatus, RecordingMode};

        let Some(store) = crate::cosmos_fixture::TestCosmos::new().map(std::sync::Arc::new) else {
            return;
        };
        let org = store
            .ensure_organization("default", "Default")
            .expect("write")
            .id;
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("registry.json");
        let stick = |id: &str| {
            format!(
                r#"{{"stick_id":"{id}","token":"t-{id}","team":"{id}","site":"s","contest":"c","image":"x.img","created_at":"2026-11-10T15:22:00","machine_number":1}}"#
            )
        };
        std::fs::write(
            &file,
            format!(
                r#"{{"sticks":[{},{}]}}"#,
                stick("stick-a"),
                stick("stick-b")
            ),
        )
        .expect("registry");
        let now = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let hub = Hub::new(
            crate::Registry::open(file).expect("open"),
            store.clone(),
            None,
            Box::new(move || now),
        );
        for id in ["stick-a", "stick-b"] {
            let heartbeat = Heartbeat {
                stick_id: StickId::parse(id).expect("id"),
                boot_id: "boot-1".to_owned(),
                seq: 1,
                sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
                uptime_s: 1,
                hostname: "h".to_owned(),
                image_version: "v".to_owned(),
                config_sha256: "0".repeat(64),
                team: id.to_owned(),
                site: "s".to_owned(),
                recording: RecorderStatus {
                    mode: RecordingMode::Low,
                    state: RecorderState::Recording,
                },
                screen_unlock: false,
                screenshot: false,
                recording_control: false,
                allowed_sites_sha256: None,
                firewall: None,
                identity_required: None,
                event_head: None,
                config_trust: None,
                connectivity: None,
                capabilities: Vec::new(),
                contest_window_sha256: None,
                queue: None,
                protection: None,
                clock_offset_ms: None,
                devices_sha256: None,
                battery: None,
            };
            store.record_heartbeat(&org, heartbeat, now).expect("write");
        }
        let sender = Account {
            id: "u".to_owned(),
            email: "o@example.org".to_owned(),
            staff: false,
        };
        let sticks = ["stick-a".to_owned(), "stick-b".to_owned()];
        let targets = Targets::Sticks(sticks.to_vec());
        let lock = [Action::LockScreen];

        // Nothing queued yet: the failure is the answer, as before.
        *store.hooks.command_room.lock().expect("room") = Some(0);
        assert!(matches!(
            hub.run_batch(&org, &sender, &targets, &lock, None, None),
            Err(CommandError::Store(_))
        ));
        assert!(matches!(
            hub.send_message(&org, &sender, &sticks, "hello"),
            Err(CommandError::Store(_))
        ));

        *store.hooks.command_room.lock().expect("room") = Some(1);
        let batch = hub
            .run_batch(&org, &sender, &targets, &lock, None, None)
            .expect("partial");
        assert_eq!((batch.queued, batch.skipped), (1, 1));
        assert!(batch.items[0].command_id.is_some());
        assert_eq!(batch.items[1].reason.as_deref(), Some(NOT_CONFIRMED));

        *store.hooks.command_room.lock().expect("room") = Some(2);
        let sent = hub
            .send_message(&org, &sender, &sticks, "hello")
            .expect("partial");
        assert_eq!(sent.sent, 1);
        assert_eq!(sent.skipped[0].stick_id, "stick-b");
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
            firewall: false,
            capabilities: 0,
        };
        assert!(all.missing(&Action::StartRecording).is_none());
    }
}
