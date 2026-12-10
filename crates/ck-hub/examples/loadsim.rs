//! A load simulator for the Hub: N fake sticks, each with its own secret, send signed heartbeats and
//! network events the way real sticks do, and the simulator reports how the Hub answered. It is a
//! test tool and is not shipped.
//!
//! Prepare and run (see `docs/capacity.md`):
//!
//! ```text
//! cargo run --release --example loadsim -- registry --sticks 500 --out registry.json
//! ck-hub --cosmos-endpoint ... --cosmos-region ... --registry registry.json --listen 127.0.0.1:8088
//! cargo run --release --example loadsim -- run --hub http://127.0.0.1:8088 \
//!     --registry registry.json --minutes 30
//! ```
//!
//! Against a deployed Hub, `enrol` registers fresh sticks in an organisation the signed-in person
//! admins. It asks for a pairing code, waits while that person approves it in the Hub's page
//! (`/forge/connect?code=...`, logged in), and keeps the session it gets in memory only:
//!
//! ```text
//! cargo run --release --example loadsim -- enrol --hub https://hub.example.com --org loadtest \
//!     --sticks 10 --out registry.json
//! ```
//!
//! Per stick: a heartbeat every `--heartbeat-s` seconds (the Hub's default is 15) and one network
//! event of `--entries` requests every `--event-s` seconds, the rate of a stick whose contestant
//! browses and submits. The sticks start spread over one heartbeat period, as real sticks do.
#![allow(
    clippy::print_stdout,
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ck_protocol::{
    Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus, RecordingMode,
    SIGNATURE_HEADER, STICK_HEADER, StickId, Token,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn usage() -> ! {
    eprintln!(
        "usage:\n  loadsim registry --sticks N --out FILE\n  loadsim enrol --hub URL --org SLUG \
         [--sticks N] --out FILE\n  loadsim run --hub URL --registry FILE \
         [--minutes M] [--heartbeat-s S] [--event-s S] [--entries N]"
    );
    std::process::exit(2);
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn number(args: &[String], name: &str, default: u64) -> u64 {
    option(args, name).map_or(default, |v| v.parse().unwrap_or_else(|_| usage()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("registry") => make_registry(&args),
        Some("enrol") => enrol(&args),
        Some("run") => run(&args),
        _ => usage(),
    }
}

fn make_registry(args: &[String]) {
    let count = number(args, "--sticks", 100);
    let out = option(args, "--out").unwrap_or_else(|| usage());
    let registry = registry_json(count, "sim", |n| {
        format!("simulated-secret-of-stick-{n:04}-0123456789abcdef")
    });
    fs::write(&out, serde_json::to_vec_pretty(&registry).expect("json"))
        .expect("write the registry");
    println!("wrote {count} sticks to {out}");
}

/// A registry file of `count` sticks named `<prefix>-NNNN` with the secret `secret(n)` each.
fn registry_json(count: u64, prefix: &str, secret: impl Fn(u64) -> String) -> Value {
    let sticks: Vec<Value> = (1..=count)
        .map(|n| {
            json!({
                "stick_id": format!("{prefix}-{n:04}"),
                "token": secret(n),
                "team": format!("Team {n}"), "site": "Simulated lab", "contest": "Load test",
                "image": "sim.img", "created_at": "2026-11-18T10:00:00", "machine_number": n,
            })
        })
        .collect();
    json!({ "sticks": sticks })
}

fn die(what: &str) -> ! {
    eprintln!("{what}");
    std::process::exit(1);
}

/// One request to the Hub. The answer is the status and the body, which is never printed here:
/// it can hold a session.
fn call(agent: &ureq::Agent, url: &str, bearer: Option<&str>, body: &[u8]) -> (u16, String) {
    let mut request = agent.post(url).header("Content-Type", "application/json");
    if let Some(token) = bearer {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    match request.send(body) {
        Ok(mut response) => (
            response.status().as_u16(),
            response.body_mut().read_to_string().unwrap_or_default(),
        ),
        Err(error) => die(&format!("{url}: {error}")),
    }
}

/// The session and the stick secrets cross this connection: they never go in clear text off this PC.
/// Plain http is allowed only for a loopback host named in full, so `localhost.example.com` and a
/// user-info form like `http://localhost@evil.example` are refused.
fn hub_allowed(hub: &str) -> bool {
    let (secure, rest) = match (hub.strip_prefix("https://"), hub.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        _ => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains(['@', '\\']) {
        return false;
    }
    if secure {
        return true;
    }
    matches!(
        host_of(authority),
        Some("localhost" | "127.0.0.1" | "[::1]")
    )
}

/// The host of an authority without its port; `None` when what follows the host is not a port.
fn host_of(authority: &str) -> Option<&str> {
    let (host, tail) = if authority.starts_with('[') {
        let end = authority.find(']')? + 1;
        authority.split_at(end)
    } else {
        authority.split_at(authority.find(':').unwrap_or(authority.len()))
    };
    let port_ok = tail.is_empty()
        || tail
            .strip_prefix(':')
            .is_some_and(|port| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
    port_ok.then_some(host)
}

/// What one answer of the pairing poll means.
#[derive(Debug, PartialEq)]
enum Pairing {
    Waiting,
    Approved(String),
    Unknown,
}

fn pairing_answer(text: &str) -> Pairing {
    let answer: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    match (answer["status"].as_str(), answer["token"].as_str()) {
        (Some("waiting"), _) => Pairing::Waiting,
        (Some("approved"), Some(token)) if !token.is_empty() => Pairing::Approved(token.to_owned()),
        _ => Pairing::Unknown,
    }
}

/// Registers fresh simulated sticks in a deployed Hub. Stick ids carry a random part, because an id
/// used anywhere on the Hub is refused, and the secrets are random, so nobody can sign for them.
fn enrol(args: &[String]) {
    let hub = option(args, "--hub").unwrap_or_else(|| usage());
    let hub = hub.trim_end_matches('/');
    if !hub_allowed(hub) {
        die("--hub must be an https:// address (http:// only for localhost, 127.0.0.1 or [::1])");
    }
    let org = option(args, "--org").unwrap_or_else(|| usage());
    if org.is_empty()
        || !org
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        die("--org must be a slug of letters, digits, '-' and '_'");
    }
    let out = option(args, "--out").unwrap_or_else(|| usage());
    let count = number(args, "--sticks", 10);
    if !(1..=500).contains(&count) {
        die("--sticks must be from 1 to 500");
    }
    let mut part = [0_u8; 3];
    getrandom::fill(&mut part).expect("random bytes");
    let prefix = format!(
        "sim-{}",
        ck_crypto::sha256_hex(&part).get(..6).unwrap_or("000000")
    );
    let registry = registry_json(count, &prefix, |_| {
        ck_crypto::generate_stick_token().expose().to_owned()
    });

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let (status, text) = call(&agent, &format!("{hub}/api/v1/forge/pairings"), None, b"");
    let start: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let (Some(code), Some(poll_key)) = (start["code"].as_str(), start["poll_key"].as_str()) else {
        die(&format!("the Hub did not start a pairing (HTTP {status})"));
    };
    let seconds = start["expires_in"].as_u64().unwrap_or(300);
    println!(
        "Open {hub}/forge/connect?code={code} while logged in as an admin of {org}, and approve it."
    );
    println!("Waiting up to {seconds} s ...");
    let poll_body = serde_json::to_vec(&json!({ "poll_key": poll_key })).expect("json");
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let session = loop {
        if Instant::now() >= deadline {
            die("the pairing ended without approval");
        }
        thread::sleep(Duration::from_secs(3));
        let (status, text) = call(
            &agent,
            &format!("{hub}/api/v1/forge/pairings/poll"),
            None,
            &poll_body,
        );
        if status != 200 {
            die(&format!("the pairing was refused or ended (HTTP {status})"));
        }
        match pairing_answer(&text) {
            Pairing::Waiting => {}
            Pairing::Approved(token) => break token,
            Pairing::Unknown => {
                die("the Hub answered the pairing in a way this tool does not know")
            }
        }
    };
    // The file comes first: the secrets exist only here, so a failed write must not follow a registration.
    // Never replace an earlier registry: its sticks stay on the Hub, and this file holds their only secrets.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&out)
        .unwrap_or_else(|error| die(&format!("{out}: {error} (give --out a new file name)")));
    file.write_all(&serde_json::to_vec_pretty(&registry).expect("json"))
        .unwrap_or_else(|error| die(&format!("write {out}: {error}")));
    let body = serde_json::to_vec(&registry).expect("json");
    let (status, _) = call(
        &agent,
        &format!("{hub}/api/v1/orgs/{org}/sticks"),
        Some(&session),
        &body,
    );
    if !(200..300).contains(&status) {
        die(&format!(
            "registering the sticks failed (HTTP {status}); check the Hub page for sticks named {prefix}-NNNN"
        ));
    }
    println!("registered {count} sticks ({prefix}-NNNN) in {org}; secrets are in {out}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_unique_valid_ids_and_the_given_secrets() {
        let registry = registry_json(10, "sim-abc123", |n| format!("secret-{n}"));
        let sticks = registry["sticks"].as_array().expect("sticks");
        assert_eq!(sticks.len(), 10);
        let ids: std::collections::BTreeSet<_> = sticks
            .iter()
            .map(|s| s["stick_id"].as_str().expect("id"))
            .collect();
        assert_eq!(ids.len(), 10);
        assert!(ids.iter().all(|id| StickId::parse(id).is_ok()));
        assert_eq!(sticks[2]["token"], "secret-3");
        assert_eq!(sticks[0]["stick_id"], "sim-abc123-0001");
    }

    #[test]
    fn the_hub_address_must_be_https_or_exactly_loopback() {
        for good in [
            "https://hub.dev.contestkeeper.com",
            "https://hub.example.org:8443/x",
            "http://localhost",
            "http://localhost:8088",
            "http://127.0.0.1:8088",
            "http://[::1]:8088",
        ] {
            assert!(hub_allowed(good), "{good}");
        }
        for bad in [
            "",
            "http://",
            "https://",
            "ftp://hub.example.org",
            "hub.example.org",
            "http://hub.example.org",
            "http://localhost.example.com",
            "http://localhost.example.com:8088",
            "http://127.0.0.1.example.com",
            "http://localhost@evil.example",
            "http://evil.example@localhost",
            "https://user@hub.example.org",
            "http://localhost\\@evil.example",
            "http://[::1].example.com",
            "HTTP://localhost",
        ] {
            assert!(!hub_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_pairing_answer_is_understood_or_refused() {
        assert_eq!(pairing_answer(r#"{"status":"waiting"}"#), Pairing::Waiting);
        assert_eq!(
            pairing_answer(r#"{"status":"approved","token":"abc"}"#),
            Pairing::Approved("abc".to_owned())
        );
        for hostile in [
            "",
            "not json",
            "[]",
            "null",
            "{}",
            r#"{"status":"approved"}"#,
            r#"{"status":"approved","token":""}"#,
            r#"{"status":"approved","token":7}"#,
            r#"{"status":"denied"}"#,
            r#"{"status":["waiting"]}"#,
        ] {
            assert_eq!(pairing_answer(hostile), Pairing::Unknown, "{hostile}");
        }
    }

    #[test]
    fn random_secrets_differ() {
        let a = ck_crypto::generate_stick_token().expose().to_owned();
        let b = ck_crypto::generate_stick_token().expose().to_owned();
        assert_ne!(a, b);
        assert!(!a.starts_with("simulated-secret"));
    }
}

/// Latencies in milliseconds and error counts, per kind of call.
#[derive(Default)]
struct Results {
    ok: BTreeMap<&'static str, Vec<f64>>,
    errors: BTreeMap<&'static str, BTreeMap<String, u64>>,
}

fn now_text() -> String {
    OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .expect("zero")
        .format(&Rfc3339)
        .expect("format")
}

fn run(args: &[String]) {
    let hub = option(args, "--hub").unwrap_or_else(|| usage());
    let file = option(args, "--registry").unwrap_or_else(|| usage());
    let minutes = number(args, "--minutes", 30);
    let heartbeat_s = number(args, "--heartbeat-s", 15);
    let event_s = number(args, "--event-s", 10);
    let entries = number(args, "--entries", 20);

    let registry: Value = serde_json::from_slice(&fs::read(&file).expect("read")).expect("json");
    let sticks: Vec<(String, String)> = registry["sticks"]
        .as_array()
        .expect("sticks")
        .iter()
        .map(|s| {
            (
                s["stick_id"].as_str().expect("id").to_owned(),
                s["token"].as_str().expect("token").to_owned(),
            )
        })
        .collect();
    println!(
        "{} sticks, heartbeat every {heartbeat_s} s, an event of {entries} requests every {event_s} s, {minutes} min",
        sticks.len()
    );

    let results = Arc::new(Mutex::new(Results::default()));
    let end = Instant::now() + Duration::from_secs(minutes * 60);
    let handles: Vec<_> = sticks
        .into_iter()
        .enumerate()
        .map(|(index, (id, token))| {
            let (hub, results) = (hub.clone(), Arc::clone(&results));
            thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || {
                    stick(
                        &hub,
                        &id,
                        &token,
                        index,
                        heartbeat_s,
                        event_s,
                        entries,
                        end,
                        &results,
                    );
                })
                .expect("a thread")
        })
        .collect();
    for handle in handles {
        let _ = handle.join();
    }
    report(&results.lock().expect("results"), minutes);
}

#[allow(clippy::too_many_arguments)]
fn stick(
    hub: &str,
    id: &str,
    token: &str,
    index: usize,
    heartbeat_s: u64,
    event_s: u64,
    entries: u64,
    end: Instant,
    results: &Mutex<Results>,
) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    let stick_id = StickId::parse(id).expect("id");
    let secret = Token::new(token);
    let boot = format!("boot-{index}");
    // Spread the start over one heartbeat period.
    let offset = Duration::from_millis(index as u64 * 7919 % (heartbeat_s * 1000));
    thread::sleep(offset);

    let (mut heartbeat_seq, mut event_seq) = (0_u64, 0_u64);
    let mut previous_hash = FIRST_PREV_HASH.to_owned();
    let started = Instant::now();
    let (mut next_heartbeat, mut next_event) = (Instant::now(), Instant::now());
    while Instant::now() < end {
        let now = Instant::now();
        if now >= next_heartbeat {
            heartbeat_seq += 1;
            let body = serde_json::to_vec(&Heartbeat {
                stick_id: stick_id.clone(),
                boot_id: boot.clone(),
                seq: heartbeat_seq,
                sent_at: now_text().parse().expect("time"),
                uptime_s: started.elapsed().as_secs(),
                hostname: format!("sim-{index}"),
                image_version: "ck-os loadsim".to_owned(),
                config_sha256: "0".repeat(64),
                team: format!("Team {index}"),
                site: "Simulated lab".to_owned(),
                recording: RecorderStatus {
                    mode: RecordingMode::Low,
                    state: RecorderState::Recording,
                },
                screen_unlock: false,
                screenshot: false,
                recording_control: false,
                allowed_sites_sha256: None,
                firewall: None,
                identity_required: None,
                event_head: None,
                config_trust: None,
                connectivity: None,
                capabilities: Vec::new(),
                contest_window_sha256: None,
                queue: None,
                protection: None,
                clock_offset_ms: None,
                devices_sha256: None,
            })
            .expect("json");
            send(
                &agent,
                hub,
                "/api/v1/heartbeat",
                id,
                &secret,
                &body,
                "heartbeat",
                results,
            );
            next_heartbeat += Duration::from_secs(heartbeat_s);
        }
        if now >= next_event {
            event_seq += 1;
            let event = Event {
                stick_id: stick_id.clone(),
                boot_id: boot.clone(),
                seq: event_seq,
                prev_hash: previous_hash.clone(),
                sent_at: now_text().parse().expect("time"),
                kind: EventKind::Network,
                payload: network_payload(entries, index, event_seq),
            };
            let body = event.canonical_bytes();
            let ok = send(
                &agent,
                hub,
                "/api/v1/events",
                id,
                &secret,
                &body,
                "event",
                results,
            );
            if ok {
                previous_hash = ck_crypto::sha256_hex(&body);
            } else {
                // A failed event is sent again with the same number, as a real stick does.
                event_seq -= 1;
            }
            next_event += Duration::from_secs(event_s);
        }
        let wake = next_heartbeat.min(next_event).min(end);
        thread::sleep(wake.saturating_duration_since(Instant::now()));
    }
}

/// A batch like a browsing contestant's: pages, a few refused sites and many background files.
fn network_payload(entries: u64, index: usize, seq: u64) -> Value {
    let list: Vec<Value> = (0..entries)
        .map(|i| {
            let refused = i % 11 == 0;
            json!({
                "t": 1_800_000_000_u64 + seq * 10 + i,
                "method": if i % 7 == 0 { "POST" } else { "GET" },
                "host": if refused { "chat.example.net".to_owned() } else { format!("site{}.example.org:443", (index + i as usize) % 9) },
                "path": format!("/problems/{}/{}", seq % 40, i),
                "status": if refused { 403 } else { 200 },
                "result": if refused { "NONE_NONE/403" } else { "TCP_MISS/200" },
                "bytes": 800 + i * 37,
                "ms": 20 + i * 3,
                "type": "text/html",
            })
        })
        .collect();
    json!({ "entries": list })
}

#[allow(clippy::too_many_arguments)]
fn send(
    agent: &ureq::Agent,
    hub: &str,
    path: &str,
    id: &str,
    secret: &Token,
    body: &[u8],
    kind: &'static str,
    results: &Mutex<Results>,
) -> bool {
    let signature = ck_crypto::sign(secret, body);
    let began = Instant::now();
    let answer = agent
        .post(format!("{hub}{path}"))
        .header(STICK_HEADER, id)
        .header(SIGNATURE_HEADER, &signature)
        .send(body);
    let ms = began.elapsed().as_secs_f64() * 1000.0;
    let mut results = results.lock().expect("results");
    match answer {
        Ok(response) if response.status().is_success() => {
            results.ok.entry(kind).or_default().push(ms);
            true
        }
        Ok(response) => {
            *results
                .errors
                .entry(kind)
                .or_default()
                .entry(format!("HTTP {}", response.status().as_u16()))
                .or_default() += 1;
            false
        }
        Err(error) => {
            *results
                .errors
                .entry(kind)
                .or_default()
                .entry(format!("{error}"))
                .or_default() += 1;
            false
        }
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[at]
}

fn report(results: &Results, minutes: u64) {
    println!("\nkind        ok     errors   p50 ms   p95 ms   p99 ms   max ms   per second");
    for kind in ["heartbeat", "event"] {
        let mut times = results.ok.get(kind).cloned().unwrap_or_default();
        times.sort_by(f64::total_cmp);
        let errors: u64 = results.errors.get(kind).map_or(0, |m| m.values().sum());
        println!(
            "{kind:<10} {:>6} {errors:>8} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>11.1}",
            times.len(),
            percentile(&times, 0.50),
            percentile(&times, 0.95),
            percentile(&times, 0.99),
            times.last().copied().unwrap_or(0.0),
            times.len() as f64 / (minutes as f64 * 60.0),
        );
        if let Some(kinds) = results.errors.get(kind) {
            for (what, n) in kinds {
                println!("  error: {what} x{n}");
            }
        }
    }
}
