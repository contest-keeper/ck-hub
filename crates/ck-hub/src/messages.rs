//! Messages between organizers and contestants, one thread per stick. What a contestant writes
//! is a `message` event of the stick; what an organizer sends is a `message` command. Both are
//! kept by the stores already, so a thread is read from them and nothing is stored twice.

use ck_protocol::{Action, EventKind, StickId, StickMessage};
use serde::Serialize;
use time::OffsetDateTime;

use crate::accounts::Account;
use crate::activity::{BatchRef, Mark};
use crate::commands::CommandError;
use crate::hub::Hub;
use crate::store::StoreError;

/// Sticks one message may be sent to.
pub const MAX_RECIPIENTS: usize = 1000;

/// Messages a thread shows, newest last.
pub const THREAD_LIMIT: u32 = 200;

/// How long a sent message waits for a stick that is not online.
const MESSAGE_LIFETIME_SECONDS: i64 = 3600;

#[derive(Debug, Serialize, PartialEq)]
pub struct ThreadItem {
    /// `stick` for what the contestant wrote, `organizer` for what was sent to the stick.
    pub from: &'static str,
    pub text: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Who sent it, for an organizer's message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Where an organizer's message is: queued, delivered, done, refused, failed or expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<&'static str>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Skipped {
    pub stick_id: String,
    pub error: String,
}

/// Why a stick is listed as skipped after the store failed part way. A write that failed may still
/// have been made, so it does not claim the stick got nothing.
pub(crate) const NOT_CONFIRMED: &str = "The Hub could not confirm that this was saved. Please check the stick before sending it again.";

#[derive(Debug, Serialize, PartialEq)]
pub struct Sent {
    /// Ties the log entries of a message to several sticks together; none for one stick.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    pub sent: usize,
    pub skipped: Vec<Skipped>,
}

impl Hub {
    /// The messages of one stick of the organization, oldest first, or `None` for an id that is
    /// not a stick id.
    ///
    /// # Errors
    /// [`StoreError`] when the events or commands cannot be read.
    pub fn thread_of_stick(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<Vec<ThreadItem>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        let now = (self.clock)();
        let mut items: Vec<ThreadItem> = self
            .store
            .events_of_kinds(organization, &id, &[EventKind::Message])?
            .into_iter()
            .filter_map(|s| {
                // What fails the protocol's check is never shown, as for the team name.
                let message: StickMessage = serde_json::from_value(s.event.payload).ok()?;
                message.is_valid().then_some(ThreadItem {
                    from: "stick",
                    text: message.text,
                    at: s.received_at,
                    by: None,
                    state: None,
                })
            })
            .collect();
        for command in self.store.messages_of(organization, &id, THREAD_LIMIT)? {
            if let Action::Message { text } = &command.signed.command.action {
                items.push(ThreadItem {
                    from: "organizer",
                    text: text.clone(),
                    at: command.created_at,
                    by: Some(command.sent_by_email.clone()),
                    state: Some(command.shown_state(now)),
                });
            }
        }
        items.sort_by_key(|item| item.at);
        let from = items
            .len()
            .saturating_sub(usize::try_from(THREAD_LIMIT).unwrap_or(usize::MAX));
        Ok(Some(items.split_off(from)))
    }

    /// Sends one message to each of the given sticks. A stick that cannot take it is listed with
    /// the reason; the others still get it. The whole send counts once against the sender's
    /// commands per minute.
    ///
    /// # Errors
    /// [`CommandError::BadRequest`] for a text or a list that is not allowed,
    /// [`CommandError::RateLimited`] past the limit, [`CommandError::Store`] for a store failure.
    pub fn send_message(
        &self,
        organization: &str,
        sender: &Account,
        sticks: &[String],
        text: &str,
    ) -> Result<Sent, CommandError> {
        let bad = |why: &str| CommandError::BadRequest(why.to_owned());
        if sticks.is_empty() {
            return Err(bad("Choose at least one stick."));
        }
        if sticks.len() > MAX_RECIPIENTS {
            return Err(bad("Too many sticks were chosen for one message."));
        }
        if !ck_protocol::command::is_valid_message_text(text) {
            return Err(bad("The message must have 1 to 500 characters."));
        }
        let now = (self.clock)();
        self.command_rate_limit(&sender.id, now)?;
        let mut sent = 0;
        let mut skipped = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let unique: Vec<&String> = sticks.iter().filter(|s| seen.insert(s.as_str())).collect();
        let batch = BatchRef::of(unique.len());
        let mut down = false;
        for stick in unique {
            if down {
                skipped.push(Skipped {
                    stick_id: stick.clone(),
                    error: NOT_CONFIRMED.to_owned(),
                });
                continue;
            }
            let action = Action::Message {
                text: text.to_owned(),
            };
            match self.queue_command_for(
                organization,
                sender,
                stick,
                action,
                Some(MESSAGE_LIFETIME_SECONDS),
                false,
                batch.as_ref(),
            ) {
                Ok(_) => {
                    sent += 1;
                    // Never the text: a message does not belong in the log.
                    self.note_marked(
                        organization,
                        &sender.email,
                        format!("sent a message to {}", self.stick_name(organization, stick)),
                        Some(stick),
                        Mark {
                            batch: batch.as_ref(),
                            result: Some("queued"),
                        },
                    );
                }
                // As in a batch: once a message is queued, the answer must say so.
                Err(CommandError::Store(error)) if sent > 0 => {
                    tracing::error!("a message send stopped part way: {error}");
                    down = true;
                    skipped.push(Skipped {
                        stick_id: stick.clone(),
                        error: NOT_CONFIRMED.to_owned(),
                    });
                }
                Err(CommandError::Store(error)) => return Err(CommandError::Store(error)),
                Err(error) => skipped.push(Skipped {
                    stick_id: stick.clone(),
                    error: error.to_string(),
                }),
            }
        }
        Ok(Sent {
            batch: batch.map(|b| b.id),
            sent,
            skipped,
        })
    }
}
