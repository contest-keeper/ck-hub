//! The activity log of an organization: what the Hub saw happen, and who did it.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::commands::new_command_id;
use crate::hub::Hub;
use crate::store::StoreError;

/// How long an entry is kept.
pub const ACTIVITY_DAYS: i64 = 30;

/// How many entries the bell is given, and the most the History page may ask for. A batch writes an
/// entry per stick and per result, so the page needs far more than the bell, which polls.
pub const LIST_LIMIT: u32 = 100;
pub const LIST_LIMIT_MAX: u32 = 1000;

/// An action run on several sticks at once: its entries and its commands share the id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRef {
    pub id: String,
    pub size: u32,
}

impl BatchRef {
    /// A new batch of `sticks` sticks, or `None` for one stick, which is not a batch.
    #[must_use]
    pub fn of(sticks: usize) -> Option<Self> {
        (sticks > 1).then(|| Self {
            id: new_command_id(),
            size: u32::try_from(sticks).unwrap_or(u32::MAX),
        })
    }
}

/// What an entry says besides the text: the batch it belongs to and how it went.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Mark<'a> {
    pub batch: Option<&'a BatchRef>,
    pub result: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The address of the person, or empty for the Hub itself.
    pub actor: String,
    pub what: String,
    pub stick_id: Option<String>,
    /// The batch the entry belongs to. Entries kept before batches have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    /// How many sticks that batch had; 0 outside a batch.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub batch_size: u32,
    /// How it went: `queued`, `skipped`, `done`, `failed`, `refused`; none for a plain change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

// serde's skip_serializing_if hands over a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Hub {
    /// Writes an entry. A failure is only logged: the thing it describes has already happened.
    pub(crate) fn note(&self, organization: &str, actor: &str, what: String, stick: Option<&str>) {
        self.note_marked(organization, actor, what, stick, Mark::default());
    }

    /// [`note`](Self::note) for an entry of a batch or with a result.
    pub(crate) fn note_marked(
        &self,
        organization: &str,
        actor: &str,
        what: String,
        stick: Option<&str>,
        mark: Mark<'_>,
    ) {
        if let Err(error) =
            self.try_note_marked(organization, actor, what, stick, (self.clock)(), mark)
        {
            tracing::error!("an activity entry was not kept: {error}");
        }
    }

    /// [`note`](Self::note) for a read of contestant data: the same person opening the same thing
    /// again within ten minutes is one entry, because a page's thumbnails reload on every draw.
    /// shortcut: the repeat window lives in the rate limiter's memory, so a restart or a flood of
    /// other keys can drop or repeat an entry; keep a per-actor marker in the store if that matters.
    pub(crate) fn note_access(
        &self,
        organization: &str,
        actor: &str,
        what: String,
        stick: Option<&str>,
    ) {
        let now = (self.clock)();
        let key = format!(
            "access:{organization}:{actor}:{}:{what}",
            stick.unwrap_or_default()
        );
        if self.accounts.limiter.take(&key, now, 1, 600) {
            self.note(organization, actor, what, stick);
        }
    }

    pub(crate) fn try_note(
        &self,
        organization: &str,
        actor: &str,
        what: String,
        stick: Option<&str>,
        at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.try_note_marked(organization, actor, what, stick, at, Mark::default())
    }

    pub(crate) fn try_note_marked(
        &self,
        organization: &str,
        actor: &str,
        what: String,
        stick: Option<&str>,
        at: OffsetDateTime,
        mark: Mark<'_>,
    ) -> Result<(), StoreError> {
        let entry = Activity {
            id: new_command_id(),
            at,
            actor: actor.to_owned(),
            what,
            stick_id: stick.map(str::to_owned),
            batch: mark.batch.map(|b| b.id.clone()),
            batch_size: mark.batch.map_or(0, |b| b.size),
            result: mark.result.map(str::to_owned),
        };
        // Organizer actions are logged here, and each changes what the sticks show.
        let logged = self.store.add_activity(organization, entry);
        self.views_changed(organization);
        logged
    }

    /// The newest entries of the organization that are not too old, newest first.
    pub(crate) fn activity(
        &self,
        organization: &str,
        limit: u32,
    ) -> Result<Vec<Activity>, StoreError> {
        let oldest = (self.clock)() - Duration::days(ACTIVITY_DAYS);
        // Clamped here, not in the route: the store reads as many as it is told to.
        let mut entries = self
            .store
            .activity_of(organization, limit.clamp(1, LIST_LIMIT_MAX))?;
        entries.retain(|entry| entry.at >= oldest);
        Ok(entries)
    }

    /// Removes the entries older than [`ACTIVITY_DAYS`] in every organization.
    ///
    /// # Errors
    /// [`StoreError`] when the organizations or their entries cannot be read or removed.
    pub fn purge_activity(&self) -> Result<(), StoreError> {
        let oldest = (self.clock)() - Duration::days(ACTIVITY_DAYS);
        for organization in self.store.organizations()? {
            crate::retention::pace();
            self.store
                .delete_activity_before(&organization.id, oldest)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_kept_before_batches_still_loads() {
        let old = r#"{"id":"a","at":"2026-11-01T10:00:00Z","actor":"x@example.org","what":"locked","stick_id":"s1"}"#;
        let entry: Activity = serde_json::from_str(old).expect("loads");
        assert_eq!(
            (entry.batch, entry.batch_size, entry.result),
            (None, 0, None)
        );
        // Nothing new is written for an entry outside a batch, so older readers see the same shape.
        let text = serde_json::to_string(&serde_json::from_str::<Activity>(old).unwrap()).unwrap();
        assert!(!text.contains("batch") && !text.contains("result"));
    }

    #[test]
    fn one_stick_is_not_a_batch() {
        assert!(BatchRef::of(1).is_none());
        assert_eq!(BatchRef::of(3).map(|b| b.size), Some(3));
    }
}
