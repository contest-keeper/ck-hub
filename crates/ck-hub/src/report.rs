//! The retained evidence for one organiser contest.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use ck_protocol::EventKind;
use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::account_watch::{self, AlertView};
use crate::boot_report;
use crate::contest::{ContestRow, ContestView, MatchedBy};
use crate::evidence::WeakReason;
use crate::fallback::{self, FallbackWindow};
use crate::flags::{self, Flag};
mod pdf;

pub(crate) use pdf::pdf;

use crate::hub::{Hub, reported_person};
use crate::judge::RoundWindow;
use crate::letters::escape;
use crate::self_test::{self, SelfTestView};
use crate::silence::OfflineView;
use crate::store::{OfflineSpan, Round, Stick, StoreError};

const UNAVAILABLE: &str = "Not available on this Hub version";

#[derive(Serialize)]
pub(crate) struct ContestReport {
    pub contest: String,
    pub window: Option<RoundWindow>,
    pub rounds: Vec<ReportRound>,
    pub hub_outages: Vec<RoundWindow>,
    pub contestants: Vec<Contestant>,
    pub unavailable: &'static [&'static str],
    pub unavailable_reason: &'static str,
}

#[derive(Serialize)]
pub(crate) struct ReportRound {
    #[serde(flatten)]
    round: Round,
    window: Option<RoundWindow>,
    #[serde(with = "time::serde::rfc3339::option")]
    judge_read_at: Option<OffsetDateTime>,
    judge_stale: bool,
    participants_refusal: Option<String>,
    roster_note: Option<&'static str>,
}

#[derive(Default, Serialize)]
pub(crate) struct Contestant {
    pub handle: Option<String>,
    /// From the organiser's uploaded CSV; self-declared, so it names nobody for certain.
    pub name: Option<String>,
    pub team: Option<String>,
    pub sticks: Vec<ReportStick>,
    pub submissions: Vec<ReportSubmission>,
}

#[derive(Serialize)]
pub(crate) struct ReportStick {
    pub stick_id: String,
    pub reported_name: Option<String>,
    #[serde(skip)]
    pub bound: Option<String>,
    pub reported_protection: Option<&'static str>,
    pub online_seconds: Option<i64>,
    pub offline: Vec<OfflineView>,
    pub flags: Vec<Flag>,
    pub fallback: Vec<FallbackWindow>,
    pub self_test_failures: Vec<SelfTestView>,
    pub firewall_alerts: Vec<AlertView>,
}

#[derive(Serialize)]
pub(crate) struct ReportSubmission {
    #[serde(flatten)]
    round: Round,
    #[serde(flatten)]
    row: ContestRow,
}

impl ContestReport {
    pub(crate) fn assemble(
        contest: String,
        window: Option<RoundWindow>,
        rounds: Vec<(Round, ContestView)>,
        sticks: Vec<ReportStick>,
        now: OffsetDateTime,
    ) -> Self {
        let hub_outages = window.map_or_else(Vec::new, |mut window| {
            window.end = window.end.min(now);
            merged(
                sticks
                    .iter()
                    .flat_map(|stick| &stick.offline)
                    .filter_map(|span| {
                        span.hub_outage
                            .then(|| clipped(window, span.from, span.to))
                            .flatten()
                    }),
            )
        });
        // Tagged keys keep a judge handle distinct from an unbound stick with the same spelling.
        let mut contestants = BTreeMap::<(bool, String), Contestant>::new();
        let mut stick_keys = HashMap::new();
        for stick in sticks {
            let key = stick.bound.as_ref().map_or_else(
                || (true, stick.stick_id.clone()),
                |handle| (false, handle.to_ascii_lowercase()),
            );
            stick_keys.insert(stick.stick_id.clone(), key.clone());
            let person = contestants.entry(key).or_default();
            if person.handle.is_none() {
                person.handle.clone_from(&stick.bound);
            }
            person.sticks.push(stick);
        }
        let rounds = rounds
            .into_iter()
            .map(|(round, view)| {
                for row in view
                    .submissions
                    .into_iter()
                    .chain(view.submissions_not_from_a_stick)
                {
                    let key = row
                        .stick_id
                        .as_ref()
                        .and_then(|id| stick_keys.get(id))
                        .cloned()
                        .or_else(|| {
                            let handles =
                                row.handles.iter().map(|h| (false, h.to_ascii_lowercase()));
                            handles
                                .clone()
                                .find(|key| contestants.contains_key(key))
                                .or_else(|| handles.into_iter().next())
                        })
                        .unwrap_or_default();
                    let person = contestants.entry(key).or_default();
                    if person.handle.is_none() && person.sticks.is_empty() {
                        person.handle = row.handles.first().cloned();
                    }
                    person.submissions.push(ReportSubmission { round, row });
                }
                ReportRound {
                    round,
                    window: view.round,
                    judge_read_at: view.judge_read_at,
                    judge_stale: view.judge_stale,
                    participants_refusal: view.participants_refusal,
                    roster_note: view.roster_note,
                }
            })
            .collect();
        Self {
            contest,
            window,
            rounds,
            hub_outages,
            contestants: contestants.into_values().collect(),
            unavailable: &[
                "Roster CSV names",
                "Approved pauses",
                "Organiser notes in stick evidence",
            ],
            unavailable_reason: UNAVAILABLE,
        }
    }
}

pub(crate) fn within(window: Option<RoundWindow>, at: OffsetDateTime) -> bool {
    window.is_some_and(|window| (window.start..window.end).contains(&at))
}

pub(crate) fn clipped(
    window: RoundWindow,
    start: OffsetDateTime,
    end: Option<OffsetDateTime>,
) -> Option<RoundWindow> {
    let start = start.max(window.start);
    let end = end.map_or(window.end, |end| end.min(window.end));
    (start < end).then_some(RoundWindow { start, end })
}

fn merged(windows: impl IntoIterator<Item = RoundWindow>) -> Vec<RoundWindow> {
    let mut windows: Vec<_> = windows.into_iter().collect();
    windows.sort_by_key(|w| w.start);
    let mut merged = Vec::<RoundWindow>::new();
    for window in windows {
        if let Some(last) = merged.last_mut().filter(|last| window.start <= last.end) {
            last.end = last.end.max(window.end);
        } else {
            merged.push(window);
        }
    }
    merged
}

pub(crate) fn online_seconds(
    window: RoundWindow,
    boots: impl IntoIterator<Item = RoundWindow>,
    offline: &[OfflineView],
) -> Option<i64> {
    let heard = merged(
        boots
            .into_iter()
            .filter_map(|boot| clipped(window, boot.start, Some(boot.end))),
    );
    if heard.is_empty() {
        return None;
    }
    let offline = merged(
        offline
            .iter()
            .filter_map(|span| clipped(window, span.from, span.to)),
    );
    let online = heard
        .into_iter()
        .map(|boot| {
            let silent: time::Duration = offline
                .iter()
                .filter_map(|span| clipped(boot, span.start, Some(span.end)))
                .map(|w| w.end - w.start)
                .sum();
            boot.end - boot.start - silent
        })
        .sum::<time::Duration>();
    Some(online.whole_seconds())
}

fn at(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).unwrap_or_else(|_| at.to_string())
}

fn range(window: RoundWindow) -> String {
    format!("{} to {}", at(window.start), at(window.end))
}

/// The printable report uses the same values as JSON. Every value written as markup is either
/// generated here (times, numbers) or escaped text.
/// One cell of the CSV report: quoted, and a leading formula character is defused with an
/// apostrophe because handles, problem names and flag texts come from judges and sticks.
fn csv_cell(value: &str) -> String {
    let guarded = value.starts_with(['\t', '\r', '\n'])
        || value.trim_start().starts_with([
            '=', '+', '-', '@', '%', '|', '\u{ff1d}', '\u{ff0b}', '\u{ff0d}', '\u{ff20}',
        ]);
    format!(
        "\"{}{}\"",
        if guarded { "'" } else { "" },
        value.replace('"', "\"\"")
    )
}

/// The report as rows: one per submission and one per stick flag, offline span, fallback window
/// and firewall alert, so the sticks' evidence is in the CSV as it is in the HTML and JSON.
#[allow(clippy::too_many_lines)] // One row kind after the other.
pub(crate) fn csv(report: &ContestReport) -> String {
    let mut out = String::new();
    let contest = report.contest.as_str();
    let mut row = |cells: [&str; 15]| {
        out.push_str(&cells.map(csv_cell).join(","));
        out.push_str("\r\n");
    };
    row([
        "Row",
        "Contest",
        "Judge",
        "Round",
        "Contestant",
        "Stick",
        "Time",
        "Problem",
        "Submission",
        "Matched by",
        "Flagged",
        "Detail",
        "Evidence weight",
        "Name",
        "Team",
    ]);
    let at = |time: OffsetDateTime| time.format(&Rfc3339).unwrap_or_default();
    for person in &report.contestants {
        let who = person.handle.as_deref().unwrap_or("");
        let name = person.name.as_deref().unwrap_or("");
        let team = person.team.as_deref().unwrap_or("");
        for sub in &person.submissions {
            let matched = sub.row.matched_by.map_or("", |by| match by {
                MatchedBy::Id => "id",
                MatchedBy::Time => "time",
            });
            row([
                "submission",
                contest,
                sub.round.judge.label(),
                &sub.round.round_id.to_string(),
                who,
                sub.row.stick_id.as_deref().unwrap_or(""),
                &at(sub.row.submitted_at),
                &sub.row.problem,
                &sub.row
                    .submission_id
                    .or(sub.row.stick_submission_id)
                    .map_or_else(String::new, |id| id.to_string()),
                matched,
                if sub.row.suspect { "yes" } else { "no" },
                sub.row.detail.as_deref().unwrap_or(""),
                match sub.row.matched_by {
                    None => "",
                    Some(_) if WeakReason::any_suspect(&sub.row.weak_reasons) => "weak",
                    Some(_) if !sub.row.weak_reasons.is_empty() => "note",
                    Some(_) => "strong",
                },
                name,
                team,
            ]);
        }
        for stick in &person.sticks {
            let mut evidence = |kind: &str, time: String, detail: &str| {
                row([
                    kind,
                    contest,
                    "",
                    "",
                    who,
                    &stick.stick_id,
                    &time,
                    "",
                    "",
                    "",
                    "",
                    detail,
                    "",
                    name,
                    team,
                ]);
            };
            for flag in &stick.flags {
                evidence("flag", String::new(), &flag.text);
            }
            for span in &stick.offline {
                let to = span.to.map_or_else(|| "still offline".to_owned(), at);
                let note = match (span.hub_outage, span.approved) {
                    (_, true) => " (approved pause)",
                    (true, false) => " (Hub outage)",
                    (false, false) => "",
                };
                evidence("offline", at(span.from), &format!("until {to}{note}"));
            }
            for window in &stick.fallback {
                evidence("fallback", at(window.opened_at), window.state);
            }
            for alert in &stick.firewall_alerts {
                evidence("firewall", at(alert.at), &alert.what);
            }
        }
    }
    out
}

#[allow(clippy::too_many_lines)]
pub(crate) fn html(report: &ContestReport, slug: &str) -> String {
    let mut out = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Jury report</title><link rel="stylesheet" href="/assets/jury-report.css?v={}"><main>"#,
        crate::routes::asset_version(),
    );
    let _ = write!(
        out,
        "<h1>{}</h1><p>Jury report</p><p>Contest window: {}</p>",
        escape(&report.contest),
        report
            .window
            .map_or_else(|| "Unavailable".to_owned(), range)
    );
    for evidence in &report.rounds {
        let _ = write!(
            out,
            "<p>{} round {}. Participants last read: {}. {} {}</p>",
            evidence.round.judge.label(),
            evidence.round.round_id,
            evidence
                .judge_read_at
                .map_or_else(|| "Unavailable".to_owned(), at),
            if evidence.judge_stale {
                "Judge data is stale."
            } else {
                ""
            },
            escape(
                evidence
                    .participants_refusal
                    .as_deref()
                    .or(evidence.roster_note)
                    .unwrap_or_default()
            )
        );
    }
    if report.rounds.is_empty() {
        out.push_str("<p>No judge round is configured.</p>");
    }
    out.push_str("<h2>Hub outages</h2>");
    if report.hub_outages.is_empty() {
        out.push_str("<p>No Hub outages recorded in retained stick silence data.</p>");
    } else {
        out.push_str("<ul>");
        for window in &report.hub_outages {
            let _ = write!(out, "<li>{}</li>", range(*window));
        }
        out.push_str("</ul>");
    }
    let _ = write!(
        out,
        "<p>{}: {}.</p>",
        report.unavailable_reason,
        report.unavailable.join(", ")
    );
    if report.contestants.is_empty() {
        out.push_str("<p>No contestants in the retained evidence.</p>");
    }
    for person in &report.contestants {
        let _ = write!(
            out,
            "<section><h2>{}</h2>",
            escape(person.handle.as_deref().unwrap_or("Unbound contestant"))
        );
        names_html(&mut out, person);
        for stick in &person.sticks {
            stick_html(&mut out, stick, slug);
        }
        if !person.submissions.is_empty() {
            out.push_str("<table><caption>Judge submissions</caption><thead><tr><th>Round</th><th>ID</th><th>Time</th><th>Problem</th><th>Handles</th><th>Match</th></tr></thead><tbody>");
            for sub in &person.submissions {
                let row = &sub.row;
                let result = match row.matched_by {
                    Some(_) if row.suspect => "Suspect",
                    Some(MatchedBy::Id) => "Matched by ID",
                    Some(MatchedBy::Time) => "Matched by time",
                    None if row.suspect => "No matching stick report (flagged)",
                    None => "No matching stick report",
                };
                let _ = write!(
                    out,
                    "<tr><td>{} {}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{} {} {}</td></tr>",
                    sub.round.judge.label(),
                    sub.round.round_id,
                    row.submission_id
                        .or(row.stick_submission_id)
                        .map_or_else(|| "—".into(), |id| id.to_string()),
                    at(row.submitted_at),
                    escape(&row.problem),
                    escape(&row.handles.join(", ")),
                    result,
                    escape(row.stick_id.as_deref().unwrap_or_default()),
                    escape(row.detail.as_deref().unwrap_or_default())
                );
            }
            out.push_str("</tbody></table>");
        }
        out.push_str("</section>");
    }
    out.push_str("</main></html>");
    out
}

fn names_html(out: &mut String, person: &Contestant) {
    if let Some(name) = &person.name {
        let team = person
            .team
            .as_deref()
            .map_or_else(String::new, |t| format!(", {t}"));
        let _ = write!(
            out,
            "<p>{} (from the uploaded names)</p>",
            escape(&format!("{name}{team}"))
        );
    }
}

fn stick_html(out: &mut String, stick: &ReportStick, slug: &str) {
    let _ = write!(
        out,
        "<h3>{}{}</h3><p>Reported protection: {}. Estimated online time: {}.</p><ul>",
        escape(&stick.stick_id),
        stick
            .reported_name
            .as_ref()
            .map_or_else(String::new, |name| format!(" · {}", escape(name))),
        stick.reported_protection.unwrap_or("Not reported"),
        stick
            .online_seconds
            .map_or_else(|| "Unavailable".into(), |seconds| format!("{seconds} s"))
    );
    for span in &stick.offline {
        let _ = write!(
            out,
            "<li>{}: {} to {}</li>",
            if span.hub_outage {
                "Hub outage"
            } else {
                "Offline"
            },
            at(span.from),
            span.to.map_or_else(|| "end not reported".into(), at)
        );
    }
    for flag in &stick.flags {
        let _ = write!(out, "<li>{}</li>", escape(&flag.text));
    }
    if stick
        .flags
        .iter()
        .any(|flag| flag.kind.starts_with("devices_"))
    {
        out.push_str("<li>Device reports reflect what the booted OS can see. An unprotected image can omit or misreport devices. Passive hardware and disconnected equipment are outside the OS’s view.</li>");
    }
    for window in &stick.fallback {
        let _ = write!(
            out,
            "<li>Network fallback opened at {}; end: {}.</li>",
            at(window.opened_at),
            window.closed_at.map_or_else(|| "not reported".into(), at)
        );
    }
    for test in &stick.self_test_failures {
        for failure in &test.failing {
            let _ = write!(
                out,
                "<li>Self-test failed at {}: {} {}</li>",
                at(test.at),
                escape(&failure.name),
                escape(failure.detail.as_deref().unwrap_or_default())
            );
        }
    }
    let _ = write!(
        out,
        "</ul><p>Firewall alerts: {}</p>",
        stick.firewall_alerts.len()
    );
    if !stick.firewall_alerts.is_empty() {
        out.push_str("<ul>");
        for alert in &stick.firewall_alerts {
            let _ = write!(out, "<li>{}: {}", at(alert.at), escape(&alert.what));
            if let Some(id) = alert.recording_id.as_ref().filter(|id| {
                id.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            }) {
                // Both the organisation slug and recording id are validated path segments.
                let _ = write!(
                    out,
                    r#" <a href="/api/v1/orgs/{slug}/recordings/{id}/view">Alert screenshot</a>"#
                );
            }
            out.push_str("</li>");
        }
        out.push_str("</ul>");
    }
}

impl Hub {
    pub(crate) fn jury_report(
        &self,
        organization: &str,
        name: &str,
    ) -> Result<Option<ContestReport>, StoreError> {
        let contests = self.contests(organization)?;
        let Some(contest) = contests.iter().find(|contest| contest.name == name) else {
            return Ok(None);
        };
        let now = (self.clock)();
        let mut sticks = self.stick_entries(organization)?;
        // Resolving against *all* contests prevents an ambiguous credential being claimed by this report.
        sticks.retain(|stick| crate::roster::contest_of(stick, &contests) == Some(contest));
        let rounds = contest
            .rounds
            .iter()
            .map(|&round| {
                let view = self.contest_evidence(
                    organization,
                    round.judge,
                    round.round_id,
                    Some(name),
                    Some(&sticks),
                )?;
                Ok((round, view))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        let roster = self.roster(organization, &sticks, &contests, now)?;
        let window = crate::contests::profile_window(self.store.as_ref(), organization, contest)?
            .or_else(|| self.contest_round_window(contest))
            .or_else(|| {
                crate::contests::window_near(rounds.iter().filter_map(|(_, view)| view.round), now)
            })
            .or_else(|| contest.window())
            .or_else(|| {
                crate::contests::window_near(
                    sticks.iter().filter_map(|stick| {
                        let scope = stick.credential_scope.as_ref()?;
                        Some(RoundWindow {
                            start: scope.valid_from,
                            end: scope.valid_until,
                        })
                    }),
                    now,
                )
            });
        let offline = if window.is_some() {
            // A silence that began before the window can still overlap it.
            self.store
                .offline_spans(organization, OffsetDateTime::UNIX_EPOCH)?
        } else {
            Vec::new()
        };
        let evidence = sticks
            .iter()
            .map(|stick| {
                let roster_flags = rounds
                    .iter()
                    .flat_map(|(_, view)| &view.roster_flags)
                    .filter(|entry| entry.stick_id == stick.stick_id.as_str())
                    .flat_map(|entry| entry.flags.iter().cloned())
                    .collect::<Vec<_>>();
                let bound = roster
                    .iter()
                    .filter(|entry| entry.stick == stick.stick_id)
                    .find_map(|entry| entry.bound.as_ref().map(|bound| bound.handle.clone()));
                self.jury_stick(
                    organization,
                    stick,
                    window,
                    now,
                    &offline,
                    &roster_flags,
                    bound,
                )
            })
            .collect::<Result<_, _>>()?;
        let mut report = ContestReport::assemble(name.to_owned(), window, rounds, evidence, now);
        let names = self.store.contest_names(organization, name)?;
        for person in &mut report.contestants {
            let known = names.iter().find(|row| {
                person
                    .handle
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&row.handle))
            });
            person.name = known.map(|row| row.name.clone());
            person.team = known.and_then(|row| row.team.clone());
        }
        Ok(Some(report))
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // Assemble the scoped stick evidence.
    pub(crate) fn jury_stick(
        &self,
        organization: &str,
        stick: &Stick,
        window: Option<RoundWindow>,
        now: OffsetDateTime,
        offline: &[OfflineSpan],
        roster: &[Flag],
        bound: Option<String>,
    ) -> Result<ReportStick, StoreError> {
        let id = &stick.stick_id;
        let approved = self.pauses_of_stick(organization, id);
        let stored = self.store.events(organization, id)?;
        let fallback = fallback::windows(&stored, None)
            .into_iter()
            .filter(|span| {
                window.is_some_and(|w| {
                    span.opened_at < w.end && span.closed_at.unwrap_or(now) >= w.start
                })
            })
            .collect::<Vec<_>>();
        let mut flags = if let Some(w) = window {
            let seen = self.store.last_heartbeat(organization, id)?;
            let network_changed =
                self.store
                    .heartbeat_network_changed(organization, id, w.start, w.end);
            let mut found = flags::window_flags(&flags::Input {
                window: Some((w.start, w.end)),
                network_changed: network_changed.as_ref().is_ok_and(|changed| *changed),
                roster,
                boots: &flags::boot_starts(&stored),
                holes: &self.store.holes(organization, id, false)?,
                queue_full_since: seen
                    .as_ref()
                    .and_then(|seen| seen.heartbeat.queue.as_ref()?.full_since)
                    .map(ck_protocol::Timestamp::as_offset_date_time)
                    .filter(|&at| within(window, at)),
                fallback: &fallback,
                approved: &approved,
            });
            if let Err(error) = network_changed {
                tracing::warn!(%error, "the jury report network history could not be read");
                found.push(Flag {
                    kind: "network_history_unavailable",
                    text: "The Hub could not check the stick's network history during the contest."
                        .to_owned(),
                });
            }
            found.extend(crate::device_inventory::jury_flags(
                &stored,
                seen.as_ref(),
                (w.start, w.end),
                now,
            ));
            found
        } else {
            Vec::new()
        };
        if stick
            .sessions
            .cloned_at
            .is_some_and(|at| within(window, at))
        {
            flags.push(Flag {
                kind: "cloned",
                text: "Two copies used the stick's signing secret.".to_owned(),
            });
        }
        let boots = window
            .map(|w| self.store.boot_spans(organization, id, w.start))
            .transpose()?
            .unwrap_or_default();
        let offline = offline
            .iter()
            .filter_map(|span| {
                let clipped = clipped(window?, span.from, span.to)?;
                (span.stick_id == *id).then_some(OfflineView {
                    from: clipped.start,
                    to: span.to.map(|_| clipped.end),
                    hub_outage: span.hub_outage,
                    approved: span.to.is_some_and(|to| {
                        approved
                            .iter()
                            .any(|(from, end)| *from <= span.from && to <= *end)
                    }),
                })
            })
            .collect::<Vec<_>>();
        let online_seconds = window.and_then(|mut w| {
            w.end = w.end.min(now);
            online_seconds(
                w,
                boots.iter().map(|boot| RoundWindow {
                    start: boot.first_seen,
                    end: boot.last_seen,
                }),
                &offline,
            )
        });
        let boot = boots
            .iter()
            .filter(|boot| window.is_some_and(|w| boot.first_seen < w.end))
            .max_by_key(|boot| boot.first_seen)
            .map(|boot| boot.boot_id.as_str());
        let protection = boot_report::of_boot(&stored, boot).map(|info| info.level);
        let scoped = stored
            .into_iter()
            .filter(|item| within(window, item.event.sent_at.as_offset_date_time()))
            .collect::<Vec<_>>();
        let recordings = if scoped
            .iter()
            .any(|item| item.event.kind == EventKind::NetworkAlert)
        {
            self.store
                .recordings_of(organization, id, crate::recordings::LIST_LIMIT)?
        } else {
            Vec::new()
        };
        let self_test_failures = scoped
            .iter()
            .filter(|item| item.event.kind == EventKind::SelfTest)
            .filter_map(|item| self_test::latest(std::slice::from_ref(item), boot))
            .filter(|test| !test.failing.is_empty())
            .collect();
        Ok(ReportStick {
            stick_id: id.to_string(),
            bound,
            reported_name: reported_person(&scoped),
            reported_protection: protection,
            online_seconds,
            offline,
            flags,
            fallback,
            self_test_failures,
            firewall_alerts: account_watch::firewall_alerts(&scoped, &recordings),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    impl ReportStick {
        pub(super) fn fixture(id: &str, bound: Option<&str>) -> Self {
            Self {
                stick_id: id.into(),
                bound: bound.map(str::to_owned),
                reported_name: None,
                reported_protection: None,
                online_seconds: None,
                offline: Vec::new(),
                flags: Vec::new(),
                fallback: Vec::new(),
                self_test_failures: Vec::new(),
                firewall_alerts: Vec::new(),
            }
        }
    }

    #[test]
    fn spare_sticks_share_their_bound_handle_without_merging_unbound_sticks() {
        let sticks = vec![
            ReportStick::fixture("stick-a", Some("Alice")),
            ReportStick::fixture("stick-b", Some("alice")),
            ReportStick::fixture("stick-c", None),
            ReportStick::fixture("stick-d", None),
        ];
        let report = ContestReport::assemble(
            "Spring".into(),
            None,
            Vec::new(),
            sticks,
            OffsetDateTime::UNIX_EPOCH,
        );
        assert_eq!(report.contestants.len(), 3);
        assert_eq!(report.contestants[0].handle.as_deref(), Some("Alice"));
        assert_eq!(report.contestants[0].sticks.len(), 2);
    }

    #[test]
    fn the_csv_has_stick_evidence_rows_and_defuses_formulas() {
        let mut stick = ReportStick::fixture("stick-a", Some("=cmd|x"));
        stick.flags.push(Flag {
            kind: "queue_full",
            text: "The \"queue\" is full.".to_owned(),
        });
        stick.offline.push(OfflineView {
            from: datetime!(2026-11-12 10:00 UTC),
            to: None,
            hub_outage: false,
            approved: false,
        });
        let report = ContestReport::assemble(
            "Spring".into(),
            None,
            Vec::new(),
            vec![stick],
            OffsetDateTime::UNIX_EPOCH,
        );
        let csv = csv(&report);
        let lines: Vec<_> = csv.lines().collect();
        assert!(lines[0].starts_with("\"Row\",\"Contest\""));
        assert_eq!(lines.len(), 3, "{csv}");
        assert!(lines[1].starts_with("\"flag\",\"Spring\",\"\",\"\",\"'=cmd|x\",\"stick-a\""));
        assert!(lines[1].ends_with("\"The \"\"queue\"\" is full.\",\"\",\"\",\"\""));
        assert!(lines[2].contains("\"offline\"") && lines[2].contains("still offline"));
    }

    #[test]
    fn the_csv_grades_matched_submissions_by_their_weak_reasons() {
        let row = |matched_by, weak_reasons| ContestRow {
            submission_id: Some(1),
            stick_submission_id: None,
            problem: "A".into(),
            handles: Vec::new(),
            submitted_at: OffsetDateTime::UNIX_EPOCH,
            stick_id: None,
            matched_by,
            weak_reasons,
            time_gap_s: None,
            time_off: false,
            suspect: false,
            reason: None,
            detail: None,
            roster_flag: None,
        };
        let round = Round {
            judge: crate::judge::JudgeKind::Codeforces,
            round_id: 1,
        };
        let rows = [
            (Some(MatchedBy::Id), vec![], "strong"),
            (
                Some(MatchedBy::Id),
                vec![WeakReason::UnexplainedReboot],
                "note",
            ),
            (Some(MatchedBy::Time), vec![WeakReason::Cloned], "weak"),
            (None, vec![], ""),
        ];
        let mut report = ContestReport::assemble(
            "Spring".into(),
            None,
            Vec::new(),
            Vec::new(),
            OffsetDateTime::UNIX_EPOCH,
        );
        report.contestants = vec![Contestant {
            submissions: rows
                .iter()
                .map(|(by, reasons, _)| ReportSubmission {
                    round,
                    row: row(*by, reasons.clone()),
                })
                .collect(),
            ..Contestant::default()
        }];
        let csv = csv(&report);
        for (line, (_, _, weight)) in csv.lines().skip(1).zip(rows) {
            assert!(
                line.ends_with(&format!(",\"{weight}\",\"\",\"\"")),
                "{weight}: {line}"
            );
        }
    }

    #[test]
    fn overlapping_silences_are_counted_once_and_clipped() {
        let from = datetime!(2026-11-12 10:00 UTC);
        let at = |seconds| from + time::Duration::seconds(seconds);
        let window = RoundWindow {
            start: from,
            end: at(60),
        };
        let offline = [
            OfflineView {
                from: at(-10),
                to: Some(at(10)),
                hub_outage: true,
                approved: false,
            },
            OfflineView {
                from: at(5),
                to: Some(at(20)),
                hub_outage: false,
                approved: false,
            },
            OfflineView {
                from: at(50),
                to: None,
                hub_outage: true,
                approved: false,
            },
        ];
        assert_eq!(online_seconds(window, [window], &offline), Some(30));
    }
}
