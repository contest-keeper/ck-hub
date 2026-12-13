//! Commands the Hub sends to a stick. The data types and
//! the signature are in `ck-protocol` and `ck-crypto`. This is the Hub's side: who may send, the
//! queue, delivery in the heartbeat reply and the ack that closes a command. See
//! `docs/superpowers/specs/2026-11-18-hub-commands-design.md`.

use ck_protocol::command::MAX_LIFETIME_S;
use ck_protocol::{
    AckResult, Action, Command, CommandAck, Event, Heartbeat, Refusal, SignedCommand, StickId,
    Timestamp, capability,
};
use serde::Serialize;
use time::{Duration, OffsetDateTime};

use crate::accounts::Account;
use crate::activity::{BatchRef, Mark};
use crate::hub::Hub;
use crate::sites::is_list;
use crate::store::StoreError;

/// What a sender gets when they ask for no lifetime.
pub const DEFAULT_LIFETIME_SECONDS: i64 = 300;

/// A command that lives a shorter time than this is gone before a heartbeat can carry it.
pub const MIN_LIFETIME_SECONDS: i64 = 30;

/// Commands of one stick that are neither finished nor expired.
pub const MAX_OPEN_PER_STICK: usize = 10;

/// Commands one person may send in a minute.
pub const MAX_PER_MINUTE: u32 = 20;

/// How long a finished command stays in the history.
pub const HISTORY_DAYS: i64 = 90;

/// How many commands the history shows.
pub const HISTORY_LIMIT: u32 = 50;

/// What the last heartbeat of a stick says it can do. A command it cannot run is never sent.
#[derive(Debug, Clone, Copy, Default)]
// Each is one capability a heartbeat reports, independent of the others.
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Features {
    pub screen_unlock: bool,
    pub screenshot: bool,
    pub recording_control: bool,
    pub allowed_sites: bool,
    pub firewall: bool,
    /// Bit `i` is set when the stick lists `capability::ALL[i]`.
    pub capabilities: u32,
}

// Every known capability needs its own bit.
const _: () = assert!(capability::ALL.len() <= u32::BITS as usize);

impl Features {
    /// What the heartbeat says the stick can do.
    pub(crate) fn of(heartbeat: &Heartbeat) -> Self {
        let listed = |name: &str| heartbeat.capabilities.iter().any(|c| c == name);
        Self {
            screen_unlock: heartbeat.screen_unlock,
            screenshot: heartbeat.screenshot,
            recording_control: heartbeat.recording_control,
            allowed_sites: heartbeat.allowed_sites_sha256.is_some(),
            firewall: heartbeat.firewall.is_some() && heartbeat.allowed_sites_sha256.is_some(),
            capabilities: capability::ALL
                .iter()
                .enumerate()
                .filter(|(_, name)| listed(name))
                .fold(0, |bits, (at, _)| bits | 1 << at),
        }
    }

    pub(crate) fn lists(self, name: &str) -> bool {
        capability::ALL
            .iter()
            .position(|known| *known == name)
            .is_some_and(|at| self.capabilities & (1 << at) != 0)
    }

    /// Whether the stick can run `action`. An older agent would discard a whole reply holding an
    /// action it does not know.
    fn allow(self, action: &Action) -> bool {
        self.missing(action).is_none()
    }

    /// Why the stick cannot run `action`, or `None` when it can. Shared by the single send and the
    /// batch runner, so both say the same thing.
    pub(crate) fn missing(self, action: &Action) -> Option<&'static str> {
        match action {
            Action::UnlockScreen if !self.screen_unlock => {
                Some("This stick has not reported support for unlocking the screen.")
            }
            Action::Screenshot if !self.screenshot => {
                Some("This stick has not reported support for screenshots.")
            }
            Action::StartRecording | Action::StopRecording if !self.recording_control => {
                Some("This stick has not reported support for recording control.")
            }
            Action::SetAllowedSites { .. } if !self.allowed_sites => {
                Some("This stick has not reported support for allowed sites.")
            }
            Action::ReplaceAllowedSites { .. } | Action::ResetAllowedSites if !self.firewall => {
                Some("This stick has not reported support for editing its firewall.")
            }
            // An action from a newer protocol goes only to a stick that lists its capability.
            _ => action
                .capability()
                .filter(|name| !self.lists(name))
                .map(|_| "This stick has not reported support for this command."),
        }
    }
}

/// Where a command is. `Queued` and `Delivered` become `expired` when `expires_at` passes without
/// an ack; that is worked out when it is read, so nothing has to run at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
    Queued,
    Delivered,
    Done,
    Refused,
    Failed,
}

impl CommandState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Done => "done",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "queued" => Self::Queued,
            "delivered" => Self::Delivered,
            "done" => Self::Done,
            "refused" => Self::Refused,
            "failed" => Self::Failed,
            _ => return None,
        })
    }

    pub(crate) fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Delivered)
    }
}

/// A command as kept: the signed form that is sent, who sent it and how it went.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredCommand {
    pub signed: SignedCommand,
    pub sent_by_user_id: String,
    /// As it was when the command was sent.
    pub sent_by_email: String,
    pub state: CommandState,
    pub refusal: Option<Refusal>,
    pub created_at: OffsetDateTime,
    pub delivered_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    /// The batch it was sent in, and how many sticks that batch had; none and 0 for a single send.
    pub batch: Option<String>,
    pub batch_size: u32,
}

impl StoredCommand {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.signed.command.id
    }

    #[must_use]
    pub fn expires_at(&self) -> OffsetDateTime {
        self.signed.command.expires_at.as_offset_date_time()
    }

    /// The state to show at `now`: an open command past its end is expired.
    #[must_use]
    pub fn shown_state(&self, now: OffsetDateTime) -> &'static str {
        if self.state.is_open() && self.expires_at() <= now {
            "expired"
        } else {
            self.state.as_str()
        }
    }
}

/// What the API shows of a command.
#[derive(Debug, Serialize, PartialEq)]
pub struct CommandView {
    pub id: String,
    pub stick_id: StickId,
    pub action: Action,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    pub sent_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub delivered_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub batch_size: u32,
}

// serde's skip_serializing_if hands over a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn view(stored: &StoredCommand, now: OffsetDateTime) -> CommandView {
    CommandView {
        id: stored.id().to_owned(),
        stick_id: stored.signed.command.stick_id.clone(),
        action: stored.signed.command.action.clone(),
        state: stored.shown_state(now),
        refusal: stored.refusal,
        sent_by: stored.sent_by_email.clone(),
        created_at: stored.created_at,
        delivered_at: stored.delivered_at,
        finished_at: stored.finished_at,
        expires_at: stored.expires_at(),
        batch: stored.batch.clone(),
        batch_size: stored.batch_size,
    }
}

/// The name of an action as it is kept next to the command.
#[must_use]
pub fn action_type(action: &Action) -> &'static str {
    match action {
        Action::Message { .. } => "message",
        Action::LockScreen => "lock_screen",
        Action::UnlockScreen => "unlock_screen",
        Action::Shutdown => "shutdown",
        Action::Screenshot => "screenshot",
        Action::StartRecording => "start_recording",
        Action::StopRecording => "stop_recording",
        Action::SetAllowedSites { .. } => "set_allowed_sites",
        Action::ReplaceAllowedSites { .. } => "replace_allowed_sites",
        Action::ResetAllowedSites => "reset_allowed_sites",
        Action::SetIdentityRequired { .. } => "set_identity_required",
        Action::Resend { .. } => "resend",
        Action::SelfTest => "self_test",
        Action::Pause { .. } => "pause",
        Action::Resume => "resume",
        Action::SetContestWindow { .. } => "set_contest_window",
        Action::Note { .. } => "note",
        _ => "other",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("The stick was not found.")]
    NotFound,
    #[error("{0}")]
    BadRequest(String),
    #[error("This stick already has {MAX_OPEN_PER_STICK} commands waiting.")]
    TooManyOpen,
    #[error("Too many commands were sent within one minute. Please wait and try again.")]
    RateLimited,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl Hub {
    /// Signs a command for a stick of `organization` and queues it. The stick takes it with its next
    /// heartbeat.
    ///
    /// # Errors
    /// [`CommandError::NotFound`] when the stick is not one of the organization's,
    /// [`CommandError::BadRequest`] for an action or lifetime that is not allowed,
    /// [`CommandError::TooManyOpen`] and [`CommandError::RateLimited`] past the limits.
    pub fn send_command(
        &self,
        organization: &str,
        sender: &Account,
        stick: &str,
        action: Action,
        lifetime_seconds: Option<i64>,
    ) -> Result<CommandView, CommandError> {
        self.queue_command_for(
            organization,
            sender,
            stick,
            action,
            lifetime_seconds,
            true,
            None,
        )
    }

    /// [`Hub::send_command`]; `limited` says whether this one counts against the sender's commands
    /// per minute. A message to many sticks counts once, where the caller did it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_command_for(
        &self,
        organization: &str,
        sender: &Account,
        stick: &str,
        action: Action,
        lifetime_seconds: Option<i64>,
        limited: bool,
        batch: Option<&BatchRef>,
    ) -> Result<CommandView, CommandError> {
        self.queue_command_as(
            organization,
            sender,
            stick,
            action,
            lifetime_seconds,
            limited,
            new_command_id(),
            batch,
        )
    }

    /// [`Hub::queue_command_for`] with the id chosen by the caller, who needs it before the command
    /// is queued (a note is stored with it first).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_command_as(
        &self,
        organization: &str,
        sender: &Account,
        stick: &str,
        action: Action,
        lifetime_seconds: Option<i64>,
        limited: bool,
        command_id: String,
        batch: Option<&BatchRef>,
    ) -> Result<CommandView, CommandError> {
        // The Hub sends this one itself from the kept lists; one sent by hand would be undone at the
        // next heartbeat, and a stick that does not know it would drop the whole reply.
        if is_list(&action) {
            return Err(CommandError::BadRequest(
                "Allowed sites are set on the contest or the stick, not sent as a command."
                    .to_owned(),
            ));
        }
        let id = StickId::parse(stick).map_err(|_| CommandError::NotFound)?;
        let Some((owner, token, scope)) = self.stick_secret(&id)? else {
            return Err(CommandError::NotFound);
        };
        let now = (self.clock)();
        if owner != organization
            || scope.is_some_and(|scope| !scope.accepts_at(now, Duration::ZERO))
        {
            return Err(CommandError::NotFound);
        }
        if matches!(
            action,
            Action::UnlockScreen
                | Action::Screenshot
                | Action::StartRecording
                | Action::StopRecording
        ) || action.capability().is_some()
        {
            let seen = self.store.last_heartbeat(organization, &id)?;
            let features =
                seen.map_or_else(Features::default, |seen| Features::of(&seen.heartbeat));
            if let Some(why) = features.missing(&action) {
                return Err(CommandError::BadRequest(why.to_owned()));
            }
        }
        let lifetime = lifetime_seconds.unwrap_or(DEFAULT_LIFETIME_SECONDS);
        if !(MIN_LIFETIME_SECONDS..=MAX_LIFETIME_S).contains(&lifetime) {
            return Err(CommandError::BadRequest(format!(
                "The lifetime must be between {MIN_LIFETIME_SECONDS} and {MAX_LIFETIME_S} seconds."
            )));
        }
        let issued_at = now.replace_nanosecond(0).unwrap_or(now);
        let command = Command {
            id: command_id,
            stick_id: id.clone(),
            issued_at: Timestamp::from(issued_at),
            expires_at: Timestamp::from(issued_at + Duration::seconds(lifetime)),
            action,
        };
        // The same checks the stick makes, so a command it would refuse is never sent.
        command
            .check(&id, Timestamp::from(now))
            .map_err(|refusal| CommandError::BadRequest(refusal.to_string()))?;
        if limited {
            self.command_rate_limit(&sender.id, now)?;
        }
        let open = self.store.pending_commands(organization, &id, now)?;
        // The Hub's own site lists take no place from what people send.
        let waiting = open
            .iter()
            .filter(|c| !is_list(&c.signed.command.action))
            .count();
        if waiting >= MAX_OPEN_PER_STICK {
            return Err(CommandError::TooManyOpen);
        }
        let signed = sign_for_delivery(&token, command);
        let stored = StoredCommand {
            signed,
            sent_by_user_id: sender.id.clone(),
            sent_by_email: sender.email.clone(),
            state: CommandState::Queued,
            refusal: None,
            created_at: now,
            delivered_at: None,
            finished_at: None,
            batch: batch.map(|b| b.id.clone()),
            batch_size: batch.map_or(0, |b| b.size),
        };
        self.store.queue_command(organization, stored.clone())?;
        self.views_changed(organization);
        // Old history goes when a new command comes, so no job has to run for it.
        // The command is queued by now, so a failed clean-up must not report it as not sent.
        if let Err(error) = self
            .store
            .delete_commands_before(organization, now - Duration::days(HISTORY_DAYS))
        {
            tracing::error!("old commands were not removed: {error}");
        }
        Ok(view(&stored, now))
    }

    /// The newest commands of a stick of the organization, or `None` for an id that is not one.
    pub fn commands_of_stick(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<Vec<CommandView>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        let now = (self.clock)();
        let stored = self.store.commands_of(organization, &id, HISTORY_LIMIT)?;
        Ok(Some(stored.iter().map(|c| view(c, now)).collect()))
    }

    /// One command of the organization.
    pub fn command_of(
        &self,
        organization: &str,
        command: &str,
    ) -> Result<Option<CommandView>, StoreError> {
        let now = (self.clock)();
        Ok(self
            .store
            .command(organization, command)?
            .map(|c| view(&c, now)))
    }

    /// What the reply to a stick's heartbeat carries: its open commands, signed. The ones not sent
    /// before are marked as delivered.
    pub(crate) fn commands_for_reply(
        &self,
        organization: &str,
        stick: &StickId,
        features: Features,
        reported_added: Option<&str>,
    ) -> Result<Vec<SignedCommand>, StoreError> {
        let now = (self.clock)();
        let mut open = self.store.pending_commands(organization, stick, now)?;
        // An older agent would discard the whole reply if it contained an unknown action. A command it
        // cannot run is closed as failed, so the sender sees it and it stops using up a place.
        for command in open
            .iter()
            .filter(|c| !features.allow(&c.signed.command.action))
        {
            let ack = CommandAck {
                command_id: command.id().to_owned(),
                result: AckResult::Failed,
                refusal: None,
            };
            self.store
                .record_command_ack(organization, stick, &ack, now)?;
        }
        open.retain(|command| features.allow(&command.signed.command.action));
        // A list that was replaced stays open until it expires; sending it would bring back sites
        // that were taken away. So only the list the stick should have now goes out, once.
        if open.iter().any(|c| is_list(&c.signed.command.action)) {
            // Not knowing a list holds back only that list, never the other commands.
            let sites = self.expected_sites(organization, stick);
            // A reset queued earlier waits too, when the added list has changed since. One read of
            // the added list serves both, so a reply never pairs an old list with a newer reset.
            let waits = sites.as_ref().map_or(true, |sites| {
                !crate::sites::reports_added(sites, reported_added)
            });
            let added = sites.map(|sites| Action::SetAllowedSites { sites });
            let firewall = self
                .expected_firewall(organization, stick)
                .map(|wanted| (!(wanted == Action::ResetAllowedSites && waits)).then_some(wanted))
                .transpose();
            let current: Vec<String> = [Some(added), firewall]
                .into_iter()
                .flatten()
                .filter_map(|wanted| {
                    wanted
                        .inspect_err(|error| {
                            tracing::error!("the allowed sites were not read: {error}");
                        })
                        .ok()
                })
                .filter_map(|wanted| {
                    open.iter()
                        .rfind(|c| c.signed.command.action == wanted)
                        .map(|c| c.id().to_owned())
                })
                .collect();
            open.retain(|c| {
                !is_list(&c.signed.command.action) || current.iter().any(|id| id == c.id())
            });
        }
        let fresh: Vec<String> = open
            .iter()
            .filter(|c| c.state == CommandState::Queued)
            .map(|c| c.id().to_owned())
            .collect();
        if !fresh.is_empty() {
            self.store
                .mark_commands_delivered(organization, &fresh, now)?;
        }
        let mut signed: Vec<SignedCommand> = open.into_iter().map(|c| c.signed).collect();
        // Not kept with the others: it is made again from the hole when the stick asks next.
        if features.lists(capability::RESEND) {
            match self.resend_for_reply(organization, stick, now) {
                Ok(resend) => signed.extend(resend),
                Err(error) => tracing::error!("no resend was asked for: {error}"),
            }
        }
        Ok(signed)
    }

    /// Closes the command an ack event names. An ack the Hub cannot place is dropped, never an
    /// error: the event itself is already kept and the stick must not send it again.
    pub(crate) fn apply_ack(
        &self,
        organization: &str,
        stick: &StickId,
        event: &Event,
        received_at: OffsetDateTime,
    ) {
        let Ok(ack) = serde_json::from_value::<CommandAck>(event.payload.clone()) else {
            return;
        };
        // A failure here is not the stick's problem either; the command then simply expires.
        let settled_now = self
            .store
            .record_command_ack(organization, stick, &ack, received_at);
        if matches!(settled_now, Ok(true))
            && let Ok(Some(command)) = self.store.command(organization, &ack.command_id)
            // One change reaches every stick of a contest, and a failing one gets it again and
            // again: lines for what the Hub sent by itself would push the line saying who changed
            // what off the page. The stick's state and command history show how it went.
            && !command.sent_by_user_id.is_empty()
        {
            let what = format!(
                "the {} command to {}: {}",
                action_type(&command.signed.command.action).replace('_', " "),
                self.stick_name(organization, stick.as_str()),
                settled(&ack).0.as_str(),
            );
            // The batch and the result travel with the line, so a batch can be read as a whole.
            let batch = command.batch.as_ref().map(|id| BatchRef {
                id: id.clone(),
                size: command.batch_size,
            });
            self.note_marked(
                organization,
                "",
                what,
                Some(stick.as_str()),
                Mark {
                    batch: batch.as_ref(),
                    result: Some(settled(&ack).0.as_str()),
                },
            );
        }
    }

    pub(crate) fn command_rate_limit(
        &self,
        user: &str,
        now: OffsetDateTime,
    ) -> Result<(), CommandError> {
        self.rate_limiter("command", MAX_PER_MINUTE, 60)
            .check(user, now, CommandError::RateLimited)
    }
}

/// Session commands are signed with the receiving heartbeat's key at delivery.
pub(crate) fn sign_for_delivery(token: &ck_protocol::Token, command: Command) -> SignedCommand {
    if token.expose().is_empty() {
        SignedCommand {
            command,
            signature: String::new(),
            tagged_signature: None,
        }
    } else {
        ck_crypto::sign_command(token, command)
    }
}

/// 32 hex digits from a fresh random secret: only characters a command id may hold.
pub(crate) fn new_command_id() -> String {
    let secret = ck_crypto::generate_stick_token();
    ck_crypto::sha256_hex(secret.expose().as_bytes())[..32].to_owned()
}

/// How an ack settles a command: the state it moves to, and the reason when it was refused.
#[must_use]
pub fn settled(ack: &CommandAck) -> (CommandState, Option<Refusal>) {
    match ack.result {
        AckResult::Ok => (CommandState::Done, None),
        AckResult::Refused => (CommandState::Refused, ack.refusal),
        AckResult::Failed => (CommandState::Failed, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_id_is_one_a_stick_accepts() {
        let id = new_command_id();
        assert_eq!(id.len(), 32);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(id, new_command_id());
    }

    #[test]
    fn states_round_trip_through_their_names() {
        for state in [
            CommandState::Queued,
            CommandState::Delivered,
            CommandState::Done,
            CommandState::Refused,
            CommandState::Failed,
        ] {
            assert_eq!(CommandState::parse(state.as_str()), Some(state));
        }
        assert_eq!(CommandState::parse("expired"), None);
    }

    #[test]
    fn an_ack_settles_a_command() {
        let refused = CommandAck {
            command_id: "x".to_owned(),
            result: AckResult::Refused,
            refusal: Some(Refusal::Expired),
        };
        assert_eq!(
            settled(&refused),
            (CommandState::Refused, Some(Refusal::Expired))
        );
        let ok = CommandAck {
            command_id: "x".to_owned(),
            result: AckResult::Ok,
            refusal: None,
        };
        assert_eq!(settled(&ok), (CommandState::Done, None));
    }
}
