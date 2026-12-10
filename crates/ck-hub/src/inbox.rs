//! Messages that waited in an Azure Service Bus queue while the Hub could not be reached. The
//! proxy in front of the Hub puts them there; the Hub takes them out here, over the queue's REST
//! interface, signed in with its managed identity.
//!
//! The queue is trusted for when and where a message arrived. Only the proxy's identity may
//! send to it, and every message still needs the stick's signature.

use crate::lock::Locked;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::stick_sessions::SessionHeaders;
use ck_protocol::{
    HEARTBEAT_PATH, KEY_HEADER, SECRET_ID_HEADER, SIGNATURE_HEADER, SIGNATURE_VERSION_HEADER,
    STICK_HEADER,
};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use ureq::http::HeaderMap;

use crate::delegation::identity_token;
use crate::hub::{Hub, Rejection};
use crate::routes::{EVENTS_PATH, MAX_BODY_BYTES, MAX_EVENT_BYTES, event_body_fits};

/// The properties the proxy adds to a message, next to the stick's own two headers.
const PATH_PROPERTY: &str = "ck-path";
const TIME_PROPERTY: &str = "ck-received-at";
const NETWORK_PROPERTY: &str = "ck-source-network";

/// How long one request for a message waits for one to arrive.
const WAIT_SECONDS: u64 = 30;
/// The identity endpoint keeps its tokens for hours; asking again this often is cheap.
const TOKEN_LIFETIME: Duration = Duration::from_secs(600);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(300);
/// The longest wait while a message is held: well inside the shortest lock a queue is given.
const LAST_HELD_RETRY: Duration = Duration::from_secs(20);

/// The queue, for the Hub that takes messages out and for the proxy that puts them in, so both
/// name the properties the same way.
pub struct Inbox {
    /// `https://<namespace>.servicebus.windows.net/<queue>`.
    queue: String,
    identity: String,
    identity_header: String,
    client_id: Option<String>,
    agent: ureq::Agent,
    token: Mutex<Option<(String, Instant)>>,
}

impl Inbox {
    /// `queue` is the queue's address; `identity` and `identity_header` are what Container Apps
    /// sets in `IDENTITY_ENDPOINT` and `IDENTITY_HEADER`.
    #[must_use]
    pub fn new(
        queue: &str,
        identity: String,
        identity_header: String,
        client_id: Option<String>,
    ) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(WAIT_SECONDS + 15)))
            .http_status_as_error(false)
            // A redirect would carry the token elsewhere.
            .max_redirects(0)
            .build()
            .into();
        Self {
            queue: queue.trim_end_matches('/').to_owned(),
            identity,
            identity_header,
            client_id,
            agent,
            token: Mutex::new(None),
        }
    }

    /// Puts a stick's message in the queue, as the proxy does when the Hub cannot take it. `Ok`
    /// only when the queue says it has it. `wait` bounds the whole request: the stick is waiting.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(
        &self,
        path: &str,
        stick: &str,
        signature: &str,
        session: &SessionHeaders,
        received_at: OffsetDateTime,
        network: Option<IpAddr>,
        body: &[u8],
        wait: Duration,
    ) -> Result<(), String> {
        let token = self.token()?;
        let received_at = received_at
            .format(&Rfc3339)
            .map_err(|_| "the time cannot be written".to_owned())?;
        let mut request = self
            .agent
            .post(format!("{}/messages", self.queue))
            .header("Authorization", &format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            // The queue keeps a text property only when it comes in quotes.
            .header(PATH_PROPERTY, &format!("\"{path}\""))
            .header(TIME_PROPERTY, &format!("\"{received_at}\""))
            .header(STICK_HEADER, &format!("\"{stick}\""))
            .header(SIGNATURE_HEADER, &format!("\"{signature}\""));
        if let Some(network) = network {
            request = request.header(NETWORK_PROPERTY, &format!("\"{network}\""));
        }
        for (name, value) in [
            (SECRET_ID_HEADER, &session.secret),
            (KEY_HEADER, &session.key),
            (SIGNATURE_VERSION_HEADER, &session.version),
        ] {
            if let Some(value) = value {
                let text = serde_json::to_string(value)
                    .map_err(|_| "a signature header cannot be written".to_owned())?;
                request = request.header(name, text);
            }
        }
        let response = request
            .config()
            .timeout_global(Some(wait))
            .build()
            .send(body)
            .map_err(|_| "the queue cannot be reached".to_owned())?;
        match response.status().as_u16() {
            201 => Ok(()),
            status => Err(self.refused(status)),
        }
    }

    /// Takes messages out of the queue for as long as the program runs, from a thread of its own.
    ///
    /// # Errors
    /// When the thread cannot be started.
    pub fn start(self: Arc<Self>, hub: Arc<Hub>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("inbox".into())
            .spawn(move || {
                let mut retry = FIRST_RETRY;
                loop {
                    match self.take_one(&hub) {
                        Ok(_) => retry = FIRST_RETRY,
                        Err(reason) => {
                            tracing::error!("the queue is not being emptied: {reason}");
                            std::thread::sleep(retry);
                            retry = (retry * 2).min(LAST_RETRY);
                        }
                    }
                }
            })
            .map(|_| ())
    }

    /// Hands the oldest waiting message to the Hub and removes it. `false` when none is waiting.
    /// While the Hub cannot keep the message, it stays held here and no other one is taken.
    ///
    /// shortcut: one message at a time keeps their order; take several at once when a long outage's
    /// backlog drains too slowly.
    ///
    /// # Errors
    /// When the queue cannot be used. A message not yet removed comes back when its lock ends.
    pub fn take_one(&self, hub: &Hub) -> Result<bool, String> {
        let token = self.token()?;
        let mut response = self
            .agent
            .post(format!(
                "{}/messages/head?timeout={WAIT_SECONDS}",
                self.queue
            ))
            .header("Authorization", &format!("Bearer {token}"))
            .send_empty()
            .map_err(|_| "the queue cannot be reached".to_owned())?;
        match response.status().as_u16() {
            201 => {}
            204 => return Ok(false),
            status => return Err(self.refused(status)),
        }
        let headers = response.headers().clone();
        let lock = property(&headers, "location")
            // The token goes with the removal, so only to the queue it came from.
            .filter(|address| address.starts_with(&format!("{}/messages/", self.queue)))
            .ok_or("the queue named no usable lock address")?;
        let events = property(&headers, PATH_PROPERTY).as_deref() == Some(EVENTS_PATH);
        let limit = if events {
            MAX_EVENT_BYTES
        } else {
            MAX_BODY_BYTES
        };
        let body = response
            .body_mut()
            .with_config()
            .limit(limit as u64)
            .read_to_vec();
        match body {
            Ok(body) if !events || event_body_fits(&body) => {
                self.hold(&lock, FIRST_RETRY, || deliver(hub, &headers, &body))?;
            }
            // It can never be accepted, and left in place it would block the ones behind it.
            Ok(_) | Err(ureq::Error::BodyExceedsLimit(_)) => {
                // Dropping loses data, so say whose message it was and how large it can be.
                let stick = property(&headers, STICK_HEADER);
                tracing::warn!(
                    stick = stick.as_deref().unwrap_or("unknown"),
                    limit,
                    events,
                    "a queued message is too large and is dropped"
                );
            }
            Err(_) => return Err("a queued message cannot be read".to_owned()),
        }
        let removed = self
            .agent
            .delete(&lock)
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(|_| "the queue cannot be reached".to_owned())?;
        match removed.status().as_u16() {
            200 => Ok(true),
            status => Err(self.refused(status)),
        }
    }

    /// Repeats `give` until it succeeds, renewing the message's lock between tries. Letting go
    /// instead would let later messages overtake this one, and every new lock counts towards the
    /// limit at which the queue sets a message aside for good.
    fn hold(
        &self,
        lock: &str,
        mut wait: Duration,
        mut give: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        while let Err(reason) = give() {
            tracing::error!("{reason}; trying again");
            std::thread::sleep(wait);
            wait = (wait * 2).min(LAST_HELD_RETRY);
            let token = self.token()?;
            let renewed = self
                .agent
                .post(lock)
                .header("Authorization", &format!("Bearer {token}"))
                .send_empty()
                .map_err(|_| "the queue cannot be reached".to_owned())?;
            if renewed.status().as_u16() != 200 {
                return Err(self.refused(renewed.status().as_u16()));
            }
        }
        Ok(())
    }

    /// A token for the storage the status history is kept in. Asked for each time: once a minute
    /// at most.
    pub(crate) fn storage_token(&self) -> Result<String, String> {
        identity_token(
            &self.agent,
            &self.identity,
            &self.identity_header,
            self.client_id.as_deref(),
            "https://storage.azure.com/",
        )
    }

    fn refused(&self, status: u16) -> String {
        if status == 401 {
            *self.token.locked() = None;
        }
        format!("the queue answered {status}")
    }

    pub(crate) fn token(&self) -> Result<String, String> {
        let mut kept = self.token.locked();
        if let Some((token, since)) = kept.as_ref()
            && since.elapsed() < TOKEN_LIFETIME
        {
            return Ok(token.clone());
        }
        let token = identity_token(
            &self.agent,
            &self.identity,
            &self.identity_header,
            self.client_id.as_deref(),
            "https://servicebus.azure.net",
        )?;
        *kept = Some((token.clone(), Instant::now()));
        Ok(token)
    }
}

const MANAGEMENT: &str = "https://management.azure.com/";
const QUEUE_CHECK_EVERY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct QueueCounts {
    #[serde(rename(deserialize = "activeMessageCount"))]
    depth: u64,
    #[serde(rename(deserialize = "deadLetterMessageCount"))]
    dead_letter: u64,
}

pub(crate) struct QueueProbe {
    inbox: Arc<Inbox>,
    url: Option<String>,
    checked: Mutex<Option<(Instant, Option<QueueCounts>)>>,
    /// Set while one viewer asks Azure, so the others read the last value instead of waiting.
    checking: AtomicBool,
}

impl QueueProbe {
    pub(crate) fn new(inbox: Arc<Inbox>, resource_id: Option<&str>) -> Self {
        Self {
            inbox,
            url: resource_id.and_then(queue_management_url),
            checked: Mutex::default(),
            checking: AtomicBool::new(false),
        }
    }

    pub(crate) fn counts(&self) -> Option<QueueCounts> {
        let url = self.url.as_deref()?;
        // Share one successful or failed check across health viewers.
        let last = *self.checked.locked();
        if let Some((at, counts)) = last
            && at.elapsed() < QUEUE_CHECK_EVERY
        {
            return counts;
        }
        // The Azure calls take seconds when Azure is slow: only one viewer makes them, and the lock
        // is not held meanwhile.
        if self.checking.swap(true, Ordering::AcqRel) {
            return last.and_then(|(_, counts)| counts);
        }
        // Another viewer may have refreshed between our read and the swap.
        if let Some((at, counts)) = *self.checked.locked()
            && at.elapsed() < QUEUE_CHECK_EVERY
        {
            self.checking.store(false, Ordering::Release);
            return counts;
        }
        let counts = self.read_counts(url);
        *self.checked.locked() = Some((Instant::now(), counts));
        self.checking.store(false, Ordering::Release);
        counts
    }

    fn read_counts(&self, url: &str) -> Option<QueueCounts> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2)))
            // A redirect would carry the identity header or token to another host.
            .max_redirects(0)
            .build()
            .into();
        let token = identity_token(
            &agent,
            &self.inbox.identity,
            &self.inbox.identity_header,
            self.inbox.client_id.as_deref(),
            MANAGEMENT,
        )
        .ok()?;
        let mut response = agent
            .get(url)
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(64 * 1024)
            .read_to_string()
            .ok()?;
        parse_queue_counts(&body)
    }
}

fn queue_management_url(resource_id: &str) -> Option<String> {
    let resource_id = resource_id.strip_prefix('/')?;
    let parts: Vec<_> = resource_id.split('/').collect();
    let [
        "subscriptions",
        subscription,
        "resourceGroups",
        group,
        "providers",
        "Microsoft.ServiceBus",
        "namespaces",
        namespace,
        "queues",
        queue,
    ] = parts.as_slice()
    else {
        return None;
    };
    // Only a resource path is accepted, so the ARM token stays on its intended endpoint.
    [subscription, group, namespace, queue]
        .into_iter()
        .all(|part| {
            !part.is_empty()
                && !matches!(*part, "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
        .then(|| format!("{MANAGEMENT}{resource_id}?api-version=2024-01-01"))
}

fn parse_queue_counts(body: &str) -> Option<QueueCounts> {
    #[derive(serde::Deserialize)]
    struct Queue {
        properties: Properties,
    }

    #[derive(serde::Deserialize)]
    struct Properties {
        #[serde(rename = "countDetails")]
        count_details: QueueCounts,
    }

    Some(
        serde_json::from_str::<Queue>(body)
            .ok()?
            .properties
            .count_details,
    )
}

/// A header of the answer. The queue returns a text property as a JSON string, in which a `/` comes
/// back as `\/`; anything that is not one is taken as it is.
fn property(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?;
    Some(serde_json::from_str(value).unwrap_or_else(|_| value.to_owned()))
}

fn queued_session_headers(headers: &HeaderMap) -> SessionHeaders {
    SessionHeaders::read(|name| {
        // Keep malformed metadata present so verification does not read it as legacy.
        property(headers, name).or_else(|| headers.contains_key(name).then(String::new))
    })
}

/// Gives one message to the Hub. `Ok` means it is finished with: kept, already there, or never
/// going to be accepted. `Err` means it must stay in the queue.
fn deliver(hub: &Hub, headers: &HeaderMap, body: &[u8]) -> Result<(), String> {
    let path = property(headers, PATH_PROPERTY);
    let stick = property(headers, STICK_HEADER);
    let signature = property(headers, SIGNATURE_HEADER);
    let received_at = property(headers, TIME_PROPERTY)
        .and_then(|text| OffsetDateTime::parse(&text, &Rfc3339).ok());
    let (Some(path), Some(received_at)) = (path, received_at) else {
        tracing::warn!("a queued message without its address or time is dropped");
        return Ok(());
    };
    let (stick, signature) = (stick.as_deref(), signature.as_deref());
    let session = queued_session_headers(headers);
    let result = match path.as_str() {
        HEARTBEAT_PATH => {
            let network = property(headers, NETWORK_PROPERTY)
                .and_then(|value| value.parse().ok())
                .map(crate::source::heartbeat_network);
            hub.replay_heartbeat_with(stick, signature, body, received_at, &session, network)
        }
        EVENTS_PATH => hub.replay_event_with(stick, signature, body, received_at, &session),
        _ => {
            tracing::warn!(
                path,
                "a queued message for an address the queue does not serve is dropped"
            );
            return Ok(());
        }
    };
    // Every other answer would be the same next time. The Hub has already logged it.
    match result {
        Err(Rejection::Unavailable) => Err("the Hub cannot keep a queued message now".to_owned()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn the_queue_preserves_legacy_and_tagged_signature_versions() {
        let domain = ck_protocol::EVENT_SIGNATURE_DOMAIN;
        let mut headers = HeaderMap::new();
        assert_eq!(
            queued_session_headers(&headers).domain(domain),
            Ok(b"".as_slice())
        );
        headers.insert(
            ureq::http::HeaderName::from_static("x-ck-signature-version"),
            ureq::http::HeaderValue::from_static("\"2\""),
        );
        assert_eq!(queued_session_headers(&headers).domain(domain), Ok(domain));
    }

    #[test]
    fn a_malformed_queued_signature_version_cannot_fall_back_to_legacy() {
        let mut headers = HeaderMap::new();
        headers.insert(
            ureq::http::HeaderName::from_static("x-ck-signature-version"),
            ureq::http::HeaderValue::from_bytes(&[0x80]).expect("header bytes"),
        );
        let session = queued_session_headers(&headers);
        assert!(session.domain(ck_protocol::EVENT_SIGNATURE_DOMAIN).is_err());
    }

    #[test]
    fn a_message_the_hub_cannot_keep_stays_locked_until_it_can() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let server = std::thread::spawn(move || {
            let answers = [r#"{"access_token":"t"}"#, "", ""];
            answers.map(|body| {
                let (stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                reader.read_line(&mut first).expect("request line");
                let mut line = String::new();
                while line != "\r\n" {
                    line.clear();
                    reader.read_line(&mut line).expect("header");
                }
                write!(
                    reader.into_inner(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .expect("answer");
                first
            })
        });
        let inbox = Inbox::new(&base, format!("{base}/token"), "header".to_owned(), None);

        let mut tries = 0;
        let held = inbox.hold(&format!("{base}/messages/1/lock"), Duration::ZERO, || {
            tries += 1;
            if tries < 3 {
                Err("not now".to_owned())
            } else {
                Ok(())
            }
        });

        assert_eq!(held, Ok(()));
        let seen = server.join().expect("server");
        for renewal in &seen[1..] {
            assert!(renewal.starts_with("POST /messages/1/lock "), "{renewal}");
        }
    }
}

#[cfg(test)]
mod health_tests {
    use super::{QueueCounts, parse_queue_counts, queue_management_url};

    #[test]
    fn queue_depth_uses_the_active_count_and_keeps_missing_values_unavailable() {
        assert_eq!(
            parse_queue_counts(
                r#"{"properties":{"messageCount":9,"countDetails":{"activeMessageCount":2,"deadLetterMessageCount":7}}}"#
            ),
            Some(QueueCounts {
                depth: 2,
                dead_letter: 7
            })
        );
        assert_eq!(
            parse_queue_counts(r#"{"properties":{"countDetails":{"activeMessageCount":0}}}"#),
            None
        );
        assert_eq!(
            parse_queue_counts(r#"{"properties":{"messageCount":0}}"#),
            None
        );
    }

    #[test]
    fn queue_resource_ids_only_form_urls_on_the_management_endpoint() {
        let id = "/subscriptions/sub/resourceGroups/group/providers/Microsoft.ServiceBus/namespaces/ns/queues/inbox";
        assert_eq!(
            queue_management_url(id),
            Some(format!(
                "https://management.azure.com{id}?api-version=2024-01-01"
            ))
        );
        for invalid in [
            format!("{id}?other=1"),
            format!("{id}/.."),
            "//elsewhere.example/q".to_owned(),
        ] {
            assert!(queue_management_url(&invalid).is_none());
        }
    }
}
