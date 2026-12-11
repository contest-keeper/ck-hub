//! Contests of an organization (e.g. RCPC): the profile their sticks start from and the judge
//! round they follow. The Hub keeps and shows them; Keeper Forge reads the profile when it writes
//! a stick.

use crate::forge::new_code;
use crate::hub::Hub;
use crate::judge::RoundWindow;
use crate::lock::Locked;
use crate::sites::SiteScope;
use crate::store::{Contest, Round, Store, StoreError};
use time::OffsetDateTime;

const MAX_NAME_LENGTH: usize = 200;

/// The languages the stick has a privacy notice and How-to in (ck-os `ck-privacy`). Every code is
/// 2 or 3 lowercase ASCII letters, as `Settings::notice_language` in ck-protocol requires. Add a
/// code here when the stick gains a language.
pub const NOTICE_LANGUAGES: [&str; 2] = ["en", "ro"];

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

/// The organizer's P3 window, when their contest has a default profile that sets it.
pub(crate) fn profile_window(
    store: &dyn Store,
    organization: &str,
    contest: &Contest,
) -> Result<Option<RoundWindow>, StoreError> {
    let Some(profile) = &contest.default_profile_id else {
        return Ok(None);
    };
    Ok(store.profile(organization, profile)?.and_then(|profile| {
        let window: ck_protocol::ContestWindow =
            serde_json::from_value(profile.settings.get("contest_window")?.clone()).ok()?;
        window.is_valid().then(|| RoundWindow {
            start: window.start.as_offset_date_time(),
            end: window.end.as_offset_date_time(),
        })
    }))
}

/// The contest windows configured for this judge round, including later reuse of the round.
pub(crate) fn windows_for_round(
    store: &dyn Store,
    organization: &str,
    round: Round,
) -> Result<Vec<RoundWindow>, StoreError> {
    let mut windows = Vec::new();
    for contest in store
        .contests(organization)?
        .iter()
        .filter(|c| c.rounds.contains(&round))
    {
        windows.extend(profile_window(store, organization, contest)?);
    }
    Ok(windows)
}

/// Prefer the window that is running, then the next one, then the latest past one.
pub(crate) fn window_near(
    windows: impl IntoIterator<Item = RoundWindow>,
    now: OffsetDateTime,
) -> Option<RoundWindow> {
    windows.into_iter().min_by_key(|w| {
        if (w.start..w.end).contains(&now) {
            (0, now - w.start)
        } else if w.start > now {
            (1, w.start - now)
        } else {
            (2, now - w.end)
        }
    })
}

impl Hub {
    pub fn put_contest(
        &self,
        organization: &str,
        name: &str,
        default_profile_id: Option<String>,
        rounds: Vec<Round>,
        rehearsal: bool,
        notice_language: Option<String>,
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
        // Only saving is limited: a contest stored with more rounds is still read and followed.
        if rounds.len() > 1 {
            return Err(ContestError::Invalid(
                "a contest has at most one round".to_owned(),
            ));
        }
        if let Some(code) = &notice_language
            && !NOTICE_LANGUAGES.contains(&code.as_str())
        {
            return Err(ContestError::Invalid(format!(
                "the stick has no notice in the language {code:?}; it has {}",
                NOTICE_LANGUAGES.join(", ")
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
        self.check_notice_filled(organization)
            .map_err(|e| match e {
                crate::privacy::PrivacyError::Invalid(why) => ContestError::Invalid(why),
                crate::privacy::PrivacyError::Store(e) => unavailable(&e),
            })?;
        let contest = Contest {
            name: name.to_owned(),
            default_profile_id,
            rounds,
            rehearsal,
            notice_language,
        };
        self.store
            .put_contest(organization, &contest)
            .map_err(|e| unavailable(&e))?;
        self.views_changed(organization);
        self.admin_password(organization, name)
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

    /// When the contest's last round ends, as its judges last said, without asking them. `None` when it
    /// has no round or a judge has not said for one of its rounds yet: the page then never treats the
    /// contest as over.
    pub(crate) fn contest_ends_at(&self, contest: &Contest) -> Option<OffsetDateTime> {
        self.contest_round_window(contest).map(|window| window.end)
    }

    pub(crate) fn contest_round_window(&self, contest: &Contest) -> Option<RoundWindow> {
        let mut windows = contest
            .rounds
            .iter()
            .map(|round| self.known_round_of(round.judge, round.round_id));
        let mut combined = windows.next()??;
        for window in windows {
            let window = window?;
            combined.start = combined.start.min(window.start);
            combined.end = combined.end.max(window.end);
        }
        Some(combined)
    }

    /// Asks the judges about the rounds of these contests whose answer is missing or old. Slow when a
    /// judge is: never call it while a request waits.
    pub(crate) fn warm_rounds(&self, contests: &[Contest]) {
        for round in contests.iter().flat_map(|contest| &contest.rounds) {
            let key = (round.judge, round.round_id);
            // Another lookup is on it: asking again would only queue a second request at the judge.
            let Ok(true) = self
                .asking_rounds
                .lock()
                .map(|mut asking| asking.insert(key))
            else {
                continue;
            };
            self.round_of(round.judge, round.round_id);
            if let Ok(mut asking) = self.asking_rounds.lock() {
                asking.remove(&key);
            }
        }
    }

    /// The password of the `admin` account on the contest's sticks, made on first need. It opens
    /// those machines: never log it, and show it only to those who may write sticks.
    pub fn admin_password(&self, organization: &str, name: &str) -> Result<String, StoreError> {
        self.store.contest_password(organization, name, &new_code())
    }

    /// Keeps the uploaded CSV of names for a contest (empty clears them). Returns how many rows.
    pub fn set_contest_names(
        &self,
        organization: &str,
        contest: &str,
        csv: &str,
    ) -> Result<usize, ContestError> {
        let names = crate::names::parse(csv).map_err(ContestError::Invalid)?;
        if !self
            .store
            .save_contest_names(organization, contest, &names)
            .map_err(|e| unavailable(&e))?
        {
            return Err(ContestError::Invalid("there is no such contest".to_owned()));
        }
        Ok(names.len())
    }

    pub fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError> {
        // Held to the end, so a change waiting here finds the contest gone and keeps nothing.
        let _no_site_changes = self.site_changes.locked();
        // First, so a failed delete cannot leave sites a new contest of this name would inherit.
        self.store
            .put_site_list(organization, &SiteScope::Contest(name.to_owned()), None)?;
        let deleted = self.store.delete_contest(organization, name)?;
        // At once: a failure below must not leave cached views showing the deleted contest.
        self.views_changed(organization);
        // Last: this list may block more than a profile does, so a contest that stays keeps it.
        // Deleting again removes one a failure left behind.
        self.store.put_site_list(
            organization,
            &SiteScope::ContestFirewall(name.to_owned()),
            None,
        )?;
        if let Some(watchers) = &self.watchers {
            watchers.sync(organization)?;
        }
        Ok(deleted)
    }
}
