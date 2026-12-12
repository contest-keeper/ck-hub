//! The network history of a stick: what its proxy carried or refused, read from its network events.
//!
//! Only what an organizer can use is shown: the pages that were opened, the forms that were sent,
//! and the requests the proxy refused. The files a page loads, the tunnels and what the browser
//! asks for in the background are counted as hidden, and the same request repeated is one line.
//!
//! The payload of such an event is `{"entries": [...]}`. Its shape is fixed by the stick, so it is
//! read loosely here: a field that is missing or of another type is left empty.

use std::collections::{HashMap, HashSet};

use ck_protocol::EventKind;
use serde::Serialize;
use serde_json::Value;

use crate::store::StoredEvent;

/// The newest requests that are listed one by one. The totals and the sites count all of them.
const MAX_ENTRIES: usize = 500;
const MAX_HOSTS: usize = 100;

#[derive(Debug, Serialize, PartialEq)]
pub struct NetworkView {
    /// The requests that are shown, repeats counted.
    pub requests: usize,
    /// Requests that are left out: files a page loads, tunnels, browser background traffic.
    pub hidden: usize,
    /// Refused by the proxy: the site is not one the contest allows.
    pub blocked: usize,
    pub bytes: u64,
    /// The busiest sites first.
    pub hosts: Vec<HostView>,
    /// Newest first.
    pub entries: Vec<EntryView>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct HostView {
    pub host: String,
    pub requests: usize,
    pub blocked: usize,
    pub bytes: u64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct EntryView {
    /// Seconds since 1970, by the stick's clock.
    pub t: i64,
    pub method: String,
    pub host: String,
    pub path: String,
    pub status: u64,
    pub result: String,
    pub bytes: u64,
    pub ms: u64,
    #[serde(rename = "type")]
    pub content_type: String,
    pub blocked: bool,
    pub boot: String,
    /// How many times the same request was made.
    pub count: usize,
}

fn text(entry: &Value, key: &str) -> String {
    field(entry, key).to_owned()
}

/// A text field cut to 200 characters, without a copy.
fn field<'a>(entry: &'a Value, key: &str) -> &'a str {
    let text = entry.get(key).and_then(Value::as_str).unwrap_or("");
    text.char_indices()
        .nth(200)
        .map_or(text, |(at, _)| &text[..at])
}

/// The site without its port, so a tunnel to `site:443` and a request to `site` count together.
fn site(host: &str) -> String {
    let host = host.to_lowercase();
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            name.to_owned()
        }
        _ => host,
    }
}

fn number(entry: &Value, key: &str) -> u64 {
    entry.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn entry_of(entry: &Value, boot: &str) -> EntryView {
    let result = text(entry, "result");
    let status = number(entry, "status");
    EntryView {
        t: entry.get("t").and_then(Value::as_i64).unwrap_or(0),
        method: text(entry, "method"),
        host: site(&text(entry, "host")),
        path: text(entry, "path"),
        blocked: refused(&result, status),
        status,
        result,
        bytes: number(entry, "bytes"),
        ms: number(entry, "ms"),
        content_type: text(entry, "type"),
        boot: boot.chars().take(8).collect(),
        count: 1,
    }
}

/// The proxy refused it: its own denial, or the error page it makes for a site that is not allowed.
fn refused(result: &str, status: u64) -> bool {
    result.contains("DENIED") || (status == 403 && result.starts_with("NONE"))
}

/// What a browser asks for by itself while it runs; no one on the stick chose it.
const BACKGROUND_SITES: [&str; 12] = [
    "mozilla.com",
    "mozilla.net",
    "mozilla.org",
    "firefox.com",
    "firefox-portal-detection.com",
    "openh264.org",
    "googleapis.com",
    "gstatic.com",
    "googletagmanager.com",
    "google-analytics.com",
    "cloudflareinsights.com",
    "cloudflare.com",
];

fn background(host: &str, path: &str) -> bool {
    // The address bar asking a search engine for suggestions while someone types.
    if host.ends_with("google.com") && path.starts_with("/complete/") {
        return true;
    }
    BACKGROUND_SITES.iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// A page that was opened or a form that was sent: the answer is a page or a redirect. The scripts,
/// images and polling a page makes are not.
fn useful(entry: &EntryView) -> bool {
    useful_parts(&entry.host, entry)
}

/// [`useful`] for an entry not made into an [`EntryView`]: `host` as [`site`] gives it.
fn useful_parts(host: &str, entry: &impl Fields) -> bool {
    // The icons of the proxy's own error page, asked from the stick itself: not a site anyone visited.
    if entry.path().starts_with("/squid-internal-") || background(host, entry.path()) {
        return false;
    }
    if entry.blocked() {
        return true;
    }
    if entry.method() == "CONNECT" {
        return false;
    }
    let status = entry.status();
    entry.content_type().contains("html") || ((300..400).contains(&status) && status != 304)
}

/// What [`useful`] reads of an entry, from an [`EntryView`] or straight from the payload.
trait Fields {
    fn path(&self) -> &str;
    fn method(&self) -> &str;
    fn content_type(&self) -> &str;
    fn status(&self) -> u64;
    fn blocked(&self) -> bool;
}

impl Fields for EntryView {
    fn path(&self) -> &str {
        &self.path
    }
    fn method(&self) -> &str {
        &self.method
    }
    fn content_type(&self) -> &str {
        &self.content_type
    }
    fn status(&self) -> u64 {
        self.status
    }
    fn blocked(&self) -> bool {
        self.blocked
    }
}

impl Fields for Value {
    fn path(&self) -> &str {
        field(self, "path")
    }
    fn method(&self) -> &str {
        field(self, "method")
    }
    fn content_type(&self) -> &str {
        field(self, "type")
    }
    fn status(&self) -> u64 {
        number(self, "status")
    }
    fn blocked(&self) -> bool {
        refused(field(self, "result"), self.status())
    }
}

/// The entries the page counts (useful ones, a refused tunnel that a refused request repeats left
/// out), oldest first, and how many entries there were before that.
fn counted(stored: &[StoredEvent]) -> (Vec<EntryView>, usize) {
    let mut all: Vec<EntryView> = Vec::new();
    for item in stored.iter().filter(|s| s.event.kind == EventKind::Network) {
        let Some(entries) = item.event.payload.get("entries").and_then(Value::as_array) else {
            continue;
        };
        for entry in entries {
            all.push(entry_of(entry, &item.event.boot_id));
        }
    }
    // A refused tunnel to a site that also has a refused request says the same twice.
    let refused_sites: HashSet<String> = all
        .iter()
        .filter(|e| e.blocked && e.method != "CONNECT")
        .map(|e| e.host.clone())
        .collect();
    let total = all.len();
    all.retain(|e| {
        useful(e) && !(e.blocked && e.method == "CONNECT" && refused_sites.contains(&e.host))
    });
    (all, total)
}

/// Everything the stick's network events say, in the order they were received.
pub fn view(stored: &[StoredEvent]) -> NetworkView {
    let (all, total) = counted(stored);
    let requests = all.len();

    let mut sites: HashMap<&str, HostView> = HashMap::new();
    let mut bytes = 0;
    let mut blocked = 0;
    for entry in &all {
        bytes += entry.bytes;
        let site = sites.entry(&entry.host).or_insert_with(|| HostView {
            host: entry.host.clone(),
            requests: 0,
            blocked: 0,
            bytes: 0,
        });
        site.requests += 1;
        site.bytes += entry.bytes;
        if entry.blocked {
            site.blocked += 1;
            blocked += 1;
        }
    }
    let mut hosts: Vec<HostView> = sites.into_values().collect();
    hosts.sort_by(|a, b| {
        b.requests
            .cmp(&a.requests)
            .then_with(|| a.host.cmp(&b.host))
    });
    hosts.truncate(MAX_HOSTS);

    // Newest first; the same request again adds to the count of the line already there.
    let mut entries: Vec<EntryView> = Vec::new();
    let mut seen: HashMap<(String, String, String, u64, bool), usize> = HashMap::new();
    for entry in all.into_iter().rev() {
        let key = (
            entry.method.clone(),
            entry.host.clone(),
            entry.path.clone(),
            entry.status,
            entry.blocked,
        );
        if let Some(&at) = seen.get(&key) {
            entries[at].count += 1;
        } else {
            seen.insert(key, entries.len());
            entries.push(entry);
        }
    }
    entries.truncate(MAX_ENTRIES);
    NetworkView {
        requests,
        hidden: total - requests,
        blocked,
        bytes,
        hosts,
        entries,
    }
}

/// How many requests the stick's proxy carried and how many it refused, for the list of sticks.
#[cfg(test)]
pub fn counts(stored: &[StoredEvent]) -> (usize, usize) {
    let mut tally = Tally::default();
    for item in stored {
        tally.add(item);
    }
    tally.counts()
}

/// The list's two numbers built one event at a time, in any order, so a kept stick adds only its
/// new events instead of going over all of them at every list (the same rule as [`counted`]).
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Tally {
    /// Counted entries other than refused tunnels, and how many of them were refused.
    plain: usize,
    plain_blocked: usize,
    /// Sites with a refused request that is not a tunnel: their refused tunnels are not counted.
    refused_sites: HashSet<String>,
    /// Counted refused tunnels per site.
    refused_tunnels: HashMap<String, usize>,
    /// The memory the two collections hold, counted high, grown only by a site new to one of them.
    held: usize,
}

/// What one site kept in a set or map costs, counted high: its slot (twice, for the room a growing
/// table leaves) and its name.
fn site_bytes(host: &str) -> usize {
    2 * (size_of::<String>() + size_of::<usize>() + 8) + host.len().next_multiple_of(16) + 16
}

impl Tally {
    pub fn add(&mut self, item: &StoredEvent) {
        if item.event.kind != EventKind::Network {
            return;
        }
        let Some(entries) = item.event.payload.get("entries").and_then(Value::as_array) else {
            return;
        };
        for entry in entries {
            let host = site(field(entry, "host"));
            let (blocked, tunnel) = (entry.blocked(), entry.method() == "CONNECT");
            if !useful_parts(&host, entry) {
                // Not counted, but a refused request still hides the refused tunnels to its site.
                if blocked && !tunnel {
                    self.refuse_site(host);
                }
                continue;
            }
            if blocked && tunnel {
                if !self.refused_tunnels.contains_key(&host) {
                    self.held += site_bytes(&host);
                }
                *self.refused_tunnels.entry(host).or_default() += 1;
            } else {
                if blocked {
                    self.refuse_site(host);
                }
                self.plain += 1;
                self.plain_blocked += usize::from(blocked);
            }
        }
    }

    fn refuse_site(&mut self, host: String) {
        let bytes = site_bytes(&host);
        if self.refused_sites.insert(host) {
            self.held += bytes;
        }
    }

    /// The memory the tally holds beyond its own size, counted high.
    pub fn bytes(&self) -> usize {
        self.held
    }

    /// All counted requests and the refused ones.
    pub fn counts(&self) -> (usize, usize) {
        let tunnels: usize = self
            .refused_tunnels
            .iter()
            .filter(|(host, _)| !self.refused_sites.contains(*host))
            .map(|(_, n)| n)
            .sum();
        (self.plain + tunnels, self.plain_blocked + tunnels)
    }
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, StickId};
    use serde_json::json;
    use time::OffsetDateTime;

    use super::*;

    #[test]
    fn counts_agree_with_the_view() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let entry = |method: &str, host: &str, result: &str, status: u64, mime: &str| {
            json!({"method": method, "host": host, "path": "/", "result": result,
                   "status": status, "type": mime})
        };
        let entries = json!({"entries": [
            entry("GET", "codeforces.com", "TCP_MISS", 200, "text/html"),
            entry("GET", "codeforces.com", "TCP_MISS", 200, "text/html"),
            entry("GET", "codeforces.com", "TCP_MISS", 200, "image/png"),
            entry("GET", "bad.example", "TCP_DENIED", 403, "text/html"),
            entry("CONNECT", "bad.example", "TCP_DENIED", 403, ""),
            entry("CONNECT", "other.example", "TCP_DENIED", 403, ""),
        ]});
        let stored = [StoredEvent {
            received_at: at,
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq: 1,
                prev_hash: String::new(),
                sent_at: at.into(),
                kind: EventKind::Network,
                payload: entries,
            },
        }];
        let seen = view(&stored);
        assert!(seen.requests > 0 && seen.blocked > 0);
        assert_eq!(counts(&stored), (seen.requests, seen.blocked));
    }

    /// The stick sends the payload, so its fields may be missing, of another type or long text cut
    /// inside a multibyte character: the counts never panic and agree with the page.
    #[test]
    fn hostile_entries_are_counted_like_the_page() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let event = |payload: Value| StoredEvent {
            received_at: at,
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq: 1,
                prev_hash: String::new(),
                sent_at: at.into(),
                kind: EventKind::Network,
                payload,
            },
        };
        let long = "é".repeat(250);
        let stored = [
            event(json!({"entries": "not a list"})),
            event(json!("not an object")),
            event(json!({"entries": [
                1, null, "text", [],
                {},
                {"method": 7, "host": ["x"], "path": {}, "status": "403", "result": false, "type": 1},
                {"method": "GET", "host": long, "path": long, "result": "TCP_DENIED", "status": 403},
                {"method": "CONNECT", "host": format!("{long}:443"), "result": "TCP_DENIED", "status": 403},
                {"method": "GET", "host": "ÉCOLE.example", "path": "/", "status": 200, "type": "text/html"},
            ]})),
        ];
        let seen = view(&stored);
        // The long refused page counts (its tunnel repeats it) and so does the school's page.
        assert_eq!((seen.requests, seen.blocked), (2, 1));
        assert_eq!(counts(&stored), (seen.requests, seen.blocked));
    }

    /// A kept stick adds its events as they come, a queued one possibly before older ones: a
    /// refused tunnel seen before the refused request to its site must still not be counted.
    #[test]
    fn the_tally_counts_the_memory_of_each_new_refused_site_once() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let refused = |seq: u64, hosts: &[&str]| StoredEvent {
            received_at: at,
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq,
                prev_hash: String::new(),
                sent_at: at.into(),
                kind: EventKind::Network,
                payload: json!({ "entries": hosts.iter().flat_map(|host| [
                    json!({"method": "CONNECT", "host": host, "path": "/", "result": "TCP_DENIED", "status": 403, "type": "text/html"}),
                    json!({"method": "GET", "host": host, "path": "/", "result": "TCP_DENIED", "status": 403, "type": "text/html"}),
                ]).collect::<Vec<_>>() }),
            },
        };
        let mut tally = Tally::default();
        tally.add(&refused(1, &["a.example", "b.example"]));
        let two = tally.bytes();
        assert!(two > 0);
        tally.add(&refused(2, &["a.example", "b.example"]));
        assert_eq!(tally.bytes(), two, "a site seen before costs nothing more");
        tally.add(&refused(3, &["c.example"]));
        assert!(tally.bytes() > two);
    }

    #[test]
    fn the_tally_does_not_depend_on_the_order() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let event = |seq: u64, entries: Value| StoredEvent {
            received_at: at,
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq,
                prev_hash: String::new(),
                sent_at: at.into(),
                kind: EventKind::Network,
                payload: json!({ "entries": entries }),
            },
        };
        let entry = |method: &str, host: &str, result: &str, status: u64| {
            json!({"method": method, "host": host, "path": "/", "result": result,
                   "status": status, "type": "text/html"})
        };
        let tunnels = event(
            1,
            json!([
                entry("CONNECT", "bad.example", "TCP_DENIED", 403),
                entry("CONNECT", "other.example", "TCP_DENIED", 403),
            ]),
        );
        let pages = event(
            2,
            json!([
                entry("GET", "bad.example", "TCP_DENIED", 403),
                entry("GET", "codeforces.com", "TCP_MISS", 200),
            ]),
        );
        let stored = [tunnels.clone(), pages.clone()];
        let seen = view(&stored);
        assert_eq!((seen.requests, seen.blocked), (3, 2));
        for order in [[&tunnels, &pages], [&pages, &tunnels]] {
            let mut tally = Tally::default();
            for item in order {
                tally.add(item);
            }
            assert_eq!(tally.counts(), (seen.requests, seen.blocked));
        }
    }
}
