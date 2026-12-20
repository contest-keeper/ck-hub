//! Contests of an organization (e.g. RCPC): the profile their sticks start from and the judge
//! round they follow. The Hub keeps and shows them; Keeper Forge reads the profile when it writes
//! a stick.

use crate::forge::new_code;
use crate::hub::Hub;
use crate::judge::RoundWindow;
use crate::lock::Locked;
use crate::sites::SiteScope;
use crate::store::{Contest, Round, Store, StoreError};
use time::{Duration, OffsetDateTime};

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

/// Where a contest's effective time window came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSource {
    Profile,
    Judge,
    Contest,
}

/// Resolves a contest's effective window and its source.
///
/// Precedence: the profile's P3 `contest_window` overrides the judge (for rescheduled or shared
/// gyms); otherwise the judge's window wins when present; the organiser's typed `starts_at` and
/// `ends_at` on the contest are used when neither provides one.
pub fn resolve_contest_window(
    profile: Option<RoundWindow>,
    judge: Option<RoundWindow>,
    typed: Option<RoundWindow>,
) -> Option<(RoundWindow, WindowSource)> {
    profile
        .map(|w| (w, WindowSource::Profile))
        .or_else(|| judge.map(|w| (w, WindowSource::Judge)))
        .or_else(|| typed.map(|w| (w, WindowSource::Contest)))
}

/// Checks the optional start and end times typed on a contest: either both are absent, or both are
/// set with `ends_at > starts_at`.
pub fn validate_contest_times(
    starts_at: Option<OffsetDateTime>,
    ends_at: Option<OffsetDateTime>,
) -> Result<(), ContestError> {
    match (starts_at, ends_at) {
        // Half-specified windows cannot form a RoundWindow for the scaler or watcher.
        (Some(_), None) | (None, Some(_)) => Err(ContestError::Invalid(
            "set both start and end times, or leave both empty".to_owned(),
        )),
        (Some(start), Some(end)) if end <= start => Err(ContestError::Invalid(
            "the contest must end after it starts".to_owned(),
        )),
        (None, None) | (Some(_), Some(_)) => Ok(()),
    }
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

/// The profile windows configured for this judge round, and the typed fallback windows on the
/// contests that follow it, including later reuse of the round.
pub(crate) fn windows_for_round(
    store: &dyn Store,
    organization: &str,
    round: Round,
) -> Result<(Vec<RoundWindow>, Vec<RoundWindow>), StoreError> {
    let mut profile = Vec::new();
    let mut typed = Vec::new();
    for contest in store
        .contests(organization)?
        .iter()
        .filter(|c| c.rounds.contains(&round))
    {
        profile.extend(profile_window(store, organization, contest)?);
        typed.extend(contest.window());
    }
    Ok((profile, typed))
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

/// Whether the Hub should run bigger: some contest window, widened by `lead` before and `grace`
/// after, holds `now`.
#[derive(Debug, PartialEq, Eq)]
pub struct ContestMode {
    pub up: bool,
    /// When the run of overlapping widened windows around `now` ends. `None` when not up.
    pub until: Option<OffsetDateTime>,
    /// The earliest contest start after `now`.
    pub next_start: Option<OffsetDateTime>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ContestModeError {
    /// No known window says up and some contest has a round whose window is not known.
    Unknown,
    Store,
}

/// Merges the widened windows that overlap or touch, so back-to-back contests give one `until`.
pub(crate) fn contest_mode_of(
    windows: &[RoundWindow],
    now: OffsetDateTime,
    lead: Duration,
    grace: Duration,
) -> ContestMode {
    let mut spans: Vec<(OffsetDateTime, OffsetDateTime)> = windows
        .iter()
        // Saturating: a judge's far-future date must not panic the scaler's endpoint.
        .map(|w| {
            (
                w.start.checked_sub(lead).unwrap_or(w.start),
                w.end.checked_add(grace).unwrap_or(w.end),
            )
        })
        .collect();
    spans.sort();
    let mut until = None;
    let mut run: Option<(OffsetDateTime, OffsetDateTime)> = None;
    for (start, end) in spans {
        match &mut run {
            Some((_, run_end)) if start <= *run_end => *run_end = (*run_end).max(end),
            _ => {
                if let Some((from, to)) = run.replace((start, end))
                    && (from..to).contains(&now)
                {
                    until = Some(to);
                }
            }
        }
    }
    if let Some((from, to)) = run
        && (from..to).contains(&now)
    {
        until = Some(to);
    }
    ContestMode {
        up: until.is_some(),
        until,
        next_start: windows.iter().map(|w| w.start).filter(|s| *s > now).min(),
    }
}

impl Hub {
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors the stored Contest fields directly"
    )]
    pub fn put_contest(
        &self,
        organization: &str,
        name: &str,
        default_profile_id: Option<String>,
        rounds: Vec<Round>,
        notice_language: Option<String>,
        starts_at: Option<OffsetDateTime>,
        ends_at: Option<OffsetDateTime>,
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
        validate_contest_times(starts_at, ends_at)?;
        self.check_notice_filled(organization)
            .map_err(|e| match e {
                crate::privacy::PrivacyError::Invalid(why) => ContestError::Invalid(why),
                crate::privacy::PrivacyError::Store(e) => unavailable(&e),
            })?;
        let contest = Contest {
            name: name.to_owned(),
            default_profile_id,
            rounds,
            notice_language,
            starts_at,
            ends_at,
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

    /// Resolves a contest's effective window without waiting on a judge: profile window, then
    /// cached judge rounds, then the organiser's typed times on the contest.
    pub fn effective_contest_window(
        &self,
        organization: &str,
        contest: &Contest,
    ) -> Result<Option<(RoundWindow, WindowSource)>, StoreError> {
        let profile = profile_window(self.store.as_ref(), organization, contest)?;
        let judge = if profile.is_none() {
            self.contest_round_window(contest)
        } else {
            None
        };
        Ok(resolve_contest_window(profile, judge, contest.window()))
    }

    /// Every contest of every organization, with its effective window(s) when known from cached
    /// judge data, profile window, or typed times on the contest.
    fn contest_windows(&self) -> Result<(Vec<RoundWindow>, bool, Vec<Contest>), StoreError> {
        let mut windows = Vec::new();
        let mut unknown = false;
        let mut with_rounds = Vec::new();
        for organization in self.store.organizations()? {
            for contest in self.store.contests(&organization.id)? {
                let profile = profile_window(&*self.store, &organization.id, &contest)?;
                let typed = contest.window();
                if let Some(profile) = profile {
                    windows.push(profile);
                } else if contest.rounds.is_empty() {
                    windows.extend(typed);
                } else {
                    // Each round on its own: a legacy contest with two rounds is not up in the hours between them.
                    let mut missing_round = false;
                    let mut used_typed = false;
                    for round in &contest.rounds {
                        if let Some(window) = self.known_round_of(round.judge, round.round_id) {
                            windows.push(window);
                        } else {
                            missing_round = true;
                            if let Some(fallback) = typed
                                && !used_typed
                            {
                                windows.push(fallback);
                                used_typed = true;
                            }
                        }
                    }
                    unknown |= typed.is_none() && missing_round;
                }
                with_rounds.push(contest);
            }
        }
        Ok((windows, unknown, with_rounds))
    }

    /// For the scaler: from cached windows only, so it never waits on a judge. A known window that says
    /// up wins; otherwise one unknown window means the scaler must keep the size it has.
    pub fn contest_mode(
        &self,
        lead: Duration,
        grace: Duration,
    ) -> Result<ContestMode, ContestModeError> {
        let (windows, unknown, _) = self.contest_windows().map_err(|e| {
            tracing::error!("{e}");
            ContestModeError::Store
        })?;
        let mode = contest_mode_of(&windows, (self.clock)(), lead, grace);
        if !mode.up && unknown {
            return Err(ContestModeError::Unknown);
        }
        Ok(mode)
    }

    /// For the contest-size job, which starts with an empty cache: asks the judges about the rounds of
    /// contests not over, so `contest_mode` can read their windows. A contest whose profile window
    /// ended more than `grace` ago is skipped, so old contests cost no judge request. Typed times only
    /// skip it a day after they end: the judge wins over them and may have moved the contest later.
    pub fn warm_unfinished_rounds(&self, grace: Duration) -> Result<(), StoreError> {
        let now = (self.clock)();
        let ended = |window: RoundWindow, after: Duration| {
            window.end.checked_add(after).is_some_and(|end| end < now)
        };
        let mut open = Vec::new();
        for organization in self.store.organizations()? {
            for contest in self.store.contests(&organization.id)? {
                let over = match profile_window(&*self.store, &organization.id, &contest)? {
                    Some(profile) => ended(profile, grace),
                    None => contest
                        .window()
                        .is_some_and(|typed| ended(typed, grace.max(Duration::days(1)))),
                };
                if over {
                    continue;
                }
                open.push(contest);
            }
        }
        self.warm_rounds(&open);
        Ok(())
    }

    /// Fills the cache `contest_mode` reads. Slow when a judge is: run it after answering.
    pub fn warm_all_rounds(&self) {
        if let Ok((_, _, contests)) = self.contest_windows() {
            self.warm_rounds(&contests);
        }
    }

    pub fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError> {
        self.store.contests(organization)
    }

    /// When the contest's last round ends, as its judges last said (falling back to typed times on
    /// the contest), without asking them. `None` when none is known yet: the page then never treats
    /// the contest as over.
    pub(crate) fn contest_ends_at(&self, contest: &Contest) -> Option<OffsetDateTime> {
        self.contest_round_window(contest)
            .or_else(|| contest.window())
            .map(|window| window.end)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000 + minute * 60).expect("time")
    }

    fn window(start: i64, end: i64) -> RoundWindow {
        RoundWindow {
            start: at(start),
            end: at(end),
        }
    }

    fn mode(windows: &[RoundWindow], now: i64) -> ContestMode {
        contest_mode_of(
            windows,
            at(now),
            Duration::minutes(30),
            Duration::minutes(15),
        )
    }

    #[test]
    fn up_from_lead_before_start_until_grace_after_end() {
        let w = [window(100, 160)];
        assert!(!mode(&w, 69).up);
        assert!(mode(&w, 70).up);
        assert_eq!(mode(&w, 130).until, Some(at(175)));
        assert!(mode(&w, 174).up);
        assert!(!mode(&w, 175).up);
        assert_eq!(mode(&w, 69).next_start, Some(at(100)));
        assert_eq!(mode(&w, 175).next_start, None);
    }

    #[test]
    fn overlapping_and_touching_windows_merge() {
        let w = [
            window(300, 360),
            window(100, 160),
            window(150, 200),
            window(230, 250),
        ];
        // C (starts 200 with lead) meets B (ends 215 with grace): one run 70 to 265.
        assert_eq!(mode(&w, 120).until, Some(at(265)));
        // 300's lead starts at 270, after that run: a separate run.
        assert_eq!(mode(&w, 280).until, Some(at(375)));
        assert!(!mode(&w, 268).up);
    }

    #[test]
    fn no_windows_is_down() {
        assert_eq!(
            mode(&[], 0),
            ContestMode {
                up: false,
                until: None,
                next_start: None
            }
        );
    }

    #[test]
    fn contest_deserializes_without_starts_and_ends_at() {
        let json = r#"{"name":"Legacy","default_profile_id":null,"rounds":[]}"#;
        let contest: Contest = serde_json::from_str(json).expect("legacy contest");
        assert_eq!(contest.starts_at, None);
        assert_eq!(contest.ends_at, None);
        assert_eq!(contest.window(), None);
        // Optional bounds are omitted on serialize when unset.
        let encoded = serde_json::to_value(&contest).expect("json");
        assert!(encoded.get("starts_at").is_none());
        assert!(encoded.get("ends_at").is_none());
    }

    #[test]
    fn resolve_contest_window_precedence() {
        let profile = window(10, 20);
        let judge = window(30, 40);
        let typed = window(50, 60);
        assert_eq!(
            resolve_contest_window(Some(profile), Some(judge), Some(typed)),
            Some((profile, WindowSource::Profile))
        );
        assert_eq!(
            resolve_contest_window(None, Some(judge), Some(typed)),
            Some((judge, WindowSource::Judge))
        );
        assert_eq!(
            resolve_contest_window(None, None, Some(typed)),
            Some((typed, WindowSource::Contest))
        );
        assert_eq!(resolve_contest_window(None, None, None), None);
    }

    #[test]
    fn validate_contest_times_checks_bounds() {
        assert_eq!(validate_contest_times(None, None), Ok(()));
        assert_eq!(validate_contest_times(Some(at(10)), Some(at(20))), Ok(()));
        assert!(matches!(
            validate_contest_times(Some(at(10)), None),
            Err(ContestError::Invalid(_))
        ));
        assert!(matches!(
            validate_contest_times(None, Some(at(20))),
            Err(ContestError::Invalid(_))
        ));
        assert!(matches!(
            validate_contest_times(Some(at(20)), Some(at(20))),
            Err(ContestError::Invalid(_))
        ));
        assert!(matches!(
            validate_contest_times(Some(at(30)), Some(at(20))),
            Err(ContestError::Invalid(_))
        ));
    }

    #[test]
    fn contest_window_ignores_half_or_inverted_bounds() {
        let make = |starts_at, ends_at| Contest {
            name: "X".to_owned(),
            default_profile_id: None,
            rounds: Vec::new(),
            notice_language: None,
            starts_at,
            ends_at,
        };
        assert_eq!(make(None, None).window(), None);
        assert_eq!(make(Some(at(10)), None).window(), None);
        assert_eq!(make(None, Some(at(20))).window(), None);
        assert_eq!(make(Some(at(20)), Some(at(20))).window(), None);
        assert_eq!(make(Some(at(30)), Some(at(20))).window(), None);
        assert_eq!(
            make(Some(at(10)), Some(at(20))).window(),
            Some(window(10, 20))
        );
    }
}
