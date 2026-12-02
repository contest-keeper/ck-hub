//! The activity log of an organization: what the Hub saw happen, and who did it.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::commands::new_command_id;
use crate::hub::Hub;
use crate::store::StoreError;

/// How long an entry is kept.
pub const ACTIVITY_DAYS: i64 = 30;

/// How many entries the page is given.
const LIST_LIMIT: u32 = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The address of the person, or empty for the Hub itself.
    pub actor: String,
    pub what: String,
    pub stick_id: Option<String>,
}

impl Hub {
    /// Writes an entry. A failure is only logged: the thing it describes has already happened.
    pub(crate) fn note(&self, organization: &str, actor: &str, what: String, stick: Option<&str>) {
        if let Err(error) = self.try_note(organization, actor, what, stick, (self.clock)()) {
            tracing::error!("an activity entry was not kept: {error}");
        }
    }

    fn try_note(
        &self,
        organization: &str,
        actor: &str,
        what: String,
        stick: Option<&str>,
        at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let entry = Activity {
            id: new_command_id(),
            at,
            actor: actor.to_owned(),
            what,
            stick_id: stick.map(str::to_owned),
        };
        self.store.add_activity(organization, entry)
    }

    /// The newest entries of the organization that are not too old, newest first.
    pub(crate) fn activity(&self, organization: &str) -> Result<Vec<Activity>, StoreError> {
        let oldest = (self.clock)() - Duration::days(ACTIVITY_DAYS);
        let mut entries = self.store.activity_of(organization, LIST_LIMIT)?;
        entries.retain(|entry| entry.at >= oldest);
        Ok(entries)
    }

    /// Removes every entry. One new entry says who did, so the log cannot be emptied unnoticed.
    pub(crate) fn clear_activity(&self, organization: &str, actor: &str) -> Result<(), StoreError> {
        // The entry is kept first, so a failed write leaves the log intact. It is stamped at the
        // cutoff, which the delete keeps, so the delete does not take it too.
        let cutoff = (self.clock)() + Duration::milliseconds(1);
        let what = "deleted the activity log".to_owned();
        self.try_note(organization, actor, what, None, cutoff)?;
        self.store.delete_activity_before(organization, cutoff)?;
        Ok(())
    }

    /// Removes the entries older than [`ACTIVITY_DAYS`] in every organization.
    ///
    /// # Errors
    /// [`StoreError`] when the organizations or their entries cannot be read or removed.
    pub fn purge_activity(&self) -> Result<(), StoreError> {
        let oldest = (self.clock)() - Duration::days(ACTIVITY_DAYS);
        for organization in self.store.organizations()? {
            self.store
                .delete_activity_before(&organization.id, oldest)?;
        }
        Ok(())
    }
}
