//! The evidence logs a stick uploaded (W6 6.3), opened for an organization admin. Every line of a log
//! is the base64 of an `age` blob for the organization's data key; the lines chain by hash, so a
//! dropped or changed line shows. A look is written to the activity log.

use std::collections::{HashMap, HashSet};
use std::io::Read;

use base64::Engine;
use ck_protocol::{Action, EventKind, FIRST_PREV_HASH, StickId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Duration, OffsetDateTime};

use crate::account_watch;
use crate::accounts::Account;
use crate::fallback;
use crate::flags;
use crate::hub::Hub;
use crate::judge::{JudgeKind, RoundWindow};
use crate::recordings::{Kind, LIST_LIMIT, MAX_LOG_BYTES, Recording};
use crate::silence::{self, OfflineView};
use crate::store::{ScopedDoc, StoreError};
use crate::submissions::SubmissionsView;

/// How much log one view opens: the reply is built in memory.
const MAX_VIEW_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct EvidenceItem {
    pub at: Value,
    pub kind: String,
    pub item: Value,
    /// The stored picture of a `screenshot` item, when it has arrived; shown by the recordings view.
    pub picture: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EvidenceLog {
    pub file: String,
    pub chain_ok: bool,
    /// The first thing wrong with the log, in words.
    pub problem: Option<String>,
    pub items: Vec<EvidenceItem>,
}

#[derive(Debug, Serialize)]
pub struct EvidenceTimelineItem {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Category: `alert`, `submission`, `restart`, `offline`, `device`, `account`, `pc`, `network`,
    /// `command`, or `note`.
    pub kind: &'static str,
    /// Severity hint for the UI: `bad`, `warn`, or `info`.
    pub level: &'static str,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Recording id of a picture taken at this event (for example a firewall alert screenshot).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
}

#[derive(Deserialize)]
struct Line {
    prev_sha256: String,
    at: Value,
    kind: String,
    item: Value,
}

pub(crate) fn open_log(
    bytes: &[u8],
    identity: &age::x25519::Identity,
    pictures: &[Recording],
) -> (Vec<EvidenceItem>, Option<String>) {
    let mut items = Vec::new();
    let mut problem = None;
    let mut prev = FIRST_PREV_HASH.to_owned();
    let Ok(text) = std::str::from_utf8(bytes) else {
        return (items, Some("The file is not text.".to_owned()));
    };
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        let opened = base64::engine::general_purpose::STANDARD
            .decode(line)
            .ok()
            .and_then(|blob| age::decrypt(identity, &blob).ok())
            .and_then(|plain| serde_json::from_slice::<Line>(&plain).ok());
        let here = ck_crypto::sha256_hex(line.as_bytes());
        match opened {
            None => {
                problem.get_or_insert(format!(
                    "Line {n} cannot be opened with this organization's key."
                ));
            }
            Some(opened) => {
                if opened.prev_sha256 != prev {
                    problem.get_or_insert(format!("The chain is broken at line {n}."));
                }
                let picture = (opened.kind == "screenshot")
                    .then(|| opened.item["sha256"].as_str())
                    .flatten()
                    .and_then(|sha| pictures.iter().find(|p| p.sha256 == sha))
                    .map(|p| p.id.clone());
                items.push(EvidenceItem {
                    at: opened.at,
                    kind: opened.kind,
                    item: opened.item,
                    picture,
                });
            }
        }
        prev = here;
    }
    (items, problem)
}

impl Hub {
    /// Everything of one contestant that a deletion removes and the preview counts: the store's
    /// documents plus the evidence logs that lie wholly inside the window.
    pub(crate) fn contestant_docs(
        &self,
        organization: &str,
        stick: &StickId,
        window: RoundWindow,
        who: &crate::store::ContestantKey<'_>,
    ) -> Result<Vec<ScopedDoc>, StoreError> {
        let mut docs = self
            .store
            .contestant_docs(organization, stick, window, who)?;
        docs.extend(self.evidence_log_docs(organization, stick, window)?);
        Ok(docs)
    }

    /// A log is one boot's, encrypted, so only its own lines say when it was written. It is the
    /// contestant's only when every line opens and lies inside the window: a log that straddles
    /// the window, or cannot be opened, is kept, because it may hold another contest's evidence.
    fn evidence_log_docs(
        &self,
        organization: &str,
        stick: &StickId,
        window: RoundWindow,
    ) -> Result<Vec<ScopedDoc>, StoreError> {
        let Some((blobs, _)) = &self.recordings else {
            return Ok(Vec::new());
        };
        let logs: Vec<_> = self
            .store
            .evidence_recordings_of(organization, stick, u32::MAX)?
            .into_iter()
            .filter(|r| r.kind == Kind::Log && r.is_complete())
            .collect();
        if logs.is_empty() {
            return Ok(Vec::new());
        }
        // A missing key stops the run: logs that cannot be judged must not be reported as handled.
        let identity = self
            .sessions
            .organization_identity(self.store.as_ref(), organization)?;
        let mut docs = Vec::new();
        for recording in &logs {
            let mut bytes = Vec::new();
            // A log that cannot be read from storage is kept, like one that cannot be opened.
            let read = blobs
                .open(&recording.blob(organization))
                .ok()
                .and_then(|file| file.take(MAX_LOG_BYTES + 1).read_to_end(&mut bytes).ok());
            if read.is_none() {
                continue;
            }
            let (items, problem) = open_log(&bytes, &identity, &[]);
            let inside = |item: &EvidenceItem| {
                serde_json::from_value::<ck_protocol::Timestamp>(item.at.clone())
                    .is_ok_and(|at| (window.start..window.end).contains(&at.as_offset_date_time()))
            };
            if problem.is_none() && !items.is_empty() && items.iter().all(inside) {
                docs.push(ScopedDoc {
                    kind: "evidence_logs",
                    id: format!("rec:{}", recording.id),
                });
            }
        }
        Ok(docs)
    }

    /// The evidence logs of a stick of the organization, oldest first; `None` for any other stick.
    ///
    /// # Errors
    /// [`StoreError`] when a log cannot be read or decrypted for lack of the key.
    pub fn evidence_of(
        &self,
        organization: &str,
        viewer: &Account,
        stick: &str,
    ) -> Result<Option<Vec<EvidenceLog>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        // Fails closed: keeps one organization from reading another's evidence, and a deleted stick's.
        if !self.is_stick_of(organization, &id)? {
            return Ok(None);
        }
        let mut logs = Vec::new();
        let mut total = 0;
        if let Some((blobs, _)) = &self.recordings {
            let mut list = self
                .store
                .evidence_recordings_of(organization, &id, LIST_LIMIT)?;
            list.retain(Recording::is_complete);
            list.sort_by_key(|r| r.created_at);
            let pictures: Vec<_> = list
                .iter()
                .filter(|r| r.kind == Kind::Snapshot)
                .cloned()
                .collect();
            for recording in list.iter().filter(|r| r.kind == Kind::Log) {
                total += recording.size;
                if total > MAX_VIEW_BYTES {
                    logs.push(EvidenceLog {
                        file: recording.file.clone(),
                        chain_ok: false,
                        problem: Some("Not opened: too many logs for one view.".to_owned()),
                        items: Vec::new(),
                    });
                    continue;
                }
                let mut bytes = Vec::new();
                blobs
                    .open(&recording.blob(organization))
                    .map_err(|_| {
                        StoreError("the evidence log cannot be read from storage".to_owned())
                    })?
                    .take(MAX_LOG_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| {
                        StoreError("the evidence log cannot be read from storage".to_owned())
                    })?;
                let (items, problem) = if ck_crypto::sha256_hex(&bytes) == recording.sha256 {
                    let identity = self
                        .sessions
                        .organization_identity(self.store.as_ref(), organization)?;
                    open_log(&bytes, &identity, &pictures)
                } else {
                    (
                        Vec::new(),
                        Some("The file differs from the hash the stick gave.".to_owned()),
                    )
                };
                logs.push(EvidenceLog {
                    file: recording.file.clone(),
                    chain_ok: problem.is_none(),
                    problem,
                    items,
                });
            }
        }
        self.audit_evidence_view(organization, viewer, stick);
        Ok(Some(logs))
    }

    /// Chronological timeline of notable events for a stick built from data the Hub already holds:
    /// firewall alerts (with pictures), suspect submissions, restarts and offline times, device
    /// changes, account/PC/network changes, and organiser commands and notes.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    #[allow(clippy::too_many_lines)] // Assembles the fixed set of Hub evidence sources in order.
    pub fn evidence_timeline_of(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<Vec<EvidenceTimelineItem>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        let Some(entry) = self
            .stick_entries(organization)?
            .into_iter()
            .find(|s| s.stick_id == id && s.deleted_at.is_none())
        else {
            return Ok(None);
        };
        let now = (self.clock)();
        let contests = self.contests(organization)?;
        let windows: Vec<_> = silence::windows_of(&entry, &contests, |kind, round| {
            self.known_round_of(kind, round)
        })
        .collect();
        let window = windows
            .iter()
            .find(|(start, end)| *start <= now && now < *end)
            .or_else(|| {
                windows
                    .iter()
                    .filter(|(start, _)| *start <= now)
                    .max_by_key(|(_, end)| *end)
            })
            .copied();

        let mut items = Vec::new();
        let recordings = self
            .store
            .evidence_recordings_of(organization, &id, LIST_LIMIT)?;
        let stored = self.store.events_of_kinds(
            organization,
            &id,
            &[
                EventKind::NetworkAlert,
                EventKind::Boot,
                EventKind::Login,
                EventKind::Submission,
                EventKind::Account,
                EventKind::Fallback,
            ],
        )?;
        let heard = self.store.boot_first_seen(organization, &id)?;

        // 1. Firewall alerts, with their picture if uploaded.
        for alert in account_watch::firewall_alerts(&stored, &recordings) {
            items.push(EvidenceTimelineItem {
                at: alert.at,
                kind: "alert",
                level: "bad",
                summary: format!("Firewall alert: {}", alert.what),
                detail: None,
                picture: alert.recording_id,
            });
        }

        // 2. Suspect submissions and why.
        if let Some(view) = self.submissions_of(organization, stick)? {
            let mut seen_subs = HashSet::new();
            collect_suspect_submissions(&view, &mut seen_subs, &mut items);
            if let Some(vjudge) = &view.vjudge {
                collect_suspect_submissions(vjudge, &mut seen_subs, &mut items);
            }
        }

        // 3. Restarts and offline spans during the contest.
        let since = window.map_or_else(
            || now - Duration::days(1),
            |(start, _)| start - Duration::hours(1),
        );
        let approved: Vec<_> = self
            .store
            .pauses(organization, since - Duration::hours(3))?
            .into_iter()
            .filter(|pause| pause.stick_id == id)
            .map(|pause| (pause.from, pause.ended_at.unwrap_or(pause.until)))
            .collect();
        let boots = flags::boot_starts_with(&stored, &heard);
        for (index, boot) in boots.iter().enumerate() {
            if let Some((start, end)) = window
                && (boot.began < start || boot.began >= end)
            {
                continue;
            }
            let previous = boot
                .report
                .as_ref()
                .and_then(|report| report.previous_boot_id.as_ref());
            let is_restart = index > 0 || previous.is_some();
            if window.is_none() && !is_restart && boot.report.is_none() {
                continue;
            }
            let in_pause = approved
                .iter()
                .any(|(from, end)| *from <= boot.began && boot.began <= *end);
            let unclean = is_restart
                && previous.is_some()
                && boot
                    .report
                    .as_ref()
                    .is_some_and(|report| !report.clean_shutdown);
            let summary = if !is_restart {
                "Stick started".to_owned()
            } else if in_pause {
                "Stick restarted during an approved pause".to_owned()
            } else if unclean {
                "Stick restarted after an unclean shutdown".to_owned()
            } else {
                "Stick restarted".to_owned()
            };
            items.push(EvidenceTimelineItem {
                at: boot.began,
                kind: "restart",
                level: if !is_restart || in_pause {
                    "info"
                } else {
                    "warn"
                },
                summary,
                detail: None,
                picture: None,
            });
        }
        for span in self
            .store
            .offline_spans(organization, since)?
            .into_iter()
            .filter(|span| span.stick_id == id)
        {
            let view = OfflineView::of(&span, &approved);
            let summary = if view.approved {
                "Offline during an approved pause"
            } else if view.hub_outage {
                "Offline (Hub outage)"
            } else {
                "Stick offline"
            };
            let detail = match view.to {
                Some(to) => Some(format!(
                    "Back online at {:02}:{:02} UTC ({} s)",
                    to.hour(),
                    to.minute(),
                    (to - view.from).whole_seconds().max(0)
                )),
                None => Some("Still offline".to_owned()),
            };
            items.push(EvidenceTimelineItem {
                at: view.from,
                kind: "offline",
                level: if view.approved || view.hub_outage {
                    "info"
                } else {
                    "warn"
                },
                summary: summary.to_owned(),
                detail,
                picture: None,
            });
        }

        // 4a. Devices added, removed, or changed (skipping the initial baseline snapshot).
        if let Some(devices) = self.devices_of(organization, stick)? {
            let mut chronological: Vec<_> = devices.history.iter().collect();
            chronological.reverse();
            for entry in chronological.into_iter().skip(1) {
                for change in &entry.changes {
                    let (summary, level) = match (&change.before, &change.after) {
                        (None, Some(after)) => (
                            format!("Device added: {}", describe_device(after)),
                            if after.blocked { "bad" } else { "warn" },
                        ),
                        (Some(before), None) => (
                            format!("Device removed: {}", describe_device(before)),
                            "info",
                        ),
                        (Some(before), Some(after)) => (
                            format!(
                                "Device changed: {} -> {}",
                                describe_device(before),
                                describe_device(after)
                            ),
                            if after.blocked { "bad" } else { "warn" },
                        ),
                        (None, None) => continue,
                    };
                    items.push(EvidenceTimelineItem {
                        at: entry.received_at,
                        kind: "device",
                        level,
                        summary,
                        detail: None,
                        picture: None,
                    });
                }
            }
        }

        // 4b. Changes of account (when more than one account was used on the same judge).
        let accounts = account_watch::accounts(&stored);
        for judge in JudgeKind::ALL {
            let mut of_judge: Vec<_> = accounts.iter().filter(|a| a.judge == judge).collect();
            if of_judge.len() <= 1 {
                continue;
            }
            of_judge.sort_by_key(|a| a.first_seen);
            for account in of_judge.into_iter().skip(1) {
                items.push(EvidenceTimelineItem {
                    at: account.first_seen,
                    kind: "account",
                    level: "bad",
                    summary: format!("Account changed on {}: {}", account.site, account.handle),
                    detail: Some("More than one account was used on the same judge.".to_owned()),
                    picture: None,
                });
            }
        }

        // 4c. Changes of PC (hardware fingerprint change across boots, or cloned stick detection).
        let mut boot_reports = HashMap::new();
        for boot in &boots {
            if let Some(report) = &boot.report {
                boot_reports.insert(boot.boot_id.as_str(), report);
            }
        }
        let mut last_report: Option<&ck_protocol::BootReport> = None;
        for boot in &boots {
            let Some(report) = &boot.report else { continue };
            let previous = report.previous_boot_id.as_deref().map_or_else(
                || {
                    last_report.filter(|prev| {
                        prev.previous_boot_id.as_deref() != Some(boot.boot_id.as_str())
                    })
                },
                |prev_id| boot_reports.get(prev_id).copied(),
            );
            if previous.is_some_and(|prev| prev.fingerprint_sha256 != report.fingerprint_sha256) {
                items.push(EvidenceTimelineItem {
                    at: boot.began,
                    kind: "pc",
                    level: "bad",
                    summary: "PC changed (hardware fingerprint differs)".to_owned(),
                    detail: Some("The stick may have moved to another laptop.".to_owned()),
                    picture: None,
                });
            }
            last_report = Some(report);
        }
        if let Some(cloned_at) = entry.sessions.cloned_at {
            items.push(EvidenceTimelineItem {
                at: cloned_at,
                kind: "pc",
                level: "bad",
                summary: "Possible cloned stick detected".to_owned(),
                detail: None,
                picture: None,
            });
        }

        // 4d. Network changes (fallback windows and network address shift during the contest).
        let current_boot = self
            .store
            .last_heartbeat(organization, &id)?
            .map(|seen| seen.heartbeat.boot_id);
        for fb in fallback::windows(&stored, current_boot.as_deref()) {
            let detail = match (fb.closed_at, fb.ssid.as_deref()) {
                (Some(closed), Some(ssid)) => Some(format!(
                    "On {ssid}, closed at {:02}:{:02} UTC",
                    closed.hour(),
                    closed.minute()
                )),
                (Some(closed), None) => Some(format!(
                    "Closed at {:02}:{:02} UTC",
                    closed.hour(),
                    closed.minute()
                )),
                (None, Some(ssid)) => Some(format!("On {ssid} (still open or end unknown)")),
                (None, None) => Some("Still open or end unknown".to_owned()),
            };
            items.push(EvidenceTimelineItem {
                at: fb.opened_at,
                kind: "network",
                level: "warn",
                summary: "Network fallback opened".to_owned(),
                detail,
                picture: None,
            });
        }
        if let Some((start, end)) = window
            && self.network_changed_cached(organization, &id, (start, end), now)
        {
            items.push(EvidenceTimelineItem {
                at: end.min(now),
                kind: "network",
                level: "warn",
                summary: "Network changed during the contest".to_owned(),
                detail: Some(
                    "The stick sent reports from another network during the contest window."
                        .to_owned(),
                ),
                picture: None,
            });
        }

        // 5. Commands and notes from the organiser.
        if let Some(commands) = self.commands_of_stick(organization, stick)? {
            for command in commands {
                items.push(EvidenceTimelineItem {
                    at: command.created_at,
                    kind: "command",
                    level: if matches!(command.state, "refused" | "failed") {
                        "warn"
                    } else {
                        "info"
                    },
                    summary: format!("Command: {}", describe_action(&command.action)),
                    detail: Some(format!("By {} · {}", command.sent_by, command.state)),
                    picture: None,
                });
            }
        }
        if let Some(notes) = self.organizer_notes_of(organization, stick)? {
            for note in notes {
                let suffix = if note.command_id.is_some() {
                    " (sent to the stick)"
                } else {
                    ""
                };
                items.push(EvidenceTimelineItem {
                    at: note.at,
                    kind: "note",
                    level: "info",
                    summary: format!("{}{suffix}", note.text),
                    detail: Some(format!("By {}", note.author)),
                    picture: None,
                });
            }
        }

        items.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.kind.cmp(b.kind)));
        Ok(Some(items))
    }

    // Who read decrypted evidence is part of the audit log (once per ten minutes per person and stick).
    fn audit_evidence_view(&self, organization: &str, viewer: &Account, stick: &str) {
        let what = format!(
            "viewed the evidence of {}",
            self.stick_name(organization, stick)
        );
        self.note_access(organization, &viewer.email, what, Some(stick));
    }
}

fn collect_suspect_submissions(
    view: &SubmissionsView,
    seen: &mut HashSet<(JudgeKind, u64)>,
    items: &mut Vec<EvidenceTimelineItem>,
) {
    for row in &view.judge {
        if !row.suspect {
            continue;
        }
        if let Some(sub_id) = row.submission_id {
            seen.insert((view.kind, sub_id));
        }
        let who = if row.handles.is_empty() {
            String::new()
        } else {
            format!(" by {}", row.handles.join(", "))
        };
        items.push(EvidenceTimelineItem {
            at: row.submitted_at,
            kind: "submission",
            level: "bad",
            summary: format!(
                "Suspect submission on {} ({} {}){who}",
                view.site, row.contest_id, row.problem
            ),
            detail: row
                .detail
                .clone()
                .or_else(|| Some("Not reported by the stick.".to_owned())),
            picture: None,
        });
    }
    for row in &view.history {
        if !row.suspect {
            continue;
        }
        if let Some(sub_id) = row.submission_id
            && !seen.insert((row.judge, sub_id))
        {
            continue;
        }
        let place = row
            .contest_id
            .map_or_else(|| "outside any contest".to_owned(), |id| id.to_string());
        items.push(EvidenceTimelineItem {
            at: row.submitted_at,
            kind: "submission",
            level: "bad",
            summary: format!(
                "Suspect submission on {} ({place} {}) by {}",
                view.site, row.problem, row.handle
            ),
            detail: row
                .detail
                .clone()
                .or_else(|| Some("Does not match the stick.".to_owned())),
            picture: None,
        });
    }
}

fn describe_device(device: &ck_protocol::Device) -> String {
    let name = device.name.as_deref().unwrap_or(&device.class);
    let state = if device.blocked {
        "blocked"
    } else if device.allowed {
        "allowed"
    } else {
        "unclassified"
    };
    format!("{name} ({}, {state})", device.bus)
}

fn describe_action(action: &Action) -> &'static str {
    match action {
        Action::Message { .. } => "send message",
        Action::LockScreen => "lock screen",
        Action::UnlockScreen => "unlock screen",
        Action::Shutdown => "shut down",
        Action::Screenshot => "take screenshot",
        Action::StartRecording => "start recording",
        Action::StopRecording => "stop recording",
        Action::SetAllowedSites { .. } => "add allowed sites",
        Action::ReplaceAllowedSites { .. } => "replace allowed sites",
        Action::ResetAllowedSites => "reset allowed sites",
        Action::SetIdentityRequired { .. } => "set identity requirement",
        Action::Resend { .. } => "resend events",
        Action::SelfTest => "run self-test",
        Action::Pause { .. } => "pause",
        Action::Resume => "resume",
        Action::SetContestWindow { .. } => "set contest window",
        Action::Note { .. } => "send note to stick",
        _ => "other",
    }
}
