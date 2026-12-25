//! Retention (W7 7.2): how long an organization's data is kept after its contest, and the job that
//! deletes what is past that. The job only counts what it deletes: a deletion record never holds
//! content.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use ck_protocol::StickId;
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::hub::Hub;
use crate::store::{Contest, StoreError};

pub const DEFAULT_DAYS: u16 = 90;
pub const MIN_DAYS: u16 = 30;
pub const MAX_DAYS: u16 = 365;
const MAX_HOLDS: usize = 100;
const MAX_HOLD_CHARS: usize = 200;
/// The most documents one organization loses in one run, so a wrong setting or a first run on a
/// large store is spread over several hours instead of happening at once.
pub const RUN_LIMIT: usize = 5000;

/// The pause, in milliseconds, between the sticks and organizations of the hourly clean-up. Zero
/// (no pause) until the Hub's `main` sets it, so tests and tools run at full speed.
static PAUSE_MS: AtomicU64 = AtomicU64::new(0);

/// Sets the pause [`pace`] takes. The clean-up runs about eleven queries per stick; unpaced it
/// spent a few thousand request units in seconds and the database answered 429.
pub fn set_cleanup_pause(pause: std::time::Duration) {
    PAUSE_MS.store(
        u64::try_from(pause.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

/// Waits between two units of clean-up work, so the queries spread over time instead of bursting.
pub(crate) fn pace() {
    let ms = PAUSE_MS.load(Ordering::Relaxed);
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// Documents deleted, by kind.
pub type Counts = BTreeMap<String, u64>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionSettings {
    /// Days after the contest's end that its data is kept.
    pub days: u16,
    /// Contests whose data is kept for ever (a dispute) until the hold is lifted.
    pub holds: Vec<String>,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            days: DEFAULT_DAYS,
            holds: Vec::new(),
        }
    }
}

/// What one run deleted. Counts only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionRecord {
    pub at: OffsetDateTime,
    pub days: u16,
    pub counts: Counts,
}

#[derive(Debug)]
pub enum RetentionError {
    /// Something in the request is wrong. Nothing was kept.
    Invalid(String),
    Store(StoreError),
}

impl From<StoreError> for RetentionError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

fn add(total: &mut Counts, more: &Counts) {
    for (kind, count) in more {
        *total.entry(kind.clone()).or_insert(0) += count;
    }
}

fn sum(counts: &Counts) -> usize {
    usize::try_from(counts.values().sum::<u64>()).unwrap_or(usize::MAX)
}

impl Hub {
    /// Saves the setting. Both fields are always sent, so a change of `days` never lifts a hold by
    /// leaving it out.
    ///
    /// # Errors
    /// [`RetentionError::Invalid`] when `days` is outside 30 to 365 or a hold is not a contest name.
    pub fn set_retention(
        &self,
        organization: &str,
        days: u16,
        mut holds: Vec<String>,
    ) -> Result<(), RetentionError> {
        if !(MIN_DAYS..=MAX_DAYS).contains(&days) {
            return Err(RetentionError::Invalid(format!(
                "retention is {MIN_DAYS} to {MAX_DAYS} days"
            )));
        }
        holds.sort();
        holds.dedup();
        if holds.len() > MAX_HOLDS
            || holds
                .iter()
                .any(|h| h.is_empty() || h.chars().count() > MAX_HOLD_CHARS)
        {
            return Err(RetentionError::Invalid(
                "a hold is a contest name, and there are at most 100".to_owned(),
            ));
        }
        self.store
            .put_retention(organization, &RetentionSettings { days, holds })?;
        Ok(())
    }

    /// The setting and the newest deletion records.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    pub fn retention_of(
        &self,
        organization: &str,
    ) -> Result<(RetentionSettings, Vec<DeletionRecord>), StoreError> {
        Ok((
            self.store.retention(organization)?,
            self.store.deletion_records(organization, 30)?,
        ))
    }

    /// Where data of this contest name stops being kept: documents older than the answer may go.
    /// `None` keeps everything of it. A held contest is kept; so is one whose last round has no
    /// known end (the judges' answers are asked for, and may not be in yet), because deleting on a
    /// guess cannot be undone. A stick with no contest, or one that names a contest that no longer
    /// exists, or a contest with no round (nothing says when it ends), is kept by the age of each
    /// document alone.
    fn keep_back(
        &self,
        settings: &RetentionSettings,
        contests: &[Contest],
        cutoff: OffsetDateTime,
        name: &str,
    ) -> Option<OffsetDateTime> {
        if settings.holds.iter().any(|hold| hold == name) {
            return None;
        }
        match contests.iter().find(|contest| contest.name == name) {
            Some(contest) if !contest.rounds.is_empty() => self
                .contest_ends_at(contest)
                .filter(|end| *end < cutoff)
                .map(|_| cutoff),
            _ => Some(cutoff),
        }
    }

    /// The oldest moment stick data may be deleted from. Events, boots and recordings belong to a
    /// stick, not to a contest, and a stick can move to another contest, so the contests that must
    /// be kept (held, or not known to be over for `days`) set a floor at the start of their
    /// rounds. `None` when a kept contest has no known start: no stick data is deleted then.
    fn stick_floor(
        &self,
        settings: &RetentionSettings,
        contests: &[Contest],
        cutoff: OffsetDateTime,
    ) -> Option<OffsetDateTime> {
        let mut floor = cutoff;
        for contest in contests {
            if self
                .keep_back(settings, contests, cutoff, &contest.name)
                .is_some()
            {
                continue;
            }
            if contest.rounds.is_empty() {
                return None;
            }
            for round in &contest.rounds {
                floor = floor.min(
                    self.known_round_of(round.judge, round.round_id)
                        .or_else(|| contest.window())?
                        .start,
                );
            }
        }
        Some(floor)
    }

    /// Deletes what is past the retention of every organization: what its sticks recorded, their
    /// recordings and the judge data of its contests. Returns how many documents went. A failing
    /// organization is logged and does not hold up the rest.
    ///
    /// # Errors
    /// [`StoreError`] when the organizations cannot be read.
    pub fn run_retention(&self) -> Result<usize, StoreError> {
        let mut total = 0;
        for organization in self.store.organizations()? {
            pace();
            match self.retain(&organization.id) {
                Ok(done) => total += done,
                Err(error) => {
                    tracing::error!("the retention run of an organization failed: {error}");
                }
            }
        }
        Ok(total)
    }

    /// A failure part-way still writes the record of what already went.
    fn retain(&self, organization: &str) -> Result<usize, StoreError> {
        let now = (self.clock)();
        let settings = self.store.retention(organization)?;
        let mut counts = Counts::new();
        let swept = self.sweep(organization, &settings, now, &mut counts);
        let deleted = sum(&counts);
        if deleted > 0 {
            self.store.add_deletion_record(
                organization,
                &DeletionRecord {
                    at: now,
                    days: settings.days,
                    counts,
                },
            )?;
        }
        swept?;
        Ok(deleted)
    }

    fn sweep(
        &self,
        organization: &str,
        settings: &RetentionSettings,
        now: OffsetDateTime,
        counts: &mut Counts,
    ) -> Result<(), StoreError> {
        let cutoff = now - Duration::days(i64::from(settings.days));
        let contests = self.store.contests(organization)?;
        // Slow when a judge is, which is fine on this thread: it fills the ends the check below needs.
        self.warm_rounds(&contests);
        let mut warned = false;
        for stick in self.stick_entries(organization)? {
            let left = RUN_LIMIT.saturating_sub(sum(counts));
            if left == 0 {
                break;
            }
            // Read again for each stick: a run takes minutes, and a hold set meanwhile must keep the evidence.
            // A shorter period waits for the next run, as its owner is told.
            let settings = &self.store.retention(organization)?;
            let cutoff = cutoff.min(now - Duration::days(i64::from(settings.days)));
            let floor = self.stick_floor(settings, &contests, cutoff);
            if floor.is_none() && !warned {
                warned = true;
                tracing::warn!(
                    "retention keeps the stick data of an organization: a kept contest has no known start"
                );
            }
            let Some(before) = self
                .keep_back(settings, &contests, cutoff, &stick.contest)
                .zip(floor)
                .map(|(before, floor)| before.min(floor))
            else {
                pace();
                continue;
            };
            let removed =
                self.store
                    .delete_stick_data_before(organization, &stick.stick_id, before, left);
            // Forget first: the pause must not keep a cached count at the cap, even after an error.
            let events_removed = removed
                .as_ref()
                .map_or(true, |counts| counts.values().any(|n| *n > 0));
            let forgot = self.forget_event_total(organization, &stick.stick_id, events_removed);
            pace();
            add(counts, &removed?);
            forgot?;
            let recordings = self.delete_old_recordings(
                organization,
                &stick.stick_id,
                before,
                RUN_LIMIT.saturating_sub(sum(counts)),
            );
            if recordings > 0 {
                *counts.entry("recordings".to_owned()).or_insert(0) += recordings;
            }
        }
        for (judge, round_id) in self.store.judge_rounds(organization)? {
            let settings = &self.store.retention(organization)?;
            let cutoff = cutoff.min(now - Duration::days(i64::from(settings.days)));
            let left = RUN_LIMIT.saturating_sub(sum(counts));
            // Every Hub contest that lists this round must allow the deletion: one hold or unknown
            // end keeps it. A round no contest lists is aged alone.
            let before = contests
                .iter()
                .filter(|contest| {
                    contest
                        .rounds
                        .iter()
                        .any(|round| round.judge == judge && round.round_id == round_id)
                })
                .try_fold(cutoff, |_, contest| {
                    self.keep_back(settings, &contests, cutoff, &contest.name)
                });
            let Some(before) = before.filter(|_| left > 0) else {
                continue;
            };
            pace();
            add(
                counts,
                &self.store.delete_judge_data_before(
                    organization,
                    judge,
                    round_id,
                    before,
                    left,
                )?,
            );
        }
        Ok(())
    }

    /// Removes the stick's recordings made before `before`, the file first and then the row.
    fn delete_old_recordings(
        &self,
        organization: &str,
        stick: &StickId,
        before: OffsetDateTime,
        limit: usize,
    ) -> u64 {
        let Some((blobs, _)) = self.recordings.as_ref() else {
            return 0;
        };
        let Ok(found) = self.store.recordings_of(organization, stick, u32::MAX) else {
            return 0;
        };
        let mut deleted = 0;
        for recording in found
            .into_iter()
            .filter(|r| r.created_at < before)
            .take(limit / 2)
        // a recording is two documents
        {
            if blobs.delete(&recording.blob(organization)).is_err() {
                tracing::warn!("a recording could not be removed from storage; will retry");
                continue;
            }
            if self
                .store
                .delete_recording(organization, &recording.id)
                .is_ok()
            {
                deleted += 1;
            }
        }
        deleted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration as Wait, Instant};

    /// The pause is a process-wide setting, so one test sets it and puts it back.
    #[test]
    fn pace_waits_the_set_pause_and_not_at_all_when_it_is_zero() {
        let pause = Wait::from_millis(300);
        set_cleanup_pause(pause);
        let began = Instant::now();
        pace();
        assert!(began.elapsed() >= pause);
        set_cleanup_pause(Wait::ZERO);
        let began = Instant::now();
        pace();
        assert!(began.elapsed() < pause);
    }
}
