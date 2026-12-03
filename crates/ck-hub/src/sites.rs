//! Extra websites the organizers allow while a contest runs: one list per contest and one per
//! stick. What a stick gets is both together. The Hub sends it with `set_allowed_sites` whenever a
//! heartbeat reports another list than that.

use std::collections::{BTreeMap, BTreeSet};

use ck_protocol::command::MAX_LIFETIME_S;
use ck_protocol::{
    Action, Command, StickId, Timestamp, allowed_sites_sha256, validate_allowed_site,
    validate_allowed_sites,
};
use serde::{Deserialize, Serialize};
use time::Duration;

use crate::commands::{CommandState, HISTORY_LIMIT, StoredCommand, new_command_id};
use crate::hub::Hub;
use crate::store::StoreError;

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
}

/// Every list of an organization.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct SiteLists {
    pub contests: BTreeMap<String, Vec<String>>,
    pub sticks: BTreeMap<String, Vec<String>>,
}

impl SiteLists {
    fn of(kept: Vec<(SiteScope, Vec<String>)>) -> Self {
        let mut lists = Self::default();
        for (scope, sites) in kept {
            match scope {
                SiteScope::Contest(name) => lists.contests.insert(name, sites),
                SiteScope::Stick(id) => lists.sticks.insert(id, sites),
            };
        }
        lists
    }

    /// What a stick of `contest` should have.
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
        let _one_at_a_time = self.site_changes.lock().expect("sites lock");
        let sticks = self.stick_entries(organization)?;
        let (target, stick) = match scope {
            SiteScope::Contest(name) => {
                if !self
                    .store
                    .contests(organization)?
                    .iter()
                    .any(|contest| contest.name == *name)
                {
                    return Err(SiteChangeError::NotFound("There is no such contest."));
                }
                (format!("the contest {name}"), None)
            }
            SiteScope::Stick(id) => {
                if !sticks.iter().any(|stick| stick.stick_id.as_str() == id) {
                    return Err(SiteChangeError::NotFound("The stick was not found."));
                }
                (self.stick_name(organization, id), Some(id.as_str()))
            }
        };
        let mut lists = self.allowed_sites(organization)?;
        let old: BTreeSet<String> = match scope {
            SiteScope::Contest(name) => lists.contests.remove(name),
            SiteScope::Stick(id) => lists.sticks.remove(id),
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
        self.store.put_site_list(organization, scope, &kept)?;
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

    /// What the stick should have now: its contest's list and its own.
    pub(crate) fn expected_sites(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<String>, StoreError> {
        let contest = self
            .stick_record(organization, stick)?
            .map(|record| record.contest)
            .unwrap_or_default();
        Ok(union(
            &self
                .store
                .site_list(organization, &SiteScope::Contest(contest))?,
            &self
                .store
                .site_list(organization, &SiteScope::Stick(stick.to_string()))?,
        ))
    }

    /// Queues the stick's list when a live heartbeat reported another one. Only called for a stick
    /// that reported a hash at all: an older one drops the whole reply holding the command.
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
        let now = (self.clock)();
        let history = self.store.commands_of(organization, stick, HISTORY_LIMIT)?;
        let last = history.iter().find_map(|c| match &c.signed.command.action {
            Action::SetAllowedSites { sites } => Some((c, sites)),
            _ => None,
        });
        if let Some((last, sent)) = last
            && *sent == sites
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
            action: Action::SetAllowedSites { sites },
        };
        if let Err(refusal) = command.check(stick, Timestamp::from(now)) {
            tracing::error!("the allowed sites of stick {stick} cannot be sent: {refusal}");
            return Ok(());
        }
        self.store.queue_command(
            organization,
            StoredCommand {
                signed: ck_crypto::sign_command(&token, command),
                sent_by_user_id: String::new(),
                sent_by_email: SENDER.to_owned(),
                state: CommandState::Queued,
                refusal: None,
                created_at: now,
                delivered_at: None,
                finished_at: None,
            },
        )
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
