//! The proxy in front of the Hub (`ck-hub ingress`). It passes every request on. When the Hub
//! cannot take a heartbeat or an event, it puts the message in the queue and tells the stick it is
//! accepted; the Hub takes it from there later. It also serves the status page, which therefore
//! stays up when the Hub does not.

use crate::lock::Locked;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use ck_protocol::{HEARTBEAT_PATH, SIGNATURE_HEADER, STICK_HEADER, StickId};
use time::OffsetDateTime;
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::inbox::Inbox;
use crate::judge::JudgeKind;
use crate::routes::{EVENTS_PATH, event_body_fits, report_limit, streamed};
use crate::source::{CLIENT_ADDRESS, INGRESS_SECRET, PUBLIC_HOST, source_of};
use crate::status::{
    Component, Condition, INCIDENTS_ROUTE, MAX_INCIDENT_BYTES, Outcome, PROBE_HEADER, Status,
};

/// A stick gives up after 5 seconds, so the Hub and then the queue must answer inside that.
const HUB_WAIT_FOR_REPORT: Duration = Duration::from_secs(3);
const QUEUE_WAIT: Duration = Duration::from_millis(1500);
/// Every request holds a thread while it waits, so a hung Hub must not keep them long. A chunk of a
/// recording, which the Hub also has to store, may take longer. Cloudflare gives up on an answer after
/// 100 seconds, and the stick after 90, so no wait is longer than that.
const HUB_WAIT: Duration = Duration::from_secs(30);
const HUB_WAIT_FOR_CHUNK: Duration = Duration::from_secs(90);
// A document finalization answers 202 and goes on in the background when it takes longer.
const HUB_WAIT_FOR_DOCUMENT: Duration = Duration::from_secs(90);
/// The legacy Hub status probe gives a sleeping Hub time to wake up.
const HUB_WAIT_FOR_STATUS: Duration = Duration::from_secs(20);
/// Component probes run in the background with their own shorter timeout.
const COMPONENT_WAIT: Duration = Duration::from_secs(2);
/// The largest body the Hub takes is a profile with its wallpaper, under 8 MiB.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// The most the Hub answers to a stick's report: the commands waiting for it.
const MAX_REPORT_ANSWER_BYTES: u64 = 1024 * 1024;
/// How long an answer may take to arrive once it has started: a zip of all a stick's recordings.
const ANSWER_WAIT: Duration = Duration::from_secs(3600);
/// How long a request may wait for room for its body, and then take to send it. A client that sends
/// slowly holds that room, so neither is endless. A report's are inside the stick's 5 seconds.
const REPORT_BODY_WAIT: Duration = Duration::from_secs(2);
const ROOM_WAIT: Duration = Duration::from_secs(30);
const BODY_WAIT: Duration = Duration::from_secs(300);
/// Room of their own for reports, so large uploads cannot keep them out, in KiB.
const REPORT_BUDGET_KIB: u32 = 16 * 1024;
/// How much of the memory request bodies may use at once, in KiB.
const BODY_BUDGET_KIB: u32 = 64 * 1024;
/// Messages one address may have queued in a minute: 500 sticks behind one venue's address send
/// about 5000. It stops one source from filling the queue while the Hub is down.
const MAX_QUEUED_PER_ADDRESS: u32 = 12_000;
/// Headers about one connection, which a proxy does not pass on.
const CONNECTION_HEADERS: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "expect",
];

pub struct Ingress {
    /// The Hub's own address.
    hub: String,
    queue: Inbox,
    secret: String,
    agent: ureq::Agent,
    bodies: Semaphore,
    report_bodies: Semaphore,
    /// Per client address: when the current minute started and what it queued in it.
    queued: Mutex<HashMap<String, (Instant, u32)>>,
    pub(crate) status: Status,
}

impl Ingress {
    /// Reads the kept status history and starts saving it. Blocks while it does.
    #[must_use]
    pub fn start(hub: &str, queue: Inbox, secret: String, status_url: Option<String>) -> Arc<Self> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // A redirect is the client's to follow.
            .max_redirects(0)
            .build()
            .into();
        // The first message of an outage should not wait for a token as well.
        if let Err(reason) = queue.token() {
            tracing::error!("no token for the queue yet: {reason}");
        }
        let ingress = Arc::new(Self {
            hub: hub.trim_end_matches('/').to_owned(),
            queue,
            secret,
            agent,
            bodies: Semaphore::new(BODY_BUDGET_KIB as usize),
            report_bodies: Semaphore::new(REPORT_BUDGET_KIB as usize),
            queued: Mutex::new(HashMap::new()),
            status: Status::new(status_url),
        });
        ingress.status.load(&ingress.queue);
        ingress.status.incidents.load(&ingress.queue);
        let saver = Arc::clone(&ingress);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(60));
                saver.watch();
                saver.save_status();
                // Retry only: once the document is loaded this does nothing (the ingress has one replica).
                saver.status.incidents.load(&saver.queue);
            }
        });
        ingress
    }

    /// Records the Hub and the other components without anyone viewing the page, so an outage at night
    /// is in the history and the uptime is not biased toward "up". Page views still observe too.
    fn watch(&self) {
        if let Ok(_one_probe) = self.status.component_probe.try_lock() {
            let up = self.hub_answers();
            self.status.observe(
                OffsetDateTime::now_utc(),
                Component::Hub,
                if up { Condition::Ok } else { Condition::Outage },
            );
            self.observe_components();
        }
    }

    /// Keeps the status history, when it changed.
    pub fn save_status(&self) {
        self.status.save(&self.queue);
    }

    /// Whether the Hub answers now. Its page needs no database, so asking does not wake one.
    pub(crate) fn hub_answers(&self) -> bool {
        self.agent
            .get(format!("{}/", self.hub))
            .config()
            .timeout_global(Some(HUB_WAIT_FOR_STATUS))
            .build()
            .call()
            .is_ok_and(|answer| answer.status().is_success())
    }

    pub(crate) fn observe_components(&self) {
        let now = OffsetDateTime::now_utc();
        let ask = |url: &str, private: bool| {
            let mut request = self
                .agent
                .get(url)
                .config()
                .timeout_global(Some(COMPONENT_WAIT))
                .build();
            if private {
                request = request.header(PROBE_HEADER, &self.secret);
            }
            request.call()
        };
        let probe = |url: &str, private| ask(url, private).ok().map(|answer| answer.status());
        let dependency =
            |name| match probe(&format!("{}/api/v1/status/probes/{name}", self.hub), true) {
                Some(StatusCode::OK) => Condition::Ok,
                Some(StatusCode::NO_CONTENT) => Condition::Idle,
                _ => Condition::Outage,
            };
        let judge = |url: &str, kind| {
            ask(url, false)
                .ok()
                .filter(|answer| answer.status() == StatusCode::OK)
                .and_then(|answer| {
                    answer
                        .into_body()
                        .with_config()
                        .limit(32 * 1024)
                        .read_to_string()
                        .ok()
                })
                .is_some_and(|body| judge_reply_is_valid(kind, &body))
        };
        let judge_reads = match (
            judge(
                "https://codeforces.com/api/contest.status?contestId=2000&from=1&count=1",
                JudgeKind::Codeforces,
            ),
            judge(
                "https://vjudge.net/status/data?draw=1&start=0&length=1&contestId=0",
                JudgeKind::Vjudge,
            ),
        ) {
            (true, true) => Condition::Ok,
            (false, false) => Condition::Outage,
            _ => Condition::Delayed,
        };
        for (component, condition) in [
            (
                Component::StickReports,
                if probe(&format!("{}/healthz", self.hub), false) == Some(StatusCode::OK) {
                    Condition::Ok
                } else {
                    Condition::Delayed
                },
            ),
            (Component::RecordingUploads, dependency("recordings")),
            (Component::JudgeReads, judge_reads),
            (Component::Downloads, dependency("downloads")),
            (
                Component::Website,
                if probe("https://contestkeeper.com/", false) == Some(StatusCode::OK) {
                    Condition::Ok
                } else {
                    Condition::Outage
                },
            ),
        ] {
            self.status.observe(now, component, condition);
        }
    }

    fn edit_incidents(&self, target: &str, headers: &HeaderMap, body: &[u8]) -> Response {
        let is_json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
            });
        if !is_json {
            return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
        }
        match self.send_on(&Method::PUT, target, headers, &[], HUB_WAIT, true) {
            Ok(answer) if answer.status() == StatusCode::NO_CONTENT => {}
            Ok(answer) => return answer,
            Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
        }
        self.status
            .incidents
            .replace(
                &self.queue,
                body,
                headers.get(crate::status::INCIDENTS_REVISION),
            )
            .into_response()
    }

    fn may_queue(&self, address: &str) -> bool {
        let mut queued = self.queued.locked();
        let now = Instant::now();
        queued.retain(|_, (since, _)| now.duration_since(*since) < Duration::from_secs(60));
        let (_, count) = queued.entry(address.to_owned()).or_insert((now, 0));
        *count += 1;
        *count <= MAX_QUEUED_PER_ADDRESS
    }

    /// `whole` bounds everything, as for a report. Otherwise `wait` bounds each step up to the start
    /// of the answer, which may then take long.
    fn send_on(
        &self,
        method: &Method,
        target: &str,
        headers: &HeaderMap,
        body: &[u8],
        wait: Duration,
        whole: bool,
    ) -> Result<Response, ureq::Error> {
        let mut request = ureq::http::Request::builder()
            .method(method.clone())
            .uri(format!("{}{target}", self.hub));
        for (name, value) in headers {
            request = request.header(name, value);
        }
        // A request without a body must not announce one.
        let answer = if body.is_empty() && matches!(*method, Method::GET | Method::HEAD) {
            self.run(request.body(())?, wait, whole)?
        } else {
            self.run(request.body(body)?, wait, whole)?
        };
        let (mut parts, mut answer) = answer.into_parts();
        strip(&mut parts.headers);
        let body = if whole {
            // A report's answer is read before it is trusted: one that never finishes means the Hub
            // did not take the report, which is then queued.
            Body::from(
                answer
                    .with_config()
                    .limit(MAX_REPORT_ANSWER_BYTES)
                    .read_to_vec()?,
            )
        } else {
            // Handed on as it arrives, so a large recording never sits in memory.
            let mut answer = answer.into_reader();
            streamed(move |out| std::io::copy(&mut answer, out).map(|_| ()))
        };
        Ok(Response::from_parts(parts, body))
    }

    fn run(
        &self,
        request: ureq::http::Request<impl ureq::AsSendBody>,
        wait: Duration,
        whole: bool,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let request = self.agent.configure_request(request);
        let request = if whole {
            request.timeout_global(Some(wait))
        } else {
            request
                .timeout_resolve(Some(wait))
                .timeout_connect(Some(wait))
                .timeout_send_request(Some(wait))
                .timeout_send_body(Some(wait))
                .timeout_recv_response(Some(wait))
                .timeout_recv_body(Some(ANSWER_WAIT))
        };
        self.agent
            .run(request.allow_non_standard_methods(true).build())
    }

    /// Passes one request on, and queues it when it is a report the Hub cannot take now.
    fn pass(
        &self,
        method: &Method,
        path: &str,
        target: &str,
        headers: &HeaderMap,
        body: &[u8],
        address: &str,
    ) -> Response {
        let report = *method == Method::POST && (path == HEARTBEAT_PATH || path == EVENTS_PATH);
        let wait = if report {
            HUB_WAIT_FOR_REPORT
        } else if *method == Method::PUT && path.starts_with("/api/v1/recordings/") {
            HUB_WAIT_FOR_CHUNK
        } else if *method == Method::POST && is_document_completion(path) {
            HUB_WAIT_FOR_DOCUMENT
        } else {
            HUB_WAIT
        };
        let received_at = OffsetDateTime::now_utc();
        let answer = self.send_on(method, target, headers, body, wait, report);
        if matches!(*method, Method::PUT | Method::POST)
            && (path == "/api/v1/recordings" || path.starts_with("/api/v1/recordings/"))
            && let Some(condition) = match &answer {
                Ok(response) if response.status().is_success() => Some(Condition::Ok),
                Ok(response) if !response.status().is_server_error() => None,
                _ => Some(Condition::Outage),
            }
        {
            self.status
                .observe(received_at, Component::RecordingUploads, condition);
        }
        let down = answer
            .as_ref()
            .map_or(true, |answer| !hub_answered(answer.status()));
        let unreachable = || (StatusCode::BAD_GATEWAY, "the Hub cannot be reached").into_response();
        if !report {
            // A person who opened a page while the Hub wakes up gets a page that tries again.
            let page = *method == Method::GET
                && headers
                    .get(header::ACCEPT)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|accept| accept.contains("text/html"));
            let gone = answer
                .as_ref()
                .map_or(true, |a| matches!(a.status().as_u16(), 502..=504));
            if page && gone {
                return waking_page();
            }
            return answer.unwrap_or_else(|_| unreachable());
        }
        if !down {
            self.status.count(received_at, Outcome::Delivered);
            return answer.unwrap_or_else(|_| unreachable());
        }
        // Only what looks like a stick's report goes in: the Hub still checks the signature.
        let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
        let stick = text(STICK_HEADER).filter(|id| StickId::parse(id).is_ok());
        let signature = text(SIGNATURE_HEADER)
            .filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()));
        let (Some(stick), Some(signature)) = (stick, signature) else {
            return answer.unwrap_or_else(|_| unreachable());
        };
        if !self.may_queue(address) {
            return (StatusCode::TOO_MANY_REQUESTS, "too many messages").into_response();
        }
        match self.queue.put(
            path,
            stick,
            signature,
            &crate::routes::session_headers(headers),
            received_at,
            (path == HEARTBEAT_PATH)
                .then(|| crate::source::ingress_network(address))
                .flatten(),
            body,
            QUEUE_WAIT,
        ) {
            // The stick drops its copy at this answer, so it is given only once the queue has it.
            Ok(()) => {
                self.status.count(received_at, Outcome::Queued);
                (
                    StatusCode::ACCEPTED,
                    [(header::CONTENT_TYPE, "application/json")],
                    "{}",
                )
                    .into_response()
            }
            Err(reason) => {
                tracing::error!(stick, "a report could not be queued: {reason}");
                self.status.count(received_at, Outcome::Refused);
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the Hub cannot take this now",
                )
                    .into_response()
            }
        }
    }
}

fn waking_page() -> Response {
    (
        StatusCode::BAD_GATEWAY,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
        ],
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta http-equiv=\"refresh\" content=\"5\"><title>Keeper Hub is starting</title>\
         <style>:root{color-scheme:light dark}body{font:16px system-ui,sans-serif;text-align:center;\
         padding:20vh 16px}</style></head><body><h1>Keeper Hub is starting</h1>\
         <p>This can take up to a minute. The page tries again by itself.</p>\
         <p><a href=\"\">Try now</a></p></body></html>",
    )
        .into_response()
}

/// Whether this is something the Hub says to a report. Anything else means it did not take it: Azure
/// answers 404 for a Hub that is stopped, and 502 to 504 for one that cannot be reached.
fn hub_answered(status: StatusCode) -> bool {
    status.is_success() || matches!(status.as_u16(), 400 | 401 | 409 | 413 | 429)
}

fn judge_reply_is_valid(kind: JudgeKind, body: &str) -> bool {
    match kind {
        JudgeKind::Codeforces => crate::codeforces::parse_status(body).is_ok(),
        JudgeKind::Vjudge => {
            serde_json::from_str::<serde_json::Value>(body)
                .is_ok_and(|reply| reply.get("error").is_none_or(serde_json::Value::is_null))
                && crate::vjudge::parse_page(body, None).is_ok()
        }
    }
}

/// Drops the headers about the connection, the ones the sender names included.
fn strip(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in CONNECTION_HEADERS {
        headers.remove(name);
    }
}

async fn forward(State(ingress): State<Arc<Ingress>>, request: Request) -> Response {
    let incident_edit = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| path.as_str() == INCIDENTS_ROUTE);
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    let (parts, body) = request.into_parts();
    let address = source_of(&parts.headers, peer).0;
    let path = parts.uri.path().to_owned();
    let target = parts
        .uri
        .path_and_query()
        .map_or_else(|| path.clone(), |target| target.as_str().to_owned());
    let mut headers = parts.headers;
    let host = headers.remove(header::HOST);
    strip(&mut headers);
    headers.remove(header::CONTENT_LENGTH);
    headers.remove(PROBE_HEADER);
    // What the proxy says about the client replaces whatever the client said.
    headers.remove(PUBLIC_HOST);
    if let Some(host) = host {
        headers.insert(PUBLIC_HOST, host);
    }
    for (name, value) in [
        (INGRESS_SECRET, &ingress.secret),
        (CLIENT_ADDRESS, &address),
    ] {
        headers.remove(name);
        if let Ok(value) = value.parse() {
            headers.insert(name, value);
        }
    }

    // Reports share one memory budget. Unknown lengths reserve their full route limit.
    let events = parts.method == Method::POST && path == EVENTS_PATH;
    let (budget, limit, room_wait, body_wait) = if path == HEARTBEAT_PATH || path == EVENTS_PATH {
        let wait = REPORT_BODY_WAIT;
        let limit = report_limit(events);
        (&ingress.report_bodies, limit, wait, wait)
    } else if incident_edit {
        (&ingress.bodies, MAX_INCIDENT_BYTES, ROOM_WAIT, BODY_WAIT)
    } else {
        (&ingress.bodies, MAX_REQUEST_BYTES, ROOM_WAIT, BODY_WAIT)
    };
    let announced = axum::body::HttpBody::size_hint(&body)
        .upper()
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or(limit);
    if announced > limit {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let kib = u32::try_from(announced.div_ceil(1024)).unwrap_or(BODY_BUDGET_KIB);
    let Ok(Ok(_room)) = timeout(room_wait, budget.acquire_many(kib)).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let body: Bytes = match timeout(body_wait, axum::body::to_bytes(body, limit)).await {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    // Never queue a large report the Hub cannot accept while the Hub is down.
    if events && !event_body_fits(&body) {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let worker = Arc::clone(&ingress);
    let method = parts.method;
    tokio::task::spawn_blocking(move || {
        if incident_edit {
            worker.edit_incidents(&target, &headers, &body)
        } else {
            worker.pass(&method, &path, &target, &headers, &body, &address)
        }
    })
    .await
    .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
}

fn is_document_completion(path: &str) -> bool {
    path.strip_prefix("/api/v1/orgs/")
        .and_then(|tail| tail.split_once("/docs/"))
        .is_some_and(|(slug, tail)| {
            !slug.is_empty()
                && !slug.contains('/')
                && tail
                    .strip_suffix("/complete")
                    .is_some_and(ck_protocol::is_valid_sha256)
        })
}

/// Every request goes to the Hub, except the status page and its data.
pub fn ingress_router(ingress: Arc<Ingress>) -> Router {
    // The status page is answered here, not by the Hub, so it needs the Hub's noindex itself.
    let status = Router::new()
        .route("/status", get(crate::status::page))
        .route("/status.json", get(crate::status::data))
        .layer(axum::middleware::map_response(
            |mut response: Response| async {
                response.headers_mut().insert(
                    "x-robots-tag",
                    header::HeaderValue::from_static("noindex, nofollow"),
                );
                response
            },
        ));
    Router::new()
        .merge(status)
        .route(INCIDENTS_ROUTE, put(forward))
        .fallback(forward)
        .with_state(ingress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judge_http_success_still_needs_a_valid_api_reply() {
        assert!(judge_reply_is_valid(
            JudgeKind::Codeforces,
            r#"{"status":"OK","result":[]}"#
        ));
        assert!(!judge_reply_is_valid(
            JudgeKind::Codeforces,
            r#"{"status":"FAILED","result":[]}"#
        ));
        assert!(judge_reply_is_valid(JudgeKind::Vjudge, r#"{"data":[]}"#));
        assert!(!judge_reply_is_valid(
            JudgeKind::Vjudge,
            r#"{"data":[],"error":"Unavailable"}"#
        ));
        assert!(!judge_reply_is_valid(
            JudgeKind::Vjudge,
            "<html>Sign in</html>"
        ));
    }
}
