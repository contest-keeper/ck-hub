//! Contests of an organization (e.g. RCPC): the profile their sticks start from and the judge
//! rounds they follow. The Hub keeps and shows them; Keeper Forge reads the profile when it writes
//! a stick.

use crate::hub::Hub;
use crate::store::{Contest, Round, StoreError};

const MAX_NAME_LENGTH: usize = 200;
const MAX_ROUNDS: usize = 50;

#[derive(Debug, PartialEq, Eq)]
pub enum ContestError {
    /// Something in the request is wrong. Nothing was kept.
    Invalid(String),
    Unavailable,
}

fn unavailable(error: &StoreError) -> ContestError {
    tracing::error!("{error}");
    ContestError::Unavailable
}

impl Hub {
    pub fn put_contest(
        &self,
        organization: &str,
        name: &str,
        default_profile_id: Option<String>,
        rounds: Vec<Round>,
    ) -> Result<(), ContestError> {
        // The name is what a stick's `contest` text is compared with, so it is kept exactly as sent.
        if name.trim().is_empty()
            || name.trim() != name
            || name.chars().count() > MAX_NAME_LENGTH
            || name.chars().any(char::is_control)
        {
            return Err(ContestError::Invalid(format!(
                "a contest name is 1 to {MAX_NAME_LENGTH} characters of plain text without spaces around it"
            )));
        }
        // Each round starts a poll of a judge, so the list is bounded and has no repeats.
        let mut unique = rounds.clone();
        unique.sort_by_key(|r| (r.judge.key(), r.round_id));
        unique.dedup();
        if rounds.len() > MAX_ROUNDS || unique.len() != rounds.len() {
            return Err(ContestError::Invalid(format!(
                "a contest has at most {MAX_ROUNDS} rounds, each once"
            )));
        }
        if let Some(id) = &default_profile_id
            && self
                .store
                .profile(organization, id)
                .map_err(|e| unavailable(&e))?
                .is_none()
        {
            return Err(ContestError::Invalid("there is no such profile".to_owned()));
        }
        let contest = Contest {
            name: name.to_owned(),
            default_profile_id,
            rounds,
        };
        self.store
            .put_contest(organization, &contest)
            .map_err(|e| unavailable(&e))?;
        self.follow_rounds(organization)
    }

    /// Makes the watchers follow exactly the rounds the organization's contests list.
    fn follow_rounds(&self, organization: &str) -> Result<(), ContestError> {
        if let Some(watchers) = &self.watchers {
            watchers.sync(organization).map_err(|e| unavailable(&e))?;
        }
        Ok(())
    }

    pub fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError> {
        self.store.contests(organization)
    }

    pub fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError> {
        let deleted = self.store.delete_contest(organization, name)?;
        if let Some(watchers) = &self.watchers {
            watchers.sync(organization)?;
        }
        Ok(deleted)
    }
}
