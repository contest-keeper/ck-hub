//! What the organizers let the sticks open, per contest and per stick, in two forms.
//!
//! The firewall list is the whole allowlist. A stick's own list wins over its contest's, and
//! without either the stick keeps its own (profile) list. The Hub sends it with
//! `replace_allowed_sites`, or `reset_allowed_sites` to take it away again, to sticks whose
//! heartbeat reports a firewall.
//!
//! The older added list goes on top of the stick's own list: a stick gets the contest's and its own
//! together, with `set_allowed_sites`. It is what sticks without a firewall report can take.

use crate::lock::Locked;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ck_protocol::command::MAX_LIFETIME_S;
use ck_protocol::{
    Action, Command, Heartbeat, MAX_ALLOWED_SITE_LENGTH, MAX_ALLOWED_SITES, StickId, Timestamp,
    allowed_sites_sha256, from_proxy_domain, validate_allowed_site, validate_allowed_sites,
};
use serde::{Deserialize, Serialize};
use time::Duration;

use crate::commands::{CommandState, HISTORY_LIMIT, StoredCommand, new_command_id};
use crate::hub::Hub;
use crate::store::{Stick, StoreError};

/// What the history shows as the sender of a list the Hub sends by itself.
const SENDER: &str = "Keeper Hub";

/// A stick that failed, refused or did not keep a list gets the same one again only after this
/// long, so one that cannot apply it does not fill its history with a command per heartbeat.
const RETRY: Duration = Duration::minutes(5);

/// What a list belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteScope {
    /// By the contest's name.
    Contest(String),
    /// By the stick's id.
    Stick(String),
    /// The whole allowlist of a contest. An empty one blocks every site, so it is kept.
    #[serde(rename = "contest_firewall")]
    ContestFirewall(String),
    /// The whole allowlist of a stick.
    #[serde(rename = "stick_firewall")]
    StickFirewall(String),
}

impl SiteScope {
    /// A firewall list stands for everything the stick may open; the others add to a list.
    #[must_use]
    pub fn is_firewall(&self) -> bool {
        matches!(self, Self::ContestFirewall(_) | Self::StickFirewall(_))
    }

    /// The stick the list belongs to, so deleting the stick removes it.
    #[must_use]
    pub fn stick(&self) -> Option<&str> {
        match self {
            Self::Stick(id) | Self::StickFirewall(id) => Some(id),
            Self::Contest(_) | Self::ContestFirewall(_) => None,
        }
    }
}

/// Every list of an organization.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct SiteLists {
    pub contests: BTreeMap<String, Vec<String>>,
    pub sticks: BTreeMap<String, Vec<String>>,
    pub contest_firewalls: BTreeMap<String, Vec<String>>,
    pub stick_firewalls: BTreeMap<String, Vec<String>>,
}

impl SiteLists {
    fn of(kept: Vec<(SiteScope, Vec<String>)>) -> Self {
        let mut lists = Self::default();
        for (scope, sites) in kept {
            match scope {
                SiteScope::Contest(name) => lists.contests.insert(name, sites),
                SiteScope::Stick(id) => lists.sticks.insert(id, sites),
                SiteScope::ContestFirewall(name) => lists.contest_firewalls.insert(name, sites),
                SiteScope::StickFirewall(id) => lists.stick_firewalls.insert(id, sites),
            };
        }
        lists
    }

    /// The firewall list in force for a stick of `contest`, and whose it is.
    pub(crate) fn firewall(&self, contest: &str, stick: &str) -> Option<(&[String], &'static str)> {
        if let Some(own) = self.stick_firewalls.get(stick) {
            return Some((own, "stick"));
        }
        let of_contest = self.contest_firewalls.get(contest)?;
        Some((of_contest, "contest"))
    }

    /// What a stick of `contest` should have added.
    pub(crate) fn effective(&self, contest: &str, stick: &str) -> Vec<String> {
        union(
            self.contests.get(contest).map_or(&[], Vec::as_slice),
            self.sticks.get(stick).map_or(&[], Vec::as_slice),
        )
    }
}

fn union(one: &[String], other: &[String]) -> Vec<String> {
    let both: BTreeSet<&String> = one.iter().chain(other).collect();
    both.into_iter().cloned().collect()
}

#[derive(Debug, thiserror::Error)]
pub enum SiteChangeError {
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    BadRequest(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl Hub {
    pub fn allowed_sites(&self, organization: &str) -> Result<SiteLists, StoreError> {
        Ok(SiteLists::of(self.store.site_lists(organization)?))
    }

    /// Takes `remove` off the list of `scope` and puts `add` on it. Returns the list kept.
    ///
    /// # Errors
    /// [`SiteChangeError::NotFound`] when the contest or stick is not one of the organization's,
    /// [`SiteChangeError::BadRequest`] for an entry that is not allowed or a list that would give a
    /// stick more sites than one command may carry.
    pub fn change_allowed_sites(
        &self,
        organization: &str,
        actor: &str,
        scope: &SiteScope,
        add: &[String],
        remove: &[String],
    ) -> Result<Vec<String>, SiteChangeError> {
        // Checked before anything is stored: a list the stick would refuse is never kept.
        for site in add {
            validate_allowed_site(site)
                .map_err(|error| SiteChangeError::BadRequest(error.to_string()))?;
        }
        // shortcut: one lock in this process keeps two changes from passing the limit together;
        // move the check into the store if the Hub ever runs as more than one replica.
        let _one_at_a_time = self.site_changes.locked();
        let sticks = self.stick_entries(organization)?;
        if scope.is_firewall() {
            return Err(SiteChangeError::BadRequest(
                "A firewall list is saved whole.".to_owned(),
            ));
        }
        let (target, stick) = self.site_target(organization, &sticks, scope)?;
        let mut lists = self.allowed_sites(organization)?;
        let old: BTreeSet<String> = match scope {
            SiteScope::Contest(name) => lists.contests.remove(name),
            SiteScope::Stick(id) => lists.sticks.remove(id),
            SiteScope::ContestFirewall(_) | SiteScope::StickFirewall(_) => None,
        }
        .unwrap_or_default()
        .into_iter()
        .collect();
        let mut new = old.clone();
        new.retain(|site| !remove.contains(site));
        new.extend(add.iter().cloned());
        let added: Vec<&str> = new.difference(&old).map(String::as_str).collect();
        let removed: Vec<&str> = old.difference(&new).map(String::as_str).collect();
        let kept: Vec<String> = new.iter().cloned().collect();
        if added.is_empty() && removed.is_empty() {
            return Ok(kept);
        }
        // Taking sites away is never refused, also for a stick that is over the limit already.
        if !added.is_empty() {
            let fits = |sites: &[String], who: &str| {
                validate_allowed_sites(sites)
                    .map_err(|error| SiteChangeError::BadRequest(format!("{who}: {error}")))
            };
            fits(&kept, &target)?;
            // A retired key never comes back; an archived stick may be restored.
            for entry in sticks.iter().filter(|entry| entry.retired_at.is_none()) {
                let id = entry.stick_id.as_str();
                let other = match scope {
                    SiteScope::Contest(name) if entry.contest == *name => lists.sticks.get(id),
                    SiteScope::Stick(own) if own == id => lists.contests.get(&entry.contest),
                    _ => continue,
                };
                if let Some(other) = other {
                    fits(&union(&kept, other), &self.stick_name(organization, id))?;
                }
            }
        }
        self.put_added_list(organization, scope, &kept)?;
        for (verb, sites, preposition) in [
            ("allowed", added, "for"),
            ("stopped allowing", removed, "for"),
        ] {
            if !sites.is_empty() {
                let what = format!("{verb} {} {preposition} {target}", sites.join(", "));
                self.note(organization, actor, what, stick);
            }
        }
        Ok(kept)
    }

    /// Saves the whole allowlist of a contest or stick (`Some`), or goes back to the profile's
    /// (`None`), which also drops the added list. Returns the list kept.
    ///
    /// # Errors
    /// [`SiteChangeError::NotFound`] when the contest or stick is not one of the organization's,
    /// [`SiteChangeError::BadRequest`] for an entry that is not allowed or too many of them.
    pub fn set_firewall(
        &self,
        organization: &str,
        actor: &str,
        scope: &SiteScope,
        sites: Option<&[String]>,
    ) -> Result<Option<Vec<String>>, SiteChangeError> {
        let whole = match scope {
            SiteScope::Contest(name) => SiteScope::ContestFirewall(name.clone()),
            SiteScope::Stick(id) => SiteScope::StickFirewall(id.clone()),
            SiteScope::ContestFirewall(_) | SiteScope::StickFirewall(_) => {
                return Err(SiteChangeError::BadRequest(
                    "Name a contest or a stick.".to_owned(),
                ));
            }
        };
        let kept = sites.map(|sites| {
            let unique: BTreeSet<&String> = sites.iter().collect();
            unique.into_iter().cloned().collect::<Vec<String>>()
        });
        // The same check the stick makes: a list it would refuse is never kept.
        if let Some(kept) = &kept {
            validate_allowed_sites(kept)
                .map_err(|error| SiteChangeError::BadRequest(error.to_string()))?;
        }
        let _one_at_a_time = self.site_changes.locked();
        let sticks = self.stick_entries(organization)?;
        let (target, stick) = self.site_target(organization, &sticks, scope)?;
        let old = self.store.site_list(organization, &whole)?;
        let what = if let Some(kept) = &kept {
            if old.as_ref() == Some(kept) {
                return Ok(Some(kept.clone()));
            }
            self.store.put_site_list(organization, &whole, Some(kept))?;
            saved_note(&target, old.as_deref(), kept)
        } else {
            if old.is_none() && self.store.site_list(organization, scope)?.is_none() {
                return Ok(None);
            }
            // The added list first: if the second write fails, the replacement is still in force.
            self.store.put_site_list(organization, scope, None)?;
            self.store.put_site_list(organization, &whole, None)?;
            format!("reset the firewall of {target} to the profile list")
        };
        self.note(organization, actor, what, stick);
        Ok(kept)
    }

    /// How the activity log names a contest or stick of the organization, and the stick's id.
    fn site_target<'a>(
        &self,
        organization: &str,
        sticks: &[Stick],
        scope: &'a SiteScope,
    ) -> Result<(String, Option<&'a str>), SiteChangeError> {
        match scope {
            SiteScope::Contest(name) | SiteScope::ContestFirewall(name) => {
                if !self
                    .store
                    .contests(organization)?
                    .iter()
                    .any(|contest| contest.name == *name)
                {
                    return Err(SiteChangeError::NotFound("There is no such contest."));
                }
                Ok((format!("the contest {name}"), None))
            }
            SiteScope::Stick(id) | SiteScope::StickFirewall(id) => {
                if !sticks.iter().any(|stick| stick.stick_id.as_str() == id) {
                    return Err(SiteChangeError::NotFound("The stick was not found."));
                }
                Ok((self.stick_name(organization, id), Some(id.as_str())))
            }
        }
    }

    fn put_added_list(
        &self,
        organization: &str,
        scope: &SiteScope,
        sites: &[String],
    ) -> Result<(), StoreError> {
        let kept = (!sites.is_empty()).then_some(sites);
        self.store.put_site_list(organization, scope, kept)?;
        self.views_changed(organization);
        Ok(())
    }

    /// The default profile of a contest: its name and the sites it starts a stick with, in the
    /// firewall's syntax. `None` when the contest has none the Hub still keeps.
    ///
    /// # Errors
    /// When the store cannot be read.
    pub fn profile_sites(
        &self,
        organization: &str,
        contest: &str,
    ) -> Result<Option<(String, Vec<String>)>, StoreError> {
        let id = self
            .store
            .contests(organization)?
            .into_iter()
            .find(|c| c.name == contest)
            .and_then(|c| c.default_profile_id);
        let Some(id) = id else {
            return Ok(None);
        };
        // Read from the store, which keeps the Wi-Fi password sealed: only the sites leave here.
        let Some(profile) = self.store.profile(organization, &id)? else {
            return Ok(None);
        };
        let sites: BTreeSet<String> = profile
            .settings
            .get("allowed_domains")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
            .filter_map(|site| site.as_str())
            // The stick enforces every settings entry with its subdomains.
            .map(|site| from_proxy_domain(&format!(".{}", site.trim_start_matches('.'))))
            .map(|site| site.to_ascii_lowercase())
            .collect();
        Ok(Some((profile.name, sites.into_iter().collect())))
    }

    /// What the stick should have added now: its contest's list and its own.
    pub(crate) fn expected_sites(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<String>, StoreError> {
        let list = |scope| {
            self.store
                .site_list(organization, &scope)
                .map(Option::unwrap_or_default)
        };
        Ok(union(
            &list(SiteScope::Contest(self.contest_of(organization, stick)?))?,
            &list(SiteScope::Stick(stick.to_string()))?,
        ))
    }

    /// The firewall command that gives the stick what it should have: its own list, else its
    /// contest's, else the profile's again.
    pub(crate) fn expected_firewall(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Action, StoreError> {
        let own = SiteScope::StickFirewall(stick.to_string());
        let mut list = self.store.site_list(organization, &own)?;
        if list.is_none() {
            let contest = SiteScope::ContestFirewall(self.contest_of(organization, stick)?);
            list = self.store.site_list(organization, &contest)?;
        }
        Ok(match list {
            Some(sites) => Action::ReplaceAllowedSites { sites },
            None => Action::ResetAllowedSites,
        })
    }

    fn contest_of(&self, organization: &str, stick: &StickId) -> Result<String, StoreError> {
        Ok(self
            .stick_record(organization, stick)?
            .map(|record| record.contest)
            .unwrap_or_default())
    }

    /// Queues the stick's added list when a live heartbeat reported another one. Only called for a
    /// stick that reported a hash at all: an older one drops the whole reply holding the command.
    pub(crate) fn sync_allowed_sites(
        &self,
        organization: &str,
        stick: &StickId,
        reported: &str,
    ) -> Result<(), StoreError> {
        let sites = self.expected_sites(organization, stick)?;
        if reported.eq_ignore_ascii_case(&allowed_sites_sha256(&sites)) {
            return Ok(());
        }
        self.queue_own(organization, stick, Action::SetAllowedSites { sites })
    }

    /// Like [`Hub::sync_allowed_sites`] for the firewall list; `replaced` is the hash of the one
    /// the stick reports in force, if any, `added` the hash of its added list. Only for a stick that
    /// reported a firewall.
    pub(crate) fn sync_firewall(
        &self,
        organization: &str,
        stick: &StickId,
        replaced: Option<&str>,
        added: Option<&str>,
    ) -> Result<(), StoreError> {
        let action = self.expected_firewall(organization, stick)?;
        let holds = match &action {
            Action::ReplaceAllowedSites { sites } => {
                replaced.is_some_and(|hash| hash.eq_ignore_ascii_case(&allowed_sites_sha256(sites)))
            }
            _ => replaced.is_none(),
        };
        if holds {
            return Ok(());
        }
        if action == Action::ResetAllowedSites
            && !reports_added(&self.expected_sites(organization, stick)?, added)
        {
            return Ok(());
        }
        self.queue_own(organization, stick, action)
    }

    /// Queues a list command the Hub sends by itself, unless the same one is on its way or was just
    /// tried.
    fn queue_own(
        &self,
        organization: &str,
        stick: &StickId,
        action: Action,
    ) -> Result<(), StoreError> {
        let now = (self.clock)();
        let history = self.store.commands_of(organization, stick, HISTORY_LIMIT)?;
        let added = |action: &Action| matches!(action, Action::SetAllowedSites { .. });
        // The last command about the same list.
        let last = history.iter().find(|c| {
            let sent = &c.signed.command.action;
            is_list(sent) && added(sent) == added(&action)
        });
        if let Some(last) = last
            && last.signed.command.action == action
            && ((last.state.is_open() && last.expires_at() > now) || now - last.created_at < RETRY)
        {
            return Ok(());
        }
        let Some((_, token, _)) = self.stick_secret(stick)? else {
            return Ok(());
        };
        let issued_at = now.replace_nanosecond(0).unwrap_or(now);
        let command = Command {
            id: new_command_id(),
            stick_id: stick.clone(),
            issued_at: Timestamp::from(issued_at),
            expires_at: Timestamp::from(issued_at + Duration::seconds(MAX_LIFETIME_S)),
            action,
        };
        if let Err(refusal) = command.check(stick, Timestamp::from(now)) {
            tracing::error!("the allowed sites of stick {stick} cannot be sent: {refusal}");
            return Ok(());
        }
        self.store.queue_command(
            organization,
            StoredCommand {
                signed: crate::commands::sign_for_delivery(&token, command),
                sent_by_user_id: String::new(),
                sent_by_email: SENDER.to_owned(),
                state: CommandState::Queued,
                refusal: None,
                created_at: now,
                delivered_at: None,
                finished_at: None,
                batch: None,
                batch_size: 0,
            },
        )?;
        self.views_changed(organization);
        Ok(())
    }
}

/// What the activity log says about a saved firewall list.
fn saved_note(target: &str, old: Option<&[String]>, kept: &[String]) -> String {
    let sites = if kept.len() == 1 { "site" } else { "sites" };
    let mut what = format!("set the firewall of {target} to {} {sites}", kept.len());
    // A first save has nothing the Hub knows to compare with.
    let Some(old) = old else {
        return what;
    };
    let before: BTreeSet<&String> = old.iter().collect();
    let after: BTreeSet<&String> = kept.iter().collect();
    for (verb, changed) in [
        ("added", after.difference(&before)),
        ("removed", before.difference(&after)),
    ] {
        let changed: Vec<&str> = changed.map(|site| site.as_str()).collect();
        if !changed.is_empty() {
            let _ = write!(what, ", {verb} {}", changed.join(", "));
        }
    }
    what
}

/// The commands the Hub sends by itself from the kept lists.
pub(crate) fn is_list(action: &Action) -> bool {
    matches!(
        action,
        Action::SetAllowedSites { .. }
            | Action::ReplaceAllowedSites { .. }
            | Action::ResetAllowedSites
    )
}

/// What the page shows of a stick's firewall.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct FirewallView {
    /// The list the organizers saved for the stick or its contest, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<Vec<String>>,
    /// `stick` or `contest`: whose `saved` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_for: Option<&'static str>,
    /// `applied`, `pending` or `unsupported` (also with nothing saved); left out when nothing was
    /// saved and the stick has its own list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<&'static str>,
    /// Everything the stick last said its proxy allows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported: Option<Vec<String>>,
    /// Entries of `reported` that no saved list can hold.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cannot_keep: Vec<String>,
}

/// A reset brings the added sites back, so the stick must report today's list of them (`reported`,
/// its hash) first: an older one may allow what was just taken away. `today` is one snapshot, shared
/// with the `SetAllowedSites` it is sent beside.
pub(crate) fn reports_added(today: &[String], reported: Option<&str>) -> bool {
    reported.is_some_and(|hash| hash.eq_ignore_ascii_case(&allowed_sites_sha256(today)))
}

/// `heartbeat` is the stick's last one, if any.
pub(crate) fn firewall_view(
    saved: Option<(&[String], &'static str)>,
    heartbeat: Option<&Heartbeat>,
) -> FirewallView {
    // Without the added list's hash a stick is never sent a whole list (docs/commands.md).
    let report = heartbeat
        .filter(|h| h.allowed_sites_sha256.is_some())
        .and_then(|h| h.firewall.as_ref());
    let replaced = report.and_then(|f| f.replaced_sha256.as_deref());
    let state = match saved {
        _ if heartbeat.is_some() && report.is_none() => Some("unsupported"),
        Some((sites, _))
            if replaced.is_some_and(|h| h.eq_ignore_ascii_case(&allowed_sites_sha256(sites))) =>
        {
            Some("applied")
        }
        Some(_) => Some("pending"),
        // Reset, and the stick has not taken it yet.
        None => replaced.map(|_| "pending"),
    };
    // The stick's text, so only as much as a stick that follows the protocol would send.
    let reported = report.and_then(|f| f.allowed.clone()).filter(|sites| {
        sites.len() <= MAX_ALLOWED_SITES && sites.iter().all(|s| s.len() <= MAX_ALLOWED_SITE_LENGTH)
    });
    let cannot_keep = reported
        .iter()
        .flatten()
        .filter(|site| validate_allowed_site(site).is_err())
        .cloned()
        .collect();
    FirewallView {
        saved: saved.map(|(sites, _)| sites.to_vec()),
        saved_for: saved.map(|(_, whose)| whose),
        state,
        reported,
        cannot_keep,
    }
}

/// How the stick's list compares with the one it should have, from the hash it last reported.
pub(crate) fn sites_state(expected: &[String], reported: Option<&str>) -> &'static str {
    match reported {
        None => "unsupported",
        Some(hash) if hash.eq_ignore_ascii_case(&allowed_sites_sha256(expected)) => "applied",
        Some(_) => "pending",
    }
}
