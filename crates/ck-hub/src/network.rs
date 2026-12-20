//! The network history of a stick: what its proxy carried or refused, read from its network events.
//!
//! Only what an organizer can use is shown: the pages that were opened, the forms that were sent,
//! and the requests the proxy refused. The files a page loads, the tunnels and what the browser
//! asks for in the background are counted as hidden, and the same request repeated is one line.
//!
//! The payload of such an event is `{"entries": [...]}`. Its shape is fixed by the stick, so it is
//! read loosely here: a field that is missing or of another type is left empty.

use std::collections::{HashMap, HashSet};
use std::mem::size_of;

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

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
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
    /// How the browser says the request began, from Sec-Fetch-*: `user`, `page`, `background`, or
    /// `probably page` for a refused request that came right after an allowed page. Empty when
    /// unknown (an old stick, or a program). A label for sorting only: it never hides a refusal.
    #[serde(default)]
    pub origin: String,
    /// How many times the same request was made.
    pub count: usize,
}

/// A program can send these headers too, so the result only orders and labels, never drops a refusal.
fn origin_of(entry: &Value) -> &'static str {
    let (mode, dest) = (field(entry, "sf_mode"), field(entry, "sf_dest"));
    match mode {
        "" => "",
        "navigate" if matches!(dest, "iframe" | "frame" | "embed" | "object") => "background",
        "navigate" if field(entry, "sf_user") == "?1" => "user",
        "navigate" => "page",
        _ => "background",
    }
}

/// How soon after an allowed page a refused request counts as loaded by that page, in seconds.
const PAGE_LOAD_SECS: i64 = 2;

/// A refused https request has no Sec-Fetch headers (the browser stops at the tunnel), so one that
/// follows an allowed page within [`PAGE_LOAD_SECS`] is labelled as probably loaded by it.
fn mark_page_loads(entries: &mut [EntryView]) {
    let mut pages: Vec<i64> = entries.iter().filter(|e| !e.blocked).map(|e| e.t).collect();
    pages.sort_unstable();
    for entry in entries
        .iter_mut()
        .filter(|e| e.blocked && e.origin.is_empty())
    {
        // The newest page at or before the request.
        let after = pages.partition_point(|&t| t <= entry.t);
        if after > 0 && entry.t - pages[after - 1] <= PAGE_LOAD_SECS {
            "probably page".clone_into(&mut entry.origin);
        }
    }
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
        origin: origin_of(entry).to_owned(),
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
    if entry.origin() == "background" {
        return false;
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
    fn origin(&self) -> &str;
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
    fn origin(&self) -> &str {
        &self.origin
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
    fn origin(&self) -> &str {
        origin_of(self)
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
    mark_page_loads(&mut entries);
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
    for (at, item) in stored.iter().enumerate() {
        tally.add(item, &format!("{at:020}"));
    }
    tally.counts()
}

/// What the page of one stick says of its network events, built one event at a time in any order,
/// so a kept stick adds only its new events instead of going over all of them at every read (the
/// same rules as [`counted`] and [`view`]): [`Tally::view`] equals [`view`] over all the events,
/// and [`Tally::counts`] is the list's two numbers.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Tally {
    /// Every entry of every event, counted or not.
    total: usize,
    /// Sites with a refused request that is not a tunnel: their refused tunnels are not counted.
    refused_sites: HashSet<String>,
    /// Counted entries other than refused tunnels, per site.
    sites: HashMap<String, Stat>,
    /// Counted refused tunnels, per site; a site in `refused_sites` leaves them out.
    tunnels: HashMap<String, Stat>,
    /// The counted entries by request: the newest one, where it was, and how many times it was made.
    #[serde(with = "as_list")]
    lines: HashMap<Line, Seen>,
    /// The memory the collections hold, counted high, grown only by a site or request new to one.
    held: usize,
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct Stat {
    requests: usize,
    blocked: usize,
    bytes: u64,
}

/// The requests as a list: a JSON object cannot have a tuple for a key.
mod as_list {
    use super::{Line, Seen};
    use std::collections::HashMap;

    pub fn serialize<S: serde::Serializer>(
        lines: &HashMap<Line, Seen>,
        out: S,
    ) -> Result<S::Ok, S::Error> {
        out.collect_seq(lines)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        input: D,
    ) -> Result<HashMap<Line, Seen>, D::Error> {
        let list: Vec<(Line, Seen)> = serde::Deserialize::deserialize(input)?;
        Ok(list.into_iter().collect())
    }
}

/// A request as the page tells repeats apart: method, site, path, status, refused.
type Line = (String, String, String, u64, bool);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Seen {
    /// The event's `ord` and the entry's place in it: later is newer.
    at: (String, usize),
    entry: EntryView,
    count: usize,
}

/// The requests kept for the page, which lists [`MAX_ENTRIES`]: the newest are kept when more than
/// `KEPT_LINES + KEPT_LINES / 4` distinct ones were made.
///
/// shortcut: a request dropped for being old and made again later restarts its count, and refused
/// tunnels that a later refused request to their site hides can have pushed older pages out; raise
/// it if venues show a stick with that many different pages.
const KEPT_LINES: usize = MAX_ENTRIES;

/// What one site kept in a set or map costs, counted high: its slot (twice, for the room a growing
/// table leaves) and its name.
fn site_bytes(host: &str) -> usize {
    2 * (size_of::<String>() + size_of::<Stat>() + 8) + host.len().next_multiple_of(16) + 16
}

/// What a request kept costs, counted high: its entry and key, and the order it was seen in.
fn line_bytes(entry: &EntryView, ord: &str) -> usize {
    let text = entry.method.len()
        + entry.host.len()
        + entry.path.len()
        + entry.result.len()
        + entry.content_type.len()
        + entry.boot.len()
        + ord.len();
    2 * (size_of::<EntryView>() + size_of::<(Line, Seen)>() + text + 8 * 16)
}

/// A refused tunnel to a site that has a refused request: the page leaves it out.
fn hidden(entry: &EntryView, refused_sites: &HashSet<String>) -> bool {
    entry.blocked && entry.method == "CONNECT" && refused_sites.contains(&entry.host)
}

fn add_to(stat: &mut Stat, entry: &EntryView) {
    stat.requests += 1;
    stat.bytes = stat.bytes.saturating_add(entry.bytes);
    stat.blocked += usize::from(entry.blocked);
}

impl Tally {
    pub fn add(&mut self, item: &StoredEvent, ord: &str) {
        if item.event.kind != EventKind::Network {
            return;
        }
        let Some(entries) = item.event.payload.get("entries").and_then(Value::as_array) else {
            return;
        };
        for (place, entry) in entries.iter().enumerate() {
            self.total += 1;
            let host = site(field(entry, "host"));
            let (blocked, tunnel) = (entry.blocked(), entry.method() == "CONNECT");
            if !useful_parts(&host, entry) {
                // Not counted, but a refused request still hides the refused tunnels to its site.
                if blocked && !tunnel {
                    self.refuse_site(host);
                }
                continue;
            }
            let view = entry_of(entry, &item.event.boot_id);
            if blocked && tunnel {
                self.stat_of(true, &host, &view);
            } else if blocked {
                self.refuse_site(host.clone());
            }
            if !(blocked && tunnel) {
                self.stat_of(false, &host, &view);
            }
            self.see(view, (ord.to_owned(), place));
        }
        if self.lines.len() > KEPT_LINES + KEPT_LINES / 4 {
            self.forget_old();
        }
    }

    fn stat_of(&mut self, tunnels: bool, host: &str, entry: &EntryView) {
        let held = &mut self.held;
        let map = if tunnels {
            &mut self.tunnels
        } else {
            &mut self.sites
        };
        if !map.contains_key(host) {
            *held += site_bytes(host);
        }
        add_to(map.entry(host.to_owned()).or_default(), entry);
    }

    fn see(&mut self, entry: EntryView, at: (String, usize)) {
        let key = (
            entry.method.clone(),
            entry.host.clone(),
            entry.path.clone(),
            entry.status,
            entry.blocked,
        );
        if let Some(seen) = self.lines.get_mut(&key) {
            seen.count += 1;
            if seen.at < at {
                self.held = (self.held + line_bytes(&entry, &at.0))
                    .saturating_sub(line_bytes(&seen.entry, &seen.at.0));
                seen.entry = entry;
                seen.at = at;
            }
        } else {
            self.held += line_bytes(&entry, &at.0);
            self.lines.insert(
                key,
                Seen {
                    at,
                    entry,
                    count: 1,
                },
            );
        }
    }

    /// Drops the requests the page can no longer show (a refused tunnel to a site that has a
    /// refused request stays hidden), then the oldest, down to [`KEPT_LINES`].
    fn forget_old(&mut self) {
        let refused = &self.refused_sites;
        let mut newest: Vec<_> = self
            .lines
            .iter()
            .map(|(key, seen)| (hidden(&seen.entry, refused), seen.at.clone(), key.clone()))
            .collect();
        newest.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        let keep = newest
            .iter()
            .take(KEPT_LINES)
            .filter(|line| !line.0)
            .count();
        for (_, _, key) in newest.split_off(keep) {
            if let Some(seen) = self.lines.remove(&key) {
                self.held = self
                    .held
                    .saturating_sub(line_bytes(&seen.entry, &seen.at.0));
            }
        }
    }

    fn refuse_site(&mut self, host: String) {
        let bytes = site_bytes(&host);
        if self.refused_sites.insert(host) {
            self.held += bytes;
        }
    }

    /// The memory the tally holds beyond its own size, counted high. It can shrink.
    pub fn bytes(&self) -> usize {
        self.held
    }

    /// The counted sites: the refused tunnels of a site with a refused request are left out.
    fn counted_sites(&self) -> HashMap<&str, Stat> {
        let mut all: HashMap<&str, Stat> = HashMap::new();
        let tunnels = self
            .tunnels
            .iter()
            .filter(|(host, _)| !self.refused_sites.contains(*host));
        for (host, stat) in self.sites.iter().chain(tunnels) {
            let sum = all.entry(host).or_default();
            sum.requests += stat.requests;
            sum.blocked += stat.blocked;
            sum.bytes = sum.bytes.saturating_add(stat.bytes);
        }
        all
    }

    /// All counted requests and the refused ones.
    pub fn counts(&self) -> (usize, usize) {
        self.counted_sites()
            .values()
            .fold((0, 0), |(all, blocked), stat| {
                (all + stat.requests, blocked + stat.blocked)
            })
    }

    /// The page of the events taken in: what [`view`] says of all of them.
    pub fn view(&self) -> NetworkView {
        let sites = self.counted_sites();
        let (requests, blocked, bytes) = sites.values().fold((0, 0, 0_u64), |(r, b, y), stat| {
            (
                r + stat.requests,
                b + stat.blocked,
                y.saturating_add(stat.bytes),
            )
        });
        let mut hosts: Vec<HostView> = sites
            .into_iter()
            .map(|(host, stat)| HostView {
                host: host.to_owned(),
                requests: stat.requests,
                blocked: stat.blocked,
                bytes: stat.bytes,
            })
            .collect();
        hosts.sort_by(|a, b| {
            b.requests
                .cmp(&a.requests)
                .then_with(|| a.host.cmp(&b.host))
        });
        hosts.truncate(MAX_HOSTS);
        let mut lines: Vec<&Seen> = self
            .lines
            .values()
            .filter(|seen| !hidden(&seen.entry, &self.refused_sites))
            .collect();
        lines.sort_unstable_by(|a, b| b.at.cmp(&a.at));
        lines.truncate(MAX_ENTRIES);
        let mut entries: Vec<EntryView> = lines
            .into_iter()
            .map(|seen| EntryView {
                count: seen.count,
                ..seen.entry.clone()
            })
            .collect();
        mark_page_loads(&mut entries);
        NetworkView {
            requests,
            hidden: self.total - requests,
            blocked,
            bytes,
            hosts,
            entries,
        }
    }
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, StickId};
    use serde_json::json;
    use time::OffsetDateTime;

    use super::*;

    #[test]
    fn fetch_headers_label_and_hide_but_never_hide_a_refusal() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let page = |mode: &str, user: &str, dest: &str, t: u64, path: &str| {
            json!({"t": t, "method": "GET", "host": "a.example", "path": path, "status": 200,
                   "result": "TCP_MISS", "type": "text/html",
                   "sf_mode": mode, "sf_user": user, "sf_dest": dest})
        };
        let entries = json!({"entries": [
            page("navigate", "?1", "document", 100, "/typed"),
            page("navigate", "-", "document", 101, "/redirect"),
            page("navigate", "-", "iframe", 102, "/frame"),
            page("no-cors", "-", "image", 103, "/ad"),
            // A program claims to be background; refused all the same.
            {"t": 104, "method": "GET", "host": "x.example", "path": "/", "status": 403,
             "result": "TCP_DENIED", "type": "text/html", "sf_mode": "no-cors"},
            // Refused tunnel with no headers: right after an allowed page, and long after.
            {"t": 102, "method": "CONNECT", "host": "ads.example:443", "status": 403, "result": "TCP_DENIED"},
            {"t": 200, "method": "CONNECT", "host": "far.example:443", "status": 403, "result": "TCP_DENIED"},
        ]});
        let event = StoredEvent {
            received_at: at,
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot".into(),
                seq: 1,
                prev_hash: String::new(),
                sent_at: at.into(),
                kind: EventKind::Network,
                payload: entries,
            },
        };
        let view = view(&[event]);
        let origin = |host: &str, path: &str| {
            view.entries
                .iter()
                .find(|e| e.host == host && e.path == path)
                .map(|e| e.origin.as_str())
        };
        assert_eq!(origin("a.example", "/typed"), Some("user"));
        assert_eq!(origin("a.example", "/redirect"), Some("page"));
        assert_eq!(origin("a.example", "/frame"), None);
        assert_eq!(origin("a.example", "/ad"), None);
        assert_eq!(origin("x.example", "/"), Some("background")); // shown and counted all the same
        assert_eq!(origin("ads.example", ""), Some("probably page"));
        assert_eq!(origin("far.example", ""), Some(""));
        assert_eq!(view.blocked, 3);
    }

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
        tally.add(&refused(1, &["a.example", "b.example"]), "1");
        let two = tally.bytes();
        assert!(two > 0);
        tally.add(&refused(2, &["a.example", "b.example"]), "2");
        assert_eq!(tally.bytes(), two, "a site seen before costs nothing more");
        tally.add(&refused(3, &["c.example"]), "3");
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
                tally.add(item, &format!("{:020}", item.event.seq));
            }
            assert_eq!(tally.counts(), (seen.requests, seen.blocked));
            assert_eq!(tally.view(), seen);
        }
    }

    /// The page built event by event is the page of all the events, in any arrival order: repeats
    /// counted, the newest of a repeat shown, refused tunnels hidden once their site has a refused
    /// request, hosts and entries cut like [`view`].
    #[test]
    fn the_tally_page_is_the_page_of_all_events_in_any_order() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let events: Vec<StoredEvent> = (1..=12_u64)
            .map(|seq| {
                let entries: Vec<Value> = (0..4_u64)
                    .map(|i| {
                        let n = seq * 4 + i;
                        let host = format!("site{}.example", n % 7);
                        let refused = n % 5 == 0;
                        let tunnel = n % 3 == 0;
                        json!({
                            "t": 1_800_000_000 + n,
                            "method": if tunnel { "CONNECT" } else { "GET" },
                            "host": if tunnel { format!("{host}:443") } else { host },
                            "path": format!("/p{}", n % 4),
                            "status": if refused { 403 } else { 200 },
                            "result": if refused { "TCP_DENIED" } else { "TCP_MISS" },
                            "type": if n % 11 == 0 { "image/png" } else { "text/html" },
                            "bytes": n * 10,
                        })
                    })
                    .collect();
                StoredEvent {
                    received_at: at,
                    integrity: None,
                    online_keyed: false,
                    event: Event {
                        stick_id: StickId::parse("03c9f556").expect("id"),
                        boot_id: format!("boot-{}", seq % 2),
                        seq,
                        prev_hash: String::new(),
                        sent_at: at.into(),
                        kind: EventKind::Network,
                        payload: json!({ "entries": entries }),
                    },
                }
            })
            .collect();
        let want = view(&events);
        assert!(want.hidden > 0 && want.blocked > 0 && want.entries.iter().any(|e| e.count > 1));
        for step in [1_usize, 5, 7, 11] {
            let mut tally = Tally::default();
            for i in 0..events.len() {
                let item = &events[(i * step) % events.len()];
                tally.add(item, &format!("{:020}", item.event.seq));
            }
            assert_eq!(tally.view(), want, "step {step}");
            // Saved in the store and read back, it is the same page.
            let saved = serde_json::to_string(&tally).expect("save");
            let back: Tally = serde_json::from_str(&saved).expect("read");
            assert_eq!(back.view(), want, "step {step}");
            assert_eq!(tally.counts(), (want.requests, want.blocked));
        }
    }

    #[test]
    fn the_tally_forgets_the_oldest_requests_when_there_are_too_many() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let mut tally = Tally::default();
        for seq in 0..3 * KEPT_LINES as u64 {
            let item = StoredEvent {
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
                    payload: json!({"entries": [{"method": "GET", "host": "a.example",
                        "path": format!("/{seq}"), "status": 200, "type": "text/html"}]}),
                },
            };
            tally.add(&item, &format!("{seq:020}"));
        }
        assert!(tally.lines.len() <= KEPT_LINES + KEPT_LINES / 4);
        let page = tally.view();
        assert_eq!(page.requests, 3 * KEPT_LINES);
        assert_eq!(page.entries.len(), MAX_ENTRIES);
        assert_eq!(page.entries[0].path, format!("/{}", 3 * KEPT_LINES - 1));
    }

    #[test]
    fn hidden_tunnels_do_not_take_the_place_of_shown_requests() {
        let at = OffsetDateTime::UNIX_EPOCH;
        let item = |seq: u64, entries: Vec<Value>| StoredEvent {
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
        let page = |n: usize| {
            json!({"method": "GET", "host": "a.example", "path": format!("/{n}"),
            "status": 200, "type": "text/html"})
        };
        let tunnel = |n: usize| {
            json!({"method": "CONNECT", "host": "bad.example", "path": format!("/{n}"),
            "status": 403, "result": "TCP_DENIED", "type": "text/html"})
        };
        let mut all = vec![item(
            0,
            vec![json!({"method": "GET", "host": "bad.example", "path": "/",
            "status": 403, "result": "TCP_DENIED", "type": "text/html"})],
        )];
        all.push(item(1, (0..MAX_ENTRIES).map(page).collect()));
        all.push(item(2, (0..2 * MAX_ENTRIES).map(tunnel).collect()));
        let mut tally = Tally::default();
        for item in &all {
            tally.add(item, &format!("{:020}", item.event.seq));
        }
        assert_eq!(tally.view(), view(&all));
        assert_eq!(tally.view().entries.len(), MAX_ENTRIES);
    }
}
