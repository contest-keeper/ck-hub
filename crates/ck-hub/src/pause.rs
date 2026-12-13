//! Approved pauses (W5c 5c.2). An organiser starts a pause for a stick, or for every stick of a
//! contest, and ends it early with a resume. The span is kept as approved, and the alerts and
//! flags that fall inside it are shown as approved: nothing is deleted. Only the organiser's action
//! makes a span; what a stick reports about a pause never does, because a changed OS could lie.
//!
//! The span is kept even when the stick cannot be told (it is off, or too old to know the
//! command): a power cut or a bathroom break is approved by the organiser, not by the lock.

use ck_protocol::command::MAX_LIFETIME_S;
use ck_protocol::{Action, Command, StickId, Timestamp};
use time::{Duration, OffsetDateTime};

use crate::accounts::Account;
use crate::activity::{BatchRef, Mark};
use crate::commands::{CommandError, CommandView, MIN_LIFETIME_SECONDS, new_command_id};
use crate::hub::Hub;
use crate::store::{ApprovedPause, StoreError};

/// How far back the pauses read for the page and the report are kept in view: a contest does not
/// last longer than the retention anyway, so everything is read.
const ALL: OffsetDateTime = OffsetDateTime::UNIX_EPOCH;

/// What the organiser gets back for one stick.
#[derive(Debug, serde::Serialize)]
pub struct PauseOutcome {
    pub stick_id: StickId,
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
    /// The command to the stick, when it could be sent.
    pub command: Option<CommandView>,
    /// Why the stick was not told. The span is approved anyway.
    pub not_sent: Option<String>,
}

/// One result per stick of a contest pause: its outcome, or the stick and why it failed.
pub type ContestPause = Vec<Result<PauseOutcome, (StickId, String)>>;

#[derive(Debug, thiserror::Error)]
pub enum PauseError {
    #[error("The stick was not found.")]
    NotFound,
    #[error("{0}")]
    BadRequest(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<CommandError> for PauseError {
    fn from(error: CommandError) -> Self {
        match error {
            CommandError::NotFound => Self::NotFound,
            CommandError::Store(error) => Self::Store(error),
            other => Self::BadRequest(other.to_string()),
        }
    }
}

/// The approved spans of one stick, as `(from, end)` pairs.
#[must_use]
pub(crate) fn spans_of(
    pauses: &[ApprovedPause],
    stick: &StickId,
) -> Vec<(OffsetDateTime, OffsetDateTime)> {
    pauses
        .iter()
        .filter(|pause| pause.stick_id == *stick)
        .map(|pause| (pause.from, pause.end()))
        .collect()
}

impl Hub {
    /// Approves a pause of `minutes` for `stick` from now and tells the stick to lock.
    ///
    /// # Errors
    /// [`PauseError::NotFound`] for a stick that is not the organization's,
    /// [`PauseError::BadRequest`] for minutes or a reason the stick would refuse, or when the stick
    /// is paused already, [`PauseError::Store`] when the span cannot be kept.
    pub fn start_pause(
        &self,
        organization: &str,
        sender: &Account,
        stick: &str,
        minutes: u16,
        reason: Option<String>,
    ) -> Result<PauseOutcome, PauseError> {
        self.pause_stick(organization, sender, stick, minutes, reason, true, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn pause_stick(
        &self,
        organization: &str,
        sender: &Account,
        stick: &str,
        minutes: u16,
        reason: Option<String>,
        limited: bool,
        batch: Option<&BatchRef>,
    ) -> Result<PauseOutcome, PauseError> {
        let id = StickId::parse(stick).map_err(|_| PauseError::NotFound)?;
        if !self
            .stick_entries(organization)?
            .iter()
            .any(|entry| entry.stick_id == id && entry.deleted_at.is_none())
        {
            return Err(PauseError::NotFound);
        }
        let now = (self.clock)();
        let from = now.replace_nanosecond(0).unwrap_or(now);
        let until = from + Duration::minutes(i64::from(minutes));
        let action = Action::Pause {
            minutes,
            reason: reason.clone(),
        };
        // The command's own lifetime, which the stick caps: a pause of two hours is one command of
        // an hour, so the approval's length is not what is checked.
        let lifetime = i64::from(minutes)
            .saturating_mul(60)
            .clamp(MIN_LIFETIME_SECONDS, MAX_LIFETIME_S);
        // The checks the stick makes, before anything is kept: a pause it would refuse is not
        // approved either.
        Command {
            id: new_command_id(),
            stick_id: id.clone(),
            issued_at: Timestamp::from(from),
            expires_at: Timestamp::from(from + Duration::seconds(lifetime)),
            action: action.clone(),
        }
        .check(&id, Timestamp::from(now))
        .map_err(|refusal| PauseError::BadRequest(refusal.to_string()))?;
        if self
            .store
            .pauses(organization, now)?
            .iter()
            .any(|pause| pause.stick_id == id && pause.covers(now))
        {
            return Err(PauseError::BadRequest(
                "This stick is paused already. End that pause first.".to_owned(),
            ));
        }
        let pause = ApprovedPause {
            stick_id: id.clone(),
            from,
            until,
            ended_at: None,
            reason,
            by_email: sender.email.clone(),
        };
        if !self.store.add_pause(organization, &pause)? {
            return Err(PauseError::BadRequest(
                "This stick is paused already. End that pause first.".to_owned(),
            ));
        }
        // Kept first: a stick that cannot be told is still paused as far as the Hub is concerned.
        // The command dies with the pause, so a stick that wakes up late is not locked after it.
        let sent = self.queue_command_for(
            organization,
            sender,
            stick,
            action,
            Some(lifetime),
            limited,
            batch,
        );
        self.note_marked(
            organization,
            &sender.email,
            format!(
                "approved a pause of {minutes} minutes for {}",
                self.stick_name(organization, stick)
            ),
            Some(stick),
            Mark {
                batch,
                result: None,
            },
        );
        Ok(match sent {
            Ok(command) => PauseOutcome {
                stick_id: id,
                from,
                until,
                command: Some(command),
                not_sent: None,
            },
            Err(error) => PauseOutcome {
                stick_id: id,
                from,
                until,
                command: None,
                not_sent: Some(error.to_string()),
            },
        })
    }

    /// Approves a pause for every active stick of the contest `contest` of the organization.
    /// Sticks that fail (one that is paused already, say) are listed with their error, the others
    /// go on.
    ///
    /// # Errors
    /// [`PauseError::Store`] when the sticks cannot be read.
    pub fn start_contest_pause(
        &self,
        organization: &str,
        sender: &Account,
        contest: &str,
        minutes: u16,
        reason: Option<&str>,
    ) -> Result<ContestPause, PauseError> {
        let sticks: Vec<_> = self
            .stick_entries(organization)?
            .into_iter()
            .filter(|stick| {
                stick.contest == contest
                    && stick.activated()
                    && stick.retired_at.is_none()
                    && stick.archived_at.is_none()
                    && stick.deleted_at.is_none()
            })
            .collect();
        let batch = BatchRef::of(sticks.len());
        // One organiser action is one send against the rate limit, as with a message to many.
        Ok(sticks
            .into_iter()
            .map(|stick| {
                self.pause_stick(
                    organization,
                    sender,
                    stick.stick_id.as_str(),
                    minutes,
                    reason.map(str::to_owned),
                    false,
                    batch.as_ref(),
                )
                .map_err(|error| (stick.stick_id.clone(), error.to_string()))
            })
            .collect())
    }

    /// Ends the pause of `stick` now and tells the stick to unlock.
    ///
    /// # Errors
    /// [`PauseError::NotFound`] for a stick that is not the organization's,
    /// [`PauseError::BadRequest`] when it is not paused.
    pub fn end_pause(
        &self,
        organization: &str,
        sender: &Account,
        stick: &str,
    ) -> Result<PauseOutcome, PauseError> {
        let id = StickId::parse(stick).map_err(|_| PauseError::NotFound)?;
        if !self
            .stick_entries(organization)?
            .iter()
            .any(|entry| entry.stick_id == id && entry.deleted_at.is_none())
        {
            return Err(PauseError::NotFound);
        }
        let now = (self.clock)();
        let Some(pause) = self
            .store
            .pauses(organization, now)?
            .into_iter()
            .find(|pause| pause.stick_id == id && pause.covers(now))
        else {
            return Err(PauseError::BadRequest(
                "This stick is not paused.".to_owned(),
            ));
        };
        self.store.end_pause(organization, &id, now)?;
        let sent = self.send_command(organization, sender, stick, Action::Resume, None);
        self.note(
            organization,
            &sender.email,
            format!(
                "ended the pause of {}",
                self.stick_name(organization, stick)
            ),
            Some(stick),
        );
        Ok(match sent {
            Ok(command) => PauseOutcome {
                stick_id: id,
                from: pause.from,
                until: now,
                command: Some(command),
                not_sent: None,
            },
            Err(error) => PauseOutcome {
                stick_id: id,
                from: pause.from,
                until: now,
                command: None,
                not_sent: Some(error.to_string()),
            },
        })
    }

    /// Every approved pause of the organization, newest first.
    pub(crate) fn all_pauses(&self, organization: &str) -> Result<Vec<ApprovedPause>, StoreError> {
        self.store.pauses(organization, ALL)
    }

    /// The pauses of one stick that end now or later, or ended recently enough to matter.
    pub(crate) fn pauses_of_stick(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Vec<(OffsetDateTime, OffsetDateTime)> {
        match self.store.pauses(organization, ALL) {
            Ok(all) => spans_of(&all, stick),
            Err(error) => {
                tracing::warn!("the approved pauses could not be read: {error}");
                Vec::new()
            }
        }
    }
}
