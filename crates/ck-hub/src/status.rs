//! Public service status from the ingress. It publishes only service states, times and incidents.

mod incidents;

use crate::lock::Locked;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::response::{Html, IntoResponse};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::inbox::Inbox;
use crate::ingress::Ingress;
use incidents::{Incident, Incidents};

pub(crate) const INCIDENTS_ROUTE: &str = "/api/v1/orgs/{slug}/status/incidents";
pub(crate) const PROBES_ROUTE: &str = "/api/v1/status/probes/{component}";
pub(crate) const PROBE_HEADER: &str = "x-ck-status-probe";
pub(crate) use incidents::{INCIDENTS_REVISION, MAX_INCIDENT_BYTES};

/// Hours shown: a week.
const SHOWN_HOURS: i64 = 24 * 7;
/// Hours kept: 90 days.
const KEPT_HOURS: i64 = 24 * 90;
/// How long the answer about the Hub is reused, so the page cannot be used to flood it.
const PROBE_REUSED: Duration = Duration::from_secs(30);
const BLOB_VERSION: &str = "2023-11-03";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Component {
    Hub,
    StickReports,
    RecordingUploads,
    JudgeReads,
    Downloads,
    Website,
}

impl Component {
    const ALL: [Self; 6] = [
        Self::Hub,
        Self::StickReports,
        Self::RecordingUploads,
        Self::JudgeReads,
        Self::Downloads,
        Self::Website,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Hub => "Hub",
            Self::StickReports => "Stick reports",
            Self::RecordingUploads => "Recording uploads",
            Self::JudgeReads => "Judge reads",
            Self::Downloads => "Image and Forge downloads",
            Self::Website => "Website",
        }
    }
}

/// Ordered by severity so a day can show the worst hour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Condition {
    #[default]
    Idle,
    Ok,
    Delayed,
    Outage,
}

impl Condition {
    fn class(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Ok => "ok",
            Self::Delayed => "delayed",
            Self::Outage => "outage",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Idle => "No data",
            Self::Ok => "Operational",
            Self::Delayed => "Degraded",
            Self::Outage => "Outage",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    /// The Hub answered.
    Delivered,
    /// The Hub could not take it, and the queue has it.
    Queued,
    /// Neither could: the sender kept it.
    Refused,
}

/// Which outcomes an hour has seen.
#[derive(Default, Serialize, Deserialize)]
struct Hour {
    delivered: bool,
    queued: bool,
    refused: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    components: BTreeMap<Component, Condition>,
}

impl Hour {
    fn state(&self) -> Condition {
        match (self.refused, self.queued, self.delivered) {
            (true, ..) => Condition::Outage,
            (_, true, _) => Condition::Delayed,
            (_, _, true) => Condition::Ok,
            _ => Condition::Idle,
        }
    }

    fn record(&mut self, component: Component, condition: Condition) -> bool {
        let kept = self.components.entry(component).or_default();
        let changed = condition > *kept;
        *kept = (*kept).max(condition);
        changed
    }
}

pub(crate) struct Status {
    /// Hours since 1970, and whether anything changed since the last save.
    hours: Mutex<(BTreeMap<i64, Hour>, bool)>,
    latest: Mutex<BTreeMap<Component, Condition>>,
    /// The blob the history is kept in.
    url: Option<String>,
    /// An async lock: viewers waiting for one answer hold no thread, which reports need.
    probe: tokio::sync::Mutex<Option<(Instant, bool)>>,
    pub(crate) component_probe: Mutex<()>,
    /// A history that could not be read is not overwritten.
    unread: Mutex<bool>,
    pub(crate) incidents: Incidents,
}

fn hour_of(at: OffsetDateTime) -> i64 {
    at.unix_timestamp().div_euclid(3600)
}

impl Status {
    pub(crate) fn new(url: Option<String>) -> Self {
        Self {
            hours: Mutex::new((BTreeMap::new(), false)),
            latest: Mutex::default(),
            incidents: Incidents::new(url.as_deref()),
            url,
            probe: tokio::sync::Mutex::new(None),
            component_probe: Mutex::default(),
            unread: Mutex::new(false),
        }
    }

    pub(crate) fn count(&self, at: OffsetDateTime, outcome: Outcome) {
        self.observe(
            at,
            Component::StickReports,
            match outcome {
                Outcome::Delivered => Condition::Ok,
                Outcome::Queued => Condition::Delayed,
                Outcome::Refused => Condition::Outage,
            },
        );
        self.count_legacy(at, outcome);
    }

    fn count_legacy(&self, at: OffsetDateTime, outcome: Outcome) {
        let (hours, changed) = &mut *self.hours.locked();
        let hour = hours.entry(hour_of(at)).or_default();
        let seen = match outcome {
            Outcome::Delivered => &mut hour.delivered,
            Outcome::Queued => &mut hour.queued,
            Outcome::Refused => &mut hour.refused,
        };
        if !*seen {
            *seen = true;
            *changed = true;
        }
        let oldest = hour_of(at) - KEPT_HOURS;
        hours.retain(|hour, _| *hour > oldest);
    }

    pub(crate) fn observe(&self, at: OffsetDateTime, component: Component, condition: Condition) {
        self.latest.locked().insert(component, condition);
        let (hours, changed) = &mut *self.hours.locked();
        let at = hour_of(at);
        if condition != Condition::Idle {
            *changed |= hours.entry(at).or_default().record(component, condition);
        }
        let old_len = hours.len();
        hours.retain(|hour, _| *hour > at - KEPT_HOURS);
        *changed |= old_len != hours.len();
    }

    /// Adds the kept history to what was counted so far. Returns false when it cannot be read.
    pub(crate) fn load(&self, identity: &Inbox) -> bool {
        let Some(url) = &self.url else { return true };
        let kept = read::<BTreeMap<i64, Hour>>(url, identity);
        let mut unread = self.unread.locked();
        match kept {
            Ok(kept) => {
                let (hours, _) = &mut *self.hours.locked();
                for (at, old) in kept.unwrap_or_default() {
                    let hour = hours.entry(at).or_default();
                    hour.delivered |= old.delivered;
                    hour.queued |= old.queued;
                    hour.refused |= old.refused;
                    for (component, condition) in old.components {
                        hour.record(component, condition);
                    }
                }
                *unread = false;
            }
            Err(reason) => {
                tracing::error!("the status history cannot be read: {reason}");
                *unread = true;
            }
        }
        !*unread
    }

    pub(crate) fn save(&self, identity: &Inbox) {
        let Some(url) = &self.url else { return };
        if *self.unread.locked() && !self.load(identity) {
            return;
        }
        let body = {
            let (hours, changed) = &mut *self.hours.locked();
            if !std::mem::take(changed) {
                return;
            }
            serde_json::to_vec(hours).expect("the history serializes")
        };
        if let Err(reason) = write(url, identity, &body) {
            tracing::error!("the status history cannot be kept: {reason}");
            self.hours.locked().1 = true;
        }
    }

    /// The last [`SHOWN_HOURS`] hours up to `now`, oldest first.
    fn shown(&self, now: OffsetDateTime) -> Vec<(OffsetDateTime, &'static str)> {
        let (hours, _) = &*self.hours.locked();
        let last = hour_of(now);
        (last - SHOWN_HOURS + 1..=last)
            .map(|at| {
                let start = OffsetDateTime::from_unix_timestamp(at * 3600).unwrap_or(now);
                (
                    start,
                    hours.get(&at).map_or(Condition::Idle, Hour::state).class(),
                )
            })
            .collect()
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

fn read<T: serde::de::DeserializeOwned>(url: &str, identity: &Inbox) -> Result<Option<T>, String> {
    let token = identity.storage_token()?;
    let mut answer = agent()
        .get(url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("x-ms-version", BLOB_VERSION)
        .call()
        .map_err(|_| "the storage cannot be reached".to_owned())?;
    match answer.status().as_u16() {
        200 => {
            let body = answer
                .body_mut()
                .with_config()
                .limit(1024 * 1024)
                .read_to_vec()
                .map_err(|_| "the kept history cannot be fetched".to_owned())?;
            serde_json::from_slice(&body)
                .map(Some)
                .map_err(|_| "the stored status is not readable".to_owned())
        }
        // Nothing was kept yet.
        404 => Ok(None),
        status => Err(format!("the storage answered {status}")),
    }
}

fn write(url: &str, identity: &Inbox, body: &[u8]) -> Result<(), String> {
    let token = identity.storage_token()?;
    let answer = agent()
        .put(url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("x-ms-version", BLOB_VERSION)
        .header("x-ms-blob-type", "BlockBlob")
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|_| "the storage cannot be reached".to_owned())?;
    match answer.status().as_u16() {
        201 => Ok(()),
        status => Err(format!("the storage answered {status}")),
    }
}

/// Whether the Hub answers, asked at most once in [`PROBE_REUSED`].
async fn hub_up(ingress: Arc<Ingress>) -> bool {
    // A task of its own: a viewer who leaves must not free the lock while the question is still out,
    // or each one after them would ask again.
    tokio::spawn(ask_hub(ingress)).await.unwrap_or(false)
}

async fn ask_hub(ingress: Arc<Ingress>) -> bool {
    // Held while asking, so many viewers at once cause one request.
    let mut probe = ingress.status.probe.lock().await;
    if let Some((at, up)) = *probe
        && at.elapsed() < PROBE_REUSED
    {
        return up;
    }
    let asked = Arc::clone(&ingress);
    let up = tokio::task::spawn_blocking(move || asked.hub_answers())
        .await
        .unwrap_or(false);
    *probe = Some((Instant::now(), up));
    let now = OffsetDateTime::now_utc();
    ingress.status.observe(
        now,
        Component::Hub,
        if up { Condition::Ok } else { Condition::Outage },
    );
    if !up {
        ingress.status.count_legacy(now, Outcome::Queued);
    }
    // The legacy cached answer never waits for the component probes or starts competing probes.
    let components = Arc::clone(&ingress);
    drop(std::thread::spawn(move || {
        if let Ok(_one_probe) = components.status.component_probe.try_lock() {
            components.observe_components();
        }
    }));
    up
}

fn rfc3339(at: OffsetDateTime) -> String {
    at.format(&time::format_description::well_known::Rfc3339)
        .expect("a time formats")
}

#[derive(Serialize)]
struct Day {
    date: String,
    states: BTreeMap<Component, Condition>,
}

#[derive(Serialize)]
struct ComponentView {
    state: Condition,
    uptime_percent: Option<f64>,
}

struct StatusView {
    components: BTreeMap<Component, ComponentView>,
    days: Vec<Day>,
    incidents: Vec<Incident>,
    incidents_revision: Option<String>,
}

impl Status {
    fn view(&self, now: OffsetDateTime, up: bool) -> StatusView {
        let latest = self.latest.locked();
        let (hours, _) = &*self.hours.locked();
        let today = now.date();
        let mut totals: BTreeMap<_, (u32, u32)> = BTreeMap::new();
        let days = (0..90)
            .rev()
            .map(|ago| {
                let date = today - time::Duration::days(ago);
                let first = hour_of(date.midnight().assume_utc());
                let states = Component::ALL
                    .into_iter()
                    .map(|component| {
                        let mut worst = Condition::Idle;
                        for (_, hour) in hours.range(first..first + 24) {
                            let state =
                                hour.components.get(&component).copied().unwrap_or_else(|| {
                                    if component == Component::StickReports {
                                        // Old history already records the reports' outcomes.
                                        hour.state()
                                    } else {
                                        Condition::Idle
                                    }
                                });
                            if state != Condition::Idle {
                                let (observed, up) = totals.entry(component).or_default();
                                *observed += 1;
                                *up += u32::from(state == Condition::Ok);
                                worst = worst.max(state);
                            }
                        }
                        (component, worst)
                    })
                    .collect();
                Day {
                    date: date.to_string(),
                    states,
                }
            })
            .collect();
        let components = Component::ALL
            .into_iter()
            .map(|component| {
                let state = if component == Component::Hub {
                    if up { Condition::Ok } else { Condition::Outage }
                } else {
                    latest.get(&component).copied().unwrap_or_default()
                };
                let uptime_percent = totals
                    .get(&component)
                    .map(|&(observed, up)| 100.0 * f64::from(up) / f64::from(observed));
                (
                    component,
                    ComponentView {
                        state,
                        uptime_percent,
                    },
                )
            })
            .collect();
        let (incidents, incidents_revision) = self.incidents.snapshot();
        StatusView {
            components,
            days,
            incidents,
            incidents_revision,
        }
    }
}

pub(crate) async fn data(State(ingress): State<Arc<Ingress>>) -> impl IntoResponse {
    let up = hub_up(Arc::clone(&ingress)).await;
    let now = OffsetDateTime::now_utc();
    let hours: Vec<_> = ingress
        .status
        .shown(now)
        .into_iter()
        .map(|(at, state)| serde_json::json!({ "hour": rfc3339(at), "state": state }))
        .collect();
    let view = ingress.status.view(now, up);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    if let Some(revision) = view.incidents_revision
        && let Ok(revision) = revision.parse()
    {
        headers.insert(INCIDENTS_REVISION, revision);
    }
    (
        headers,
        Json(serde_json::json!({
            "hub": if up { "up" } else { "down" },
            "hours": hours,
            "components": view.components,
            "days": view.days,
            "incidents": view.incidents,
        })),
    )
}

pub(crate) async fn page(State(ingress): State<Arc<Ingress>>) -> impl IntoResponse {
    let up = hub_up(Arc::clone(&ingress)).await;
    let view = ingress.status.view(OffsetDateTime::now_utc(), up);
    (
        [
            (CACHE_CONTROL, "no-store"),
            // One page with its own style and nothing else.
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
            (axum::http::header::X_FRAME_OPTIONS, "DENY"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                axum::http::header::REFERRER_POLICY,
                "strict-origin-when-cross-origin",
            ),
        ],
        Html(render(&view)),
    )
}

/// Text entered in an incident is public and escaped before being written as HTML.
fn render(view: &StatusView) -> String {
    use crate::letters::escape;

    let hub = view.components[&Component::Hub].state;
    let now = ck_protocol::Timestamp::from(OffsetDateTime::now_utc());
    let active = view
        .incidents
        .iter()
        .any(|incident| incident.start <= now && incident.end.is_none_or(|end| end > now));
    let (class, headline) = if hub == Condition::Outage {
        ("outage", "Major outage")
    } else if active
        || view
            .components
            .values()
            .any(|component| component.state >= Condition::Delayed)
    {
        ("delayed", "Partial outage")
    } else {
        ("ok", "All systems operational")
    };
    let mut rows = String::new();
    for (&component, status) in &view.components {
        let uptime = status.uptime_percent.map_or_else(
            || "No uptime data".to_owned(),
            |value| format!("{value:.2}% uptime"),
        );
        let name = component.label();
        let state = status.state.label();
        write!(
            rows,
            "<section class=\"component\"><h3>{name}</h3><span class=\"condition\">{state}</span>\
             <ol title=\"90 days of {name} status\">"
        )
        .expect("writing to a string");
        for day in &view.days {
            let date = &day.date;
            let state = day.states[&component];
            let class = state.class();
            let label = state.label();
            write!(
                rows,
                "<li class=\"{class}\" title=\"{date} UTC, {label}\">\
                         <span>{date} UTC, {label}</span></li>"
            )
            .expect("writing to a string");
        }
        write!(rows, "</ol><p>{uptime}</p></section>").expect("writing to a string");
    }
    let mut incidents = String::new();
    for incident in &view.incidents {
        let title = escape(&incident.title);
        let text = escape(&incident.text);
        let start = escape(&incident.start.to_string());
        let end = incident.end.map_or_else(
            || "Ongoing".to_owned(),
            |end| format!("<time>{}</time>", escape(&end.to_string())),
        );
        let components = incident
            .components
            .iter()
            .map(|component| component.label())
            .collect::<Vec<_>>()
            .join(", ");
        write!(incidents,
            "<article><h3>{title}</h3><p><time>{start}</time> to {end}</p><p>{components}</p><p>{text}</p></article>"
        ).expect("writing to a string");
    }
    let incidents = if incidents.is_empty() {
        "<p>No incidents reported.</p>"
    } else {
        &incidents
    };
    let style = include_str!("status.css");
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta http-equiv=\"refresh\" content=\"60\"><title>Contest Keeper status</title><style>{style}</style>\
         </head><body><main><p class=\"brand\">Contest Keeper status</p><h1 class=\"{class}\">{headline}</h1>\
         <h2>90-day history</h2>{rows}\
         <p class=\"key\"><b class=\"ok\"></b>Operational <b class=\"delayed\"></b>Degraded \
         <b class=\"outage\"></b>Outage <b class=\"idle\"></b>No data</p>\
         <h2>Incidents</h2>{incidents}</main></body></html>"
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_hour_says_the_worst_that_happened_in_it() {
        let status = Status::new(None);
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let earlier = now - time::Duration::hours(2);
        status.count(earlier, Outcome::Delivered);
        status.count(earlier, Outcome::Queued);
        status.count(now, Outcome::Delivered);
        let latest: Vec<&str> = status
            .shown(now)
            .into_iter()
            .rev()
            .take(3)
            .map(|(_, state)| state)
            .collect();
        assert_eq!(latest, ["ok", "idle", "delayed"]);
        let view = status.view(now, true);
        assert_eq!(view.days.len(), 90);
        assert_eq!(
            view.days[89].states[&Component::StickReports],
            Condition::Delayed
        );
        assert_eq!(
            view.components[&Component::StickReports].uptime_percent,
            Some(50.0)
        );
        assert!(render(&status.view(now, false)).contains("Major outage"));
        assert!(render(&view).contains("All systems operational"));
        status.count(now, Outcome::Refused);
        assert_eq!(
            status.shown(now).last().map(|(_, state)| *state),
            Some("outage")
        );
        assert!(render(&status.view(now, true)).contains("Partial outage"));
    }
}
