//! A load simulator for the Hub: N fake sticks, each with its own secret, behave like real sticks
//! (boot event, signed heartbeats, network events, commands from the heartbeat reply answered with
//! acknowledgements, self-tests, screenshots and recordings uploaded through the real endpoints),
//! and optionally an organiser drives them the way the dashboard does. The simulator reports how
//! the Hub answered. It is a test tool and is not shipped.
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
//!
//! The stick acts on the commands in the heartbeat reply as the real agent does: it checks the
//! signature, `Command::check` and the replay list, then runs the command (message, note, lock,
//! unlock, shutdown, screenshot, start and stop recording, self-test, resend, pause, resume, set
//! contest window) and sends a `command_ack` event. A `shutdown` ends the boot cleanly: the stick
//! is silent for `--off-s` seconds and starts a new boot (new boot id, sequence numbers from 1,
//! a `boot` event with `clean_shutdown`). A `screenshot` uploads a small synthetic picture as
//! `screenshot-<command id>.jpg` before the ack. While recording, a small synthetic video segment
//! is uploaded every `--recording-s` seconds (`0` switches it off) through
//! `/api/v1/recordings`. The picture and the segments are filler bytes, not a decodable image
//! or video: the Hub checks only the JPEG start marker, sizes and hashes.
//!
//! `--drive ORG` makes the run also act as the organiser of ORG. It pairs like `enrol` (open the
//! printed link logged in as an admin of ORG), keeps the session in memory only, and then sends
//! one command per `60 / --drive-per-minute` seconds to the sticks in turn (message, screenshot,
//! self-test, stop and start recording, note, pause, resume, and a shutdown every
//! `--shutdown-every` commands), reads the stick list every `--read-s` seconds and one stick's
//! page (commands, notes, messages, network, recordings, submissions) every `--read-s` seconds,
//! as the dashboard does. The Hub allows 20 commands a minute per account, shared with whoever
//! else uses that account, so the rate is capped at 15. When the sticks stop, the Hub's own state
//! of every command sent is read back, and a screenshot that is done is fetched.
//!
//! `--offline-every S --offline-s L` makes every stick lose the network for `L` seconds out of
//! every `S` (staggered per stick): no heartbeat, no upload and no send, while its network events
//! keep queuing as the real agent's do (heartbeats are not queued: the agent sends the current one
//! only, and the queue refuses new network events at 8000 waiting). On return the queue goes out
//! in order; the summary counts those events as accepted, duplicate (a 409 counts as sent) and
//! lost (refused by the Hub, refused by the full queue, or never sent by the end of the run).
//!
//! `--readers N` (with `--drive`) adds N simulated dashboard readers that reuse the organiser's
//! session and make the four calls the dashboard makes every `--reader-s` seconds (default 5):
//! `/me`, the activity log, the stick list and the allowed sites, reported as `reader_me`,
//! `reader_activity`, `reader_list` and `reader_sites`. `--readers 0` (the default) adds none, and
//! is accepted without `--drive`.
//!
//! `--preload-hours H` makes each stick first send `H` hours of its normal traffic (boot, heartbeats,
//! network events, recording uploads) as fast as the Hub's 120 messages a minute per stick allow
//! (paced at about 109, at most 16 calls at once), with `sent_at` and the recording `started_at` set
//! in the past. The Hub stamps its own receipt time, so the history is stored all at once: it has the
//! volume of `H` hours, not their spread, and the Hub's late-arrival flag will mark these events. The
//! timed run starts when every stick is done; the preload is reported on its own. Heartbeats and
//! events alone are about 100 messages a minute, so 5 hours take about 30 minutes.
//! The Hub sends no request-charge (RU) header, so the report has latency only.
//!
//! What cannot be simulated: **judge submissions**. The Hub learns them from its watchers, which
//! poll the external judge (Codeforces, `VJudge`), so a fake `submission` or `account` event
//! would only make the Hub call the real judges. This tool never sends one.
#![allow(
    clippy::print_stdout,
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_arguments,
    clippy::needless_pass_by_value,
    clippy::needless_range_loop,
    clippy::single_match_else,
    clippy::assigning_clones,
    clippy::match_same_arms,
    clippy::duration_suboptimal_units,
    clippy::format_collect
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Write;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use ck_protocol::{
    AckResult, Action, BootMode, BootReport, Check, CommandAck, ContestWindow, Event, EventHead,
    EventKind, EvidenceKind, EvidenceRef, FIRST_PREV_HASH, GapCause, Heartbeat, HeartbeatReply,
    PauseReport, PauseState, Protection, QueueGap, QueueState, RecorderState, RecorderStatus,
    RecordingMode, Refusal, SIGNATURE_HEADER, STICK_HEADER, SelfTestReport, SelfTestTrigger,
    SignedCommand, StickId, Timestamp, Token, is_valid_command_id, screenshot_file,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn usage() -> ! {
    eprintln!(
        "usage:\n  loadsim registry --sticks N --out FILE\n  loadsim enrol --hub URL --org SLUG \
         [--sticks N] --out FILE\n  loadsim run --hub URL --registry FILE \
         [--minutes M | --seconds S] [--heartbeat-s S] [--event-s S] [--entries N] \
         [--recording-s S] [--recording-kb K] [--off-s S]\n    \
         [--offline-every S --offline-s L]\n    \
         [--drive ORG [--drive-per-minute N] [--read-s S] [--drain-s S] [--shutdown-every N] \
         [--readers N [--reader-s S]] [--cleanup]]\n    [--preload-hours H]"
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

/// A number option within `min..=max`, or the reason it is refused.
fn number_in(args: &[String], name: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    match option(args, name) {
        None => Ok(default),
        Some(text) => text
            .parse::<u64>()
            .ok()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("{name} must be a number from {min} to {max}")),
    }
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

fn new_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

/// One request to the Hub for the pairing. The answer is the status and the body, which is never
/// printed here: it can hold a session.
fn post_json(
    agent: &ureq::Agent,
    url: &str,
    bearer: Option<&str>,
    body: &[u8],
) -> Result<(u16, String), String> {
    let mut request = agent.post(url).header("Content-Type", "application/json");
    if let Some(token) = bearer {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    match request.send(body) {
        Ok(mut response) => Ok((
            response.status().as_u16(),
            response.body_mut().read_to_string().unwrap_or_default(),
        )),
        Err(error) => Err(format!("{url}: {error}")),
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

/// An organisation slug goes into URL paths: lowercase letters, digits and `-` only.
fn valid_slug(slug: &str) -> bool {
    (1..=64).contains(&slug.len())
        && !slug.starts_with('-')
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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

/// Asks the Hub for a pairing code, calls `on_code(code, seconds)` so the person can approve it, and
/// waits for the session. The session is returned to the caller and never printed.
fn pair(
    agent: &ureq::Agent,
    hub: &str,
    poll_every: Duration,
    on_code: impl FnOnce(&str, u64),
) -> Result<String, String> {
    let (status, text) = post_json(agent, &format!("{hub}/api/v1/forge/pairings"), None, b"")?;
    let start: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let (Some(code), Some(poll_key)) = (start["code"].as_str(), start["poll_key"].as_str()) else {
        return Err(format!("the Hub did not start a pairing (HTTP {status})"));
    };
    let seconds = start["expires_in"].as_u64().unwrap_or(300);
    on_code(code, seconds);
    let poll_body = serde_json::to_vec(&json!({ "poll_key": poll_key })).expect("json");
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        if Instant::now() >= deadline {
            return Err("the pairing ended without approval".to_owned());
        }
        thread::sleep(poll_every);
        let (status, text) = post_json(
            agent,
            &format!("{hub}/api/v1/forge/pairings/poll"),
            None,
            &poll_body,
        )?;
        if status != 200 {
            return Err(format!("the pairing was refused or ended (HTTP {status})"));
        }
        match pairing_answer(&text) {
            Pairing::Waiting => {}
            Pairing::Approved(token) => return Ok(token),
            Pairing::Unknown => {
                return Err(
                    "the Hub answered the pairing in a way this tool does not know".to_owned(),
                );
            }
        }
    }
}

fn announce_code(hub: &str, org: &str, code: &str, seconds: u64) {
    println!(
        "Open {hub}/forge/connect?code={code} while logged in as an admin of {org}, and approve it."
    );
    println!("Waiting up to {seconds} s ...");
}

/// Registers fresh simulated sticks in a deployed Hub. Stick ids carry a random part, because an id
/// used anywhere on the Hub is refused, and the secrets are random, so nobody can sign for them.
fn enrol(args: &[String]) {
    let hub = option(args, "--hub").unwrap_or_else(|| usage());
    let hub = hub.trim_end_matches('/');
    let org = option(args, "--org").unwrap_or_else(|| usage());
    let out = option(args, "--out").unwrap_or_else(|| usage());
    let count = number(args, "--sticks", 10);
    let message = enrol_in(
        &new_agent(),
        hub,
        &org,
        count,
        &out,
        Duration::from_secs(3),
        |code, seconds| announce_code(hub, &org, code, seconds),
    )
    .unwrap_or_else(|why| die(&why));
    println!("{message}");
}

fn enrol_in(
    agent: &ureq::Agent,
    hub: &str,
    org: &str,
    count: u64,
    out: &str,
    poll_every: Duration,
    on_code: impl FnOnce(&str, u64),
) -> Result<String, String> {
    if !hub_allowed(hub) {
        return Err(
            "--hub must be an https:// address (http:// only for localhost, 127.0.0.1 or [::1])"
                .to_owned(),
        );
    }
    if !valid_slug(org) {
        return Err(
            "--org must be an organisation slug: lowercase letters, digits and -".to_owned(),
        );
    }
    if !(1..=500).contains(&count) {
        return Err("--sticks must be from 1 to 500".to_owned());
    }
    // Before the pairing, so nobody approves a code only to be refused.
    if std::path::Path::new(out).exists() {
        return Err(format!("{out} exists already (give --out a new file name)"));
    }
    let prefix = format!("sim-{}", random_id(3));
    let registry = registry_json(count, &prefix, |_| {
        ck_crypto::generate_stick_token().expose().to_owned()
    });
    let session = pair(agent, hub, poll_every, on_code)?;
    // The file comes first: the secrets exist only here, so a failed write must not follow a registration.
    // Never replace an earlier registry: its sticks stay on the Hub, and this file holds their only secrets.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(out)
        .map_err(|error| format!("{out}: {error} (give --out a new file name)"))?;
    file.write_all(&serde_json::to_vec_pretty(&registry).expect("json"))
        .map_err(|error| format!("write {out}: {error}"))?;
    let body = serde_json::to_vec(&registry).expect("json");
    let (status, _) = post_json(
        agent,
        &format!("{hub}/api/v1/orgs/{org}/sticks"),
        Some(&session),
        &body,
    )?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "registering the sticks failed (HTTP {status}); check the Hub page for sticks named {prefix}-NNNN"
        ));
    }
    Ok(format!(
        "registered {count} sticks ({prefix}-NNNN) in {org}; secrets are in {out}"
    ))
}

/// `bytes` random bytes as lowercase hex.
fn random_id(bytes: usize) -> String {
    let mut random = vec![0_u8; bytes];
    getrandom::fill(&mut random).expect("random bytes");
    random.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------------------------
// What a run is told to do.

/// The options of `run`, checked.
#[derive(Debug, Clone)]
struct RunOptions {
    hub: String,
    registry: String,
    duration: Duration,
    heartbeat_s: u64,
    event_s: u64,
    entries: u64,
    recording_s: u64,
    recording_kb: u64,
    off_s: u64,
    /// The network is lost for `offline_s` seconds out of every this many; 0 for never.
    offline_every: u64,
    offline_s: u64,
    drive: Option<DriveOptions>,
    /// Hours of traffic each stick sends before the timed run; 0 for none.
    preload: Duration,
    /// After the run the organiser archives and deletes this registry's sticks.
    cleanup: bool,
}

#[derive(Debug, Clone)]
struct DriveOptions {
    org: String,
    /// Time between two commands.
    interval: Duration,
    read_s: u64,
    /// No command is sent in the last `drain_s` seconds, so the last ones can still be answered.
    drain_s: u64,
    /// Every this many commands one is a shutdown; 0 for never.
    shutdown_every: u64,
    /// Simulated dashboard readers, each reading every `reader_s` seconds.
    readers: u64,
    reader_s: u64,
}

impl RunOptions {
    fn parse(args: &[String]) -> Result<Self, String> {
        // A typo must not be ignored: a 30 minute run would measure something else.
        const KNOWN: [&str; 22] = [
            "--hub",
            "--registry",
            "--minutes",
            "--seconds",
            "--heartbeat-s",
            "--event-s",
            "--entries",
            "--recording-s",
            "--recording-kb",
            "--off-s",
            "--drive",
            "--drive-per-minute",
            "--read-s",
            "--drain-s",
            "--shutdown-every",
            "--offline-every",
            "--offline-s",
            "--readers",
            "--reader-s",
            "--cleanup",
            "--preload-hours",
            "run",
        ];
        if let Some(unknown) = args
            .iter()
            .find(|a| a.starts_with("--") && !KNOWN.contains(&a.as_str()))
        {
            return Err(format!("unknown option {unknown}"));
        }
        let hub = option(args, "--hub")
            .ok_or("--hub is required")?
            .trim_end_matches('/')
            .to_owned();
        // The organiser session crosses this connection: the same rule as for `enrol`.
        if !hub_allowed(&hub) {
            return Err(
                "--hub must be an https:// address (http:// only for localhost, 127.0.0.1 or [::1])"
                    .to_owned(),
            );
        }
        let registry = option(args, "--registry").ok_or("--registry is required")?;
        if option(args, "--seconds").is_some() && option(args, "--minutes").is_some() {
            return Err("use --minutes or --seconds, not both".to_owned());
        }
        let duration = if option(args, "--seconds").is_some() {
            Duration::from_secs(number_in(args, "--seconds", 0, 1, 86_400)?)
        } else {
            Duration::from_secs(number_in(args, "--minutes", 30, 1, 1440)? * 60)
        };
        let heartbeat_s = number_in(args, "--heartbeat-s", 15, 1, 3600)?;
        // A flag with no value after it must not fall back to its default.
        for name in [
            "--offline-every",
            "--offline-s",
            "--readers",
            "--reader-s",
            "--preload-hours",
        ] {
            if args.iter().any(|a| a == name) && option(args, name).is_none() {
                return Err(format!("{name} needs a number"));
            }
        }
        let offline_every = number_in(args, "--offline-every", 0, 0, 86_400)?;
        let offline_s = number_in(args, "--offline-s", 30, 1, 86_400)?;
        if offline_every == 0 && option(args, "--offline-s").is_some() {
            return Err("--offline-s needs --offline-every".to_owned());
        }
        if offline_every > 0 && offline_s >= offline_every {
            return Err("--offline-s must be shorter than --offline-every".to_owned());
        }
        // The Hub refuses event number 50,000 of a boot for good; leave the timed run some room.
        let preload = Duration::from_secs(number_in(args, "--preload-hours", 0, 0, 24)? * 3600);
        let event_s = number_in(args, "--event-s", 10, 1, 3600)?;
        if preload.as_secs() / event_s > 40_000 {
            return Err("--preload-hours with this --event-s makes more than 40000 events in one boot, which the Hub refuses".to_owned());
        }
        let drive = match option(args, "--drive") {
            None if args.iter().any(|a| a == "--drive") => {
                return Err("--drive needs an organisation slug".to_owned());
            }
            None => None,
            Some(org) => {
                if !valid_slug(&org) {
                    return Err(
                        "--drive must be an organisation slug: lowercase letters, digits and -"
                            .to_owned(),
                    );
                }
                // The Hub allows 20 commands a minute per account, and the person's own clicks count.
                let per_minute = number_in(args, "--drive-per-minute", 6, 1, 15)?;
                Some(DriveOptions {
                    org,
                    interval: Duration::from_millis(60_000 / per_minute),
                    read_s: number_in(args, "--read-s", 5, 1, 300)?,
                    drain_s: number_in(args, "--drain-s", 60.max(4 * heartbeat_s), 0, 3600)?,
                    shutdown_every: number_in(args, "--shutdown-every", 12, 0, 1000)?,
                    readers: number_in(args, "--readers", 0, 0, 100)?,
                    reader_s: number_in(args, "--reader-s", 5, 1, 300)?,
                })
            }
        };
        // `--readers 0` says "none" and needs nothing.
        if drive.is_none()
            && (number_in(args, "--readers", 0, 0, 100)? > 0
                || option(args, "--reader-s").is_some())
        {
            return Err(
                "--readers and --reader-s need --drive (they reuse its session)".to_owned(),
            );
        }
        if drive
            .as_ref()
            .is_some_and(|d| d.drain_s >= duration.as_secs())
        {
            return Err(
                "--drain-s must be shorter than the run, or no command is ever sent".to_owned(),
            );
        }
        let cleanup = args.iter().any(|a| a == "--cleanup");
        // Cleanup archives and deletes as the organiser: without --drive there is no session to do it with.
        if cleanup && drive.is_none() {
            return Err("--cleanup needs --drive (it uses the organiser's session)".to_owned());
        }
        Ok(Self {
            hub,
            registry,
            duration,
            heartbeat_s,
            event_s,
            entries: number_in(args, "--entries", 20, 0, 1000)?,
            recording_s: number_in(args, "--recording-s", 120, 0, 3600)?,
            recording_kb: number_in(args, "--recording-kb", 256, 1, 8192)?,
            off_s: number_in(args, "--off-s", 20, 1, 600)?,
            offline_every,
            offline_s,
            drive,
            preload,
            cleanup,
        })
    }
}

/// `(stick id, secret)` of every stick of a registry file, or why the file cannot be used.
fn read_sticks(file: &str) -> Result<Vec<(String, String)>, String> {
    let bytes = fs::read(file).map_err(|error| format!("{file}: {error}"))?;
    sticks_of(&bytes)
}

fn sticks_of(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    let registry: Value =
        serde_json::from_slice(bytes).map_err(|_| "the registry is not JSON".to_owned())?;
    let list = registry["sticks"]
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or("the registry has no sticks")?;
    list.iter()
        .map(|s| match (s["stick_id"].as_str(), s["token"].as_str()) {
            (Some(id), Some(token)) if StickId::parse(id).is_ok() && !token.is_empty() => {
                Ok((id.to_owned(), token.to_owned()))
            }
            _ => Err("a stick of the registry has no valid id or token".to_owned()),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The numbers.

/// Latencies in milliseconds and error counts, per kind of call, and what happened to commands.
#[derive(Default)]
struct Results {
    ok: BTreeMap<&'static str, Vec<f64>>,
    errors: BTreeMap<&'static str, BTreeMap<String, u64>>,
    flow: Flow,
}

#[derive(Default)]
struct Flow {
    /// Sticks that had a heartbeat accepted: the Hub knows their capabilities from then on.
    ready: BTreeSet<String>,
    /// Commands the organiser sent: id -> (stick, action type).
    sent: BTreeMap<String, (String, String)>,
    /// Commands a stick received in a heartbeat reply (the organiser's and the Hub's own).
    seen: BTreeSet<String>,
    /// Commands whose ack event the Hub took in: id -> result.
    acked: BTreeMap<String, &'static str>,
    /// The Hub's own state of each command sent, read after the run.
    finals: BTreeMap<String, String>,
    /// The preload's calls that were taken and that were refused.
    preload_ok: u64,
    preload_errors: u64,
    screenshots: u64,
    recordings: u64,
    upload_failures: u64,
    pictures_ok: u64,
    pictures_bad: u64,
    unreadable_replies: u64,
    tally: Tally,
}

/// What a stick did, added up per run.
#[derive(Default, Clone, Copy)]
struct Tally {
    boots: u64,
    self_tests: u64,
    resent: u64,
    gaps: u64,
    /// Events held back by a lost network: replayed and taken, taken as duplicates (409),
    /// refused by the Hub for good (400), refused by the full queue, and still unsent at the end.
    held_ok: u64,
    held_dup: u64,
    held_rejected: u64,
    held_full: u64,
    held_unsent: u64,
}

impl Tally {
    fn add(&mut self, other: Self) {
        self.boots += other.boots;
        self.self_tests += other.self_tests;
        self.resent += other.resent;
        self.gaps += other.gaps;
        self.held_ok += other.held_ok;
        self.held_dup += other.held_dup;
        self.held_rejected += other.held_rejected;
        self.held_full += other.held_full;
        self.held_unsent += other.held_unsent;
    }
}

struct Ctx {
    agent: ureq::Agent,
    hub: String,
    results: Mutex<Results>,
}

impl Ctx {
    fn new(hub: &str) -> Self {
        Self {
            agent: new_agent(),
            hub: hub.to_owned(),
            results: Mutex::new(Results::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Results> {
        self.results.lock().expect("results")
    }

    fn record(&self, kind: &'static str, ms: f64, outcome: Result<u16, String>) {
        let mut results = self.lock();
        let failure = match outcome {
            Ok(status) if (200..300).contains(&status) => {
                results.ok.entry(kind).or_default().push(ms);
                return;
            }
            Ok(status) => format!("HTTP {status}"),
            Err(error) => error,
        };
        *results
            .errors
            .entry(kind)
            .or_default()
            .entry(failure)
            .or_default() += 1;
    }
}

/// The biggest answer body read: a heartbeat reply with commands is a few kilobytes.
const MAX_REPLY: u64 = 256 * 1024;

struct Reply {
    /// 0 when the Hub could not be reached.
    status: u16,
    body: Vec<u8>,
}

/// One timed call. A failure is counted under `kind`, never fatal: the Hub restarts during a run.
fn request(
    ctx: &Ctx,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    kind: &'static str,
) -> Reply {
    let url = format!("{}{path}", ctx.hub);
    let began = Instant::now();
    let answer = match method {
        "GET" => {
            let mut call = ctx.agent.get(&url);
            for (name, value) in headers {
                call = call.header(*name, value.as_str());
            }
            call.call()
        }
        "DELETE" => {
            let mut call = ctx.agent.delete(&url);
            for (name, value) in headers {
                call = call.header(*name, value.as_str());
            }
            call.call()
        }
        "PUT" => {
            let mut call = ctx.agent.put(&url);
            for (name, value) in headers {
                call = call.header(*name, value.as_str());
            }
            call.send(body)
        }
        _ => {
            let mut call = ctx.agent.post(&url);
            for (name, value) in headers {
                call = call.header(*name, value.as_str());
            }
            call.send(body)
        }
    };
    let ms = began.elapsed().as_secs_f64() * 1000.0;
    match answer {
        Ok(mut response) => {
            let status = response.status().as_u16();
            let body = response
                .body_mut()
                .with_config()
                .limit(MAX_REPLY)
                .read_to_vec()
                .unwrap_or_default();
            // The Hub already has the event: the stick counts it as sent, so it is not an error.
            if kind == "event" && status == 409 {
                ctx.record("event_dup", ms, Ok(200));
            } else {
                ctx.record(kind, ms, Ok(status));
            }
            Reply { status, body }
        }
        Err(error) => {
            ctx.record(kind, ms, Err(format!("{error}")));
            Reply {
                status: 0,
                body: Vec::new(),
            }
        }
    }
}

/// A call signed with the stick's secret, the way the agent signs.
fn stick_call(
    ctx: &Ctx,
    method: &str,
    path: &str,
    id: &str,
    secret: &Token,
    signed: &[u8],
    extra: &[(&str, String)],
    body: &[u8],
    kind: &'static str,
) -> Reply {
    let mut headers = vec![
        (STICK_HEADER, id.to_owned()),
        (SIGNATURE_HEADER, ck_crypto::sign(secret, signed)),
    ];
    headers.extend(extra.iter().cloned());
    request(ctx, method, path, &headers, body, kind)
}

// ---------------------------------------------------------------------------------------------
// The simulated stick.

/// An event made and waiting to be sent, as its exact bytes: a retry sends the same bytes.
struct Queued {
    seq: u64,
    body: Vec<u8>,
    /// Set for a `command_ack`: the command it answers and the result.
    ack: Option<(String, &'static str)>,
    /// Made or still waiting while the network was lost.
    held: bool,
}

/// Network events are refused at this many waiting, as the agent's queue keeps room for evidence.
const NETWORK_ROOM: usize = 8000;

/// Whether the network of stick `index` is lost `elapsed` into the run: down for the last
/// `down_s` seconds of every `every_s` seconds, the cycle shifted per stick so they do not all
/// drop together. `every_s == 0` is never.
fn net_down(elapsed: Duration, index: usize, every_s: u64, down_s: u64) -> bool {
    if every_s == 0 {
        return false;
    }
    let cycle = every_s * 1000;
    let phase = (elapsed.as_millis() as u64 + index as u64 * 7919) % cycle;
    phase >= cycle - down_s.min(every_s) * 1000
}

/// The events of this boot kept so a `resend` can send them again.
const KEPT_EVENTS: usize = 1000;
/// The most commands taken from one reply.
const MAX_COMMANDS_PER_REPLY: usize = 32;

struct Sim {
    index: usize,
    stick: StickId,
    boot: String,
    booted: Instant,
    heartbeat_seq: u64,
    event_seq: u64,
    prev_hash: String,
    head: Option<EventHead>,
    /// Events not yet accepted, this boot and an earlier one: a shutdown does not lose them.
    queue: VecDeque<Queued>,
    kept: BTreeMap<u64, Vec<u8>>,
    /// Commands already run or refused: a command comes again in every reply until its ack lands.
    done: BTreeSet<String>,
    recording: bool,
    locked: bool,
    paused_until: Option<Instant>,
    window: Option<ContestWindow>,
    offset_ms: Option<i64>,
    shutdown: bool,
    /// Screenshot commands to take and upload; the ack follows the upload.
    shots: Vec<String>,
    /// Events `resend` asked for: sent again as they were.
    resend_out: Vec<Vec<u8>>,
    /// Command ids seen in a reply since the loop last looked.
    just_seen: Vec<String>,
    unreadable: u64,
    tally: Tally,
    /// How far back events and heartbeats are dated: not zero only while preloading history.
    back: Duration,
    /// The number of the last recording segment of this boot, the preload's included.
    segment: u64,
}

/// The time `back` ago.
fn text_back(back: Duration) -> String {
    (OffsetDateTime::now_utc() - back)
        .replace_nanosecond(0)
        .expect("zero")
        .format(&Rfc3339)
        .expect("format")
}

impl Sim {
    /// A stick that has just booted. `previous` is the boot before, when there was one.
    fn new(index: usize, stick: StickId, previous: Option<String>) -> Self {
        Self::new_back(index, stick, previous, Duration::ZERO)
    }

    /// A stick that booted `back` ago.
    fn new_back(index: usize, stick: StickId, previous: Option<String>, back: Duration) -> Self {
        let mut sim = Self {
            index,
            stick,
            boot: String::new(),
            booted: Instant::now(),
            heartbeat_seq: 0,
            event_seq: 0,
            prev_hash: FIRST_PREV_HASH.to_owned(),
            head: None,
            queue: VecDeque::new(),
            kept: BTreeMap::new(),
            done: BTreeSet::new(),
            recording: true,
            locked: false,
            paused_until: None,
            window: None,
            offset_ms: None,
            shutdown: false,
            shots: Vec::new(),
            resend_out: Vec::new(),
            just_seen: Vec::new(),
            unreadable: 0,
            tally: Tally::default(),
            back,
            segment: 0,
        };
        sim.boot_up(previous);
        sim
    }

    /// Starts a boot: a new boot id, the chains from 1, then the `boot` event and the boot self-test.
    /// The last boot always ended cleanly: this tool never loses power.
    fn boot_up(&mut self, previous: Option<String>) {
        self.boot = format!("boot-{}", random_id(6));
        self.booted = Instant::now();
        self.heartbeat_seq = 0;
        self.event_seq = 0;
        self.prev_hash = FIRST_PREV_HASH.to_owned();
        self.head = None;
        self.kept.clear();
        self.recording = true;
        self.locked = false;
        self.paused_until = None;
        self.shutdown = false;
        self.shots.clear();
        self.resend_out.clear();
        let report = BootReport {
            image_version: "ck-os loadsim".to_owned(),
            protection: Protection {
                secure_boot: true,
                verity: true,
                signed_uki: true,
                boot_mode: BootMode::Uefi,
            },
            fingerprint_sha256: ck_crypto::sha256_hex(self.stick.as_str().as_bytes()),
            previous_boot_id: previous,
            clean_shutdown: true,
        };
        self.push(
            EventKind::Boot,
            serde_json::to_value(report).expect("json"),
            None,
        );
        self.self_test(SelfTestTrigger::Boot);
        self.tally.boots += 1;
    }

    /// The stick has shut down and starts again.
    fn reboot(&mut self) {
        let previous = self.boot.clone();
        self.boot_up(Some(previous));
    }

    /// Makes an event: it joins the chain at once, as on a real stick, and waits in the queue.
    fn push(&mut self, kind: EventKind, payload: Value, ack: Option<(String, &'static str)>) {
        self.event_seq += 1;
        let event = Event {
            stick_id: self.stick.clone(),
            boot_id: self.boot.clone(),
            seq: self.event_seq,
            prev_hash: self.prev_hash.clone(),
            sent_at: self.stamp(),
            kind,
            payload,
        };
        let body = event.canonical_bytes();
        let hash = ck_crypto::sha256_hex(&body);
        self.head = Some(EventHead {
            seq: event.seq,
            hash: hash.clone(),
        });
        self.prev_hash = hash;
        self.kept.insert(event.seq, body.clone());
        if self.kept.len() > KEPT_EVENTS {
            self.kept.pop_first();
        }
        self.queue.push_back(Queued {
            seq: event.seq,
            body,
            ack,
            held: false,
        });
    }

    fn stamp(&self) -> Timestamp {
        text_back(self.back).parse().expect("time")
    }

    fn self_test(&mut self, trigger: SelfTestTrigger) {
        let checks = ["lang.cpp", "proxy.hub", "disk.free", "clock.sync"]
            .iter()
            .enumerate()
            .map(|(at, name)| Check {
                name: (*name).to_owned(),
                ok: true,
                detail: None,
                duration_ms: 10 + at as u64 * 7,
            })
            .collect();
        let report = SelfTestReport { trigger, checks };
        self.push(
            EventKind::SelfTest,
            serde_json::to_value(report).expect("json"),
            None,
        );
        self.tally.self_tests += 1;
    }

    fn heartbeat(&mut self, now: Instant) -> Vec<u8> {
        self.heartbeat_seq += 1;
        let heartbeat = Heartbeat {
            stick_id: self.stick.clone(),
            boot_id: self.boot.clone(),
            seq: self.heartbeat_seq,
            sent_at: self.stamp(),
            uptime_s: now.saturating_duration_since(self.booted).as_secs(),
            hostname: format!("sim-{}", self.index),
            image_version: "ck-os loadsim".to_owned(),
            config_sha256: "0".repeat(64),
            team: format!("Team {}", self.index),
            site: "Simulated lab".to_owned(),
            recording: RecorderStatus {
                mode: RecordingMode::Low,
                state: if self.recording {
                    RecorderState::Recording
                } else {
                    RecorderState::Off
                },
            },
            screen_unlock: false,
            screenshot: true,
            recording_control: true,
            allowed_sites_sha256: None,
            firewall: None,
            identity_required: None,
            event_head: self.head.clone(),
            config_trust: None,
            connectivity: None,
            devices_sha256: None,
            battery: None,
            // Not `session` (it needs a boot key) and not `fallback`.
            capabilities: ["resend", "self_test", "pause", "evidence", "countdown"]
                .map(str::to_owned)
                .to_vec(),
            contest_window_sha256: self.window.as_ref().map(ContestWindow::sha256),
            queue: Some(QueueState {
                pending: u32::try_from(self.queue.len()).unwrap_or(u32::MAX),
                oldest_pending_seq: self.queue.front().map(|q| q.seq),
                disk_free_mb: 8192,
                recordings_pending: 0,
                full_since: None,
            }),
            protection: Some(Protection {
                secure_boot: true,
                verity: true,
                signed_uki: true,
                boot_mode: BootMode::Uefi,
            }),
            clock_offset_ms: self.offset_ms,
        };
        serde_json::to_vec(&heartbeat).expect("json")
    }

    /// Acts on the commands in a heartbeat reply, as the agent does: the signature, `Command::check`,
    /// the replay list, then the action. Anything unreadable is ignored and counted.
    fn handle_reply(&mut self, secret: &Token, text: &[u8], now: OffsetDateTime) {
        let Ok(reply) = serde_json::from_slice::<HeartbeatReply>(text) else {
            self.unreadable += 1;
            return;
        };
        if let Some(hub_time) = reply.hub_time {
            let offset = now - hub_time.as_offset_date_time();
            self.offset_ms = i64::try_from(offset.whole_milliseconds()).ok();
        }
        for signed in reply.commands.into_iter().take(MAX_COMMANDS_PER_REPLY) {
            self.handle_command(secret, &signed, now);
        }
    }

    fn handle_command(&mut self, secret: &Token, signed: &SignedCommand, now: OffsetDateTime) {
        let command = &signed.command;
        if self.done.contains(&command.id) {
            return;
        }
        self.done.insert(command.id.clone());
        self.just_seen.push(command.id.clone());
        let verdict = ck_crypto::verify_command_tagged(secret, signed)
            .and_then(|()| command.check(&self.stick, Timestamp::from(now)));
        if let Err(refusal) = verdict {
            self.ack(&command.id, AckResult::Refused, Some(refusal));
            return;
        }
        let id = command.id.clone();
        let result = match &command.action {
            Action::Message { .. } => AckResult::Ok,
            Action::Note { text } => {
                let evidence = EvidenceRef {
                    sha256: ck_crypto::sha256_hex(text.as_bytes()),
                    size: text.len() as u64,
                    kind: EvidenceKind::Log,
                };
                self.push(
                    EventKind::Evidence,
                    serde_json::to_value(evidence).expect("json"),
                    None,
                );
                AckResult::Ok
            }
            Action::LockScreen => {
                self.locked = true;
                AckResult::Ok
            }
            Action::UnlockScreen => {
                self.locked = false;
                AckResult::Ok
            }
            Action::Shutdown => {
                self.shutdown = true;
                AckResult::Ok
            }
            Action::Screenshot => {
                // The picture is uploaded first and the ack follows its result.
                self.shots.push(id);
                return;
            }
            Action::StartRecording => {
                self.recording = true;
                AckResult::Ok
            }
            Action::StopRecording => {
                self.recording = false;
                AckResult::Ok
            }
            Action::SelfTest => {
                self.self_test(SelfTestTrigger::Command);
                AckResult::Ok
            }
            Action::Pause { minutes, .. } => {
                self.paused_until =
                    Some(Instant::now() + Duration::from_secs(u64::from(*minutes) * 60));
                self.pause_event(PauseState::Started, Some(id.clone()));
                AckResult::Ok
            }
            Action::Resume => {
                if self.paused_until.take().is_some() {
                    self.pause_event(PauseState::Ended, Some(id.clone()));
                }
                AckResult::Ok
            }
            Action::Resend {
                boot_id,
                from_seq,
                to_seq,
            } => {
                self.resend(boot_id, *from_seq, *to_seq);
                AckResult::Ok
            }
            Action::SetContestWindow { start, end } => {
                self.window = Some(ContestWindow {
                    start: *start,
                    end: *end,
                });
                AckResult::Ok
            }
            Action::SetIdentityRequired { .. } => AckResult::Ok,
            // Allowed-site lists and anything newer are not simulated; the Hub sends the lists only
            // to a stick that reports them, and this one does not.
            _ => AckResult::Failed,
        };
        self.ack(&id, result, None);
    }

    fn pause_event(&mut self, state: PauseState, command_id: Option<String>) {
        let report = PauseReport { state, command_id };
        self.push(
            EventKind::Pause,
            serde_json::to_value(report).expect("json"),
            None,
        );
    }

    /// Ends a pause that ran out on its own.
    fn tick(&mut self, now: Instant) {
        if self.paused_until.is_some_and(|until| until <= now) {
            self.paused_until = None;
            self.pause_event(PauseState::Ended, None);
        }
    }

    fn ack(&mut self, id: &str, result: AckResult, refusal: Option<Refusal>) {
        let name = match result {
            AckResult::Ok => "ok",
            AckResult::Refused => "refused",
            AckResult::Failed => "failed",
        };
        let ack = CommandAck {
            command_id: id.to_owned(),
            result,
            refusal,
        };
        self.push(
            EventKind::CommandAck,
            serde_json::to_value(ack).expect("json"),
            Some((id.to_owned(), name)),
        );
    }

    /// Sends again what the Hub is missing: the events still kept go out as they were, the rest is
    /// reported as a `queue_gap` with cause `resend_missing`.
    fn resend(&mut self, boot_id: &str, from: u64, to: u64) {
        let mut gaps: Vec<(u64, u64)> = Vec::new();
        let this_boot = boot_id == self.boot;
        for seq in from..=to {
            match this_boot.then(|| self.kept.get(&seq)).flatten() {
                Some(body) => {
                    self.resend_out.push(body.clone());
                    self.tally.resent += 1;
                }
                None => match gaps.last_mut() {
                    Some(last) if last.1 + 1 == seq => last.1 = seq,
                    _ => gaps.push((seq, seq)),
                },
            }
        }
        for (from_seq, to_seq) in gaps {
            let gap = QueueGap {
                boot_id: Some(boot_id.to_owned()),
                from_seq,
                to_seq,
                cause: GapCause::ResendMissing,
            };
            self.push(
                EventKind::QueueGap,
                serde_json::to_value(gap).expect("json"),
                None,
            );
            self.tally.gaps += 1;
        }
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

// ---------------------------------------------------------------------------------------------
// Uploads.

/// Filler bytes that are the same every time for the same `seed`: a retry after a restart sends the
/// same file again and the Hub resumes it.
fn filler(seed: &str, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 32);
    let mut round = 0_u32;
    while out.len() < len {
        out.extend(ck_crypto::sha256_hex(format!("{seed}/{round}").as_bytes()).bytes());
        round += 1;
    }
    out.truncate(len);
    out
}

/// A small synthetic picture: the JPEG start marker and an end marker around filler. The Hub checks
/// only the marker; it does not decode a picture, and no browser will.
fn synthetic_picture(seed: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    bytes.extend_from_slice(b"JFIF\0");
    bytes.extend(filler(seed, 4096));
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    bytes
}

/// The id the Hub gives an upload goes into URL paths: letters and digits only.
fn is_upload_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The Hub's chunk size; the Hub refuses chunks of any other size but the last.
const CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Uploads `bytes` as `file` (`kind` is `video` or `snapshot`): start, the chunks the Hub still
/// wants, complete. Safe to repeat: the Hub says how far an earlier try got.
fn upload(
    ctx: &Ctx,
    id: &str,
    secret: &Token,
    file: &str,
    kind: &str,
    bytes: &[u8],
    duration_s: Option<u64>,
    started_back: Duration,
) -> Result<(), String> {
    let mut start = json!({
        "file": file, "kind": kind, "size": bytes.len(),
        "sha256": ck_crypto::sha256_hex(bytes),
    });
    if let Some(seconds) = duration_s {
        start["duration_s"] = json!(seconds);
        start["started_at"] = json!(text_back(started_back));
    }
    let body = serde_json::to_vec(&start).expect("json");
    let json_type = ("Content-Type", "application/json".to_owned());
    let began = stick_call(
        ctx,
        "POST",
        "/api/v1/recordings",
        id,
        secret,
        &body,
        std::slice::from_ref(&json_type),
        &body,
        "upload_start",
    );
    let status: Value = serde_json::from_slice(&began.body).unwrap_or(Value::Null);
    let (Some(upload_id), Some(next)) = (status["id"].as_str(), status["next_chunk"].as_u64())
    else {
        return Err(format!("start: HTTP {}", began.status));
    };
    if !is_upload_id(upload_id) || status["chunk_size"].as_u64() != Some(CHUNK_BYTES as u64) {
        return Err("start: the Hub's answer is not one this tool follows".to_owned());
    }
    if status["complete"].as_bool() != Some(true) {
        let chunks: Vec<&[u8]> = bytes.chunks(CHUNK_BYTES).collect();
        for index in usize::try_from(next).unwrap_or(usize::MAX)..chunks.len() {
            let chunk = chunks[index];
            let sha = ck_crypto::sha256_hex(chunk);
            let text = format!("ck-recording-chunk\n{upload_id}\n{index}\n{sha}");
            let put = stick_call(
                ctx,
                "PUT",
                &format!("/api/v1/recordings/{upload_id}/chunks/{index}"),
                id,
                secret,
                text.as_bytes(),
                &[
                    ("x-ck-chunk-sha256", sha),
                    ("Content-Type", "application/octet-stream".to_owned()),
                ],
                chunk,
                "upload_chunk",
            );
            if !(200..300).contains(&put.status) {
                return Err(format!("chunk {index}: HTTP {}", put.status));
            }
        }
        let text = format!("ck-recording-complete\n{upload_id}");
        let done = stick_call(
            ctx,
            "POST",
            &format!("/api/v1/recordings/{upload_id}/complete"),
            id,
            secret,
            text.as_bytes(),
            &[json_type],
            b"",
            "upload_done",
        );
        if !(200..300).contains(&done.status) {
            return Err(format!("complete: HTTP {}", done.status));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The loop of one stick.

/// Sends what is queued, in order, until the Hub does not take one. A 409 means the Hub has it
/// already, which counts as sent; a 400 is an event the Hub will never take, dropped as an agent
/// does; anything else keeps the event for the next try.
fn flush(sim: &mut Sim, ctx: &Ctx, id: &str, secret: &Token, limit: usize) {
    for _ in 0..limit {
        let Some(front) = sim.queue.front() else {
            return;
        };
        let reply = stick_call(
            ctx,
            "POST",
            "/api/v1/events",
            id,
            secret,
            &front.body,
            &[],
            &front.body,
            "event",
        );
        match reply.status {
            200..=299 | 409 | 400 => {
                if let Some(sent) = sim.queue.pop_front() {
                    if sent.held {
                        match reply.status {
                            409 => sim.tally.held_dup += 1,
                            400 => sim.tally.held_rejected += 1,
                            _ => sim.tally.held_ok += 1,
                        }
                    }
                    if let Some((command, result)) = sent.ack
                        && reply.status != 400
                    {
                        ctx.lock().flow.acked.insert(command, result);
                    }
                }
            }
            _ => return,
        }
    }
}

struct Plan<'a> {
    options: &'a RunOptions,
    start: Instant,
    end: Instant,
}

#[allow(clippy::too_many_lines)]
fn stick(ctx: &Ctx, plan: &Plan, index: usize, id: &str, token: &str, preloaded: Option<Sim>) {
    let options = plan.options;
    let stick_id = StickId::parse(id).expect("id");
    let secret = Token::new(token);
    // Spread the start over one heartbeat period.
    let offset = Duration::from_millis(index as u64 * 7919 % (options.heartbeat_s * 1000));
    thread::sleep(offset.min(plan.end.saturating_duration_since(Instant::now())));

    let mut sim = preloaded.unwrap_or_else(|| Sim::new(index, stick_id, None));
    let heartbeat_every = Duration::from_secs(options.heartbeat_s);
    let event_every = Duration::from_secs(options.event_s);
    let recording_every = Duration::from_secs(options.recording_s);
    let size = usize::try_from(options.recording_kb * 1024).unwrap_or(1024);
    let mut offline_until: Option<Instant> = None;
    let (mut next_heartbeat, mut next_event, mut next_recording) = (
        Instant::now(),
        Instant::now(),
        Instant::now() + recording_every,
    );
    // The segment that was not uploaded, to try again under the same name.
    let mut retry: Option<u64> = None;
    // Asked again before each kind of request: a long call can cross the start of an outage.
    let live = || {
        !net_down(
            plan.start.elapsed(),
            index,
            options.offline_every,
            options.offline_s,
        )
    };
    let mut was_down = false;
    // With an offline schedule the queue goes out as the agent sends it: once per heartbeat period,
    // at that period's share of 100 events a minute (the Hub refuses a stick above 120 messages a
    // minute, heartbeats included).
    let paced = options.offline_every > 0;
    let flush_limit = if paced {
        usize::try_from(options.heartbeat_s * 100 / 60).map_or(100, |n| n.clamp(1, 100))
    } else {
        20
    };
    let mut next_flush = Instant::now();
    while Instant::now() < plan.end {
        let now = Instant::now();
        let down = net_down(
            now.saturating_duration_since(plan.start),
            index,
            options.offline_every,
            options.offline_s,
        );
        if was_down && !down {
            // Back: one heartbeat now, not the ones missed.
            next_heartbeat = now;
        }
        was_down = down;
        if let Some(until) = offline_until {
            if now < until {
                thread::sleep(
                    until
                        .min(plan.end)
                        .saturating_duration_since(now)
                        .min(Duration::from_secs(1)),
                );
                continue;
            }
            offline_until = None;
            (next_heartbeat, next_event) = (now, now);
            next_recording = now + recording_every;
        }
        if live() && now >= next_heartbeat {
            let body = sim.heartbeat(now);
            let reply = stick_call(
                ctx,
                "POST",
                "/api/v1/heartbeat",
                id,
                &secret,
                &body,
                &[],
                &body,
                "heartbeat",
            );
            if (200..300).contains(&reply.status) {
                ctx.lock().flow.ready.insert(id.to_owned());
                sim.handle_reply(&secret, &reply.body, OffsetDateTime::now_utc());
                let seen = std::mem::take(&mut sim.just_seen);
                ctx.lock().flow.seen.extend(seen);
            }
            next_heartbeat += heartbeat_every;
        }
        if now >= next_event {
            let seq = sim.event_seq + 1;
            if sim.queue.len() >= NETWORK_ROOM {
                // The agent refuses a network event when the queue is full.
                sim.tally.held_full += 1;
            } else {
                sim.push(
                    EventKind::Network,
                    network_payload(options.entries, index, seq),
                    None,
                );
            }
            next_event += event_every;
        }
        sim.tick(now);
        if down {
            for queued in &mut sim.queue {
                queued.held = true;
            }
        }
        // The pictures asked for, then their acks (with the network, not before).
        for command in if live() {
            std::mem::take(&mut sim.shots)
        } else {
            Vec::new()
        } {
            let file = screenshot_file(&command);
            let picture = synthetic_picture(&file);
            match upload(
                ctx,
                id,
                &secret,
                &file,
                "snapshot",
                &picture,
                None,
                Duration::ZERO,
            ) {
                Ok(()) => {
                    ctx.lock().flow.screenshots += 1;
                    sim.ack(&command, AckResult::Ok, None);
                }
                Err(_) => {
                    ctx.lock().flow.upload_failures += 1;
                    sim.ack(&command, AckResult::Failed, None);
                }
            }
        }
        if live() && now >= next_flush {
            flush(&mut sim, ctx, id, &secret, flush_limit);
            if paced {
                next_flush = now + heartbeat_every;
            }
        }
        for body in if live() {
            std::mem::take(&mut sim.resend_out)
        } else {
            Vec::new()
        } {
            let reply = stick_call(
                ctx,
                "POST",
                "/api/v1/events",
                id,
                &secret,
                &body,
                &[],
                &body,
                "event",
            );
            let _ = reply;
        }
        if live() && options.recording_s > 0 && sim.recording && now >= next_recording {
            let number = retry.unwrap_or_else(|| {
                sim.segment += 1;
                sim.segment
            });
            let file = format!("rec-{}-{number:04}.mkv", sim.boot);
            let bytes = filler(&file, size);
            match upload(
                ctx,
                id,
                &secret,
                &file,
                "video",
                &bytes,
                Some(options.recording_s),
                Duration::ZERO,
            ) {
                Ok(()) => {
                    ctx.lock().flow.recordings += 1;
                    retry = None;
                }
                Err(_) => {
                    ctx.lock().flow.upload_failures += 1;
                    retry = Some(number);
                }
            }
            next_recording = Instant::now() + recording_every;
        }
        if sim.shutdown {
            // The ack of the shutdown goes out first, then the stick is off and boots again.
            for _ in 0..3 {
                flush(&mut sim, ctx, id, &secret, 50);
                if sim.queue.is_empty() {
                    break;
                }
                thread::sleep(Duration::from_millis(500));
            }
            sim.reboot();
            retry = None;
            offline_until = Some(Instant::now() + Duration::from_secs(options.off_s));
            continue;
        }
        let mut wake = if down {
            next_event
        } else {
            next_heartbeat.min(next_event)
        }
        .min(plan.end);
        if !down && options.recording_s > 0 && sim.recording {
            wake = wake.min(next_recording);
        }
        let cap = Instant::now() + Duration::from_secs(1);
        thread::sleep(wake.min(cap).saturating_duration_since(Instant::now()));
    }
    // Only with the network: an event held by an outage that is still on is counted as never sent.
    for _ in 0..3 {
        if !live() {
            break;
        }
        flush(&mut sim, ctx, id, &secret, 500);
        if sim.queue.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(500));
    }
    sim.tally.held_unsent += sim.queue.iter().filter(|q| q.held).count() as u64;
    let mut results = ctx.lock();
    results.flow.tally.add(sim.tally);
    results.flow.unreadable_replies += sim.unreadable;
}

// ---------------------------------------------------------------------------------------------
// The organiser.

/// The command number `round` of a drive: sticks in turn, and each stick goes through every action.
fn action_for(round: u64, sticks: u64, shutdown_every: u64) -> Action {
    if shutdown_every > 0 && round % shutdown_every == shutdown_every - 1 {
        return Action::Shutdown;
    }
    let step = (round / sticks.max(1) + round % sticks.max(1)) % 8;
    match step {
        0 => Action::Message {
            text: format!("Load test message {round}"),
        },
        1 => Action::Screenshot,
        2 => Action::SelfTest,
        3 => Action::StopRecording,
        4 => Action::StartRecording,
        5 => Action::Note {
            text: format!("Load test note {round}"),
        },
        6 => Action::Pause {
            minutes: 5,
            reason: Some("Load test pause".to_owned()),
        },
        _ => Action::Resume,
    }
}

fn action_name(action: &Action) -> String {
    serde_json::to_value(action)
        .ok()
        .and_then(|v| v["type"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "other".to_owned())
}

/// What the dashboard fetches: the stick list and one stick's page, timed under `kinds`.
fn read_dashboard(
    ctx: &Ctx,
    org: &str,
    bearer: &[(&str, String)],
    stick: &str,
    list_kind: &'static str,
) {
    request(
        ctx,
        "GET",
        &format!("/api/v1/orgs/{org}/sticks"),
        bearer,
        b"",
        list_kind,
    );
    for (what, kind) in [
        ("commands", "page_commands"),
        ("notes", "page_notes"),
        ("messages", "page_messages"),
        ("network", "page_network"),
        ("recordings", "page_recordings"),
        ("submissions", "page_submissions"),
    ] {
        request(
            ctx,
            "GET",
            &format!("/api/v1/orgs/{org}/sticks/{stick}/{what}"),
            bearer,
            b"",
            kind,
        );
    }
}

/// One simulated dashboard reader, on the organiser's session.
fn reader(ctx: &Ctx, options: &DriveOptions, session: &str, end: Instant, number: usize) {
    let bearer = vec![("Authorization", format!("Bearer {session}"))];
    let every = Duration::from_secs(options.reader_s);
    // Spread the readers over one period.
    let first = every.mul_f64(number as f64 / options.readers.max(1) as f64);
    thread::sleep(first.min(end.saturating_duration_since(Instant::now())));
    let mut next = Instant::now();
    while Instant::now() < end {
        // What the dashboard asks every tick: the account, the activity log, the list, the sites.
        // A tab on a stick page only adds reads of that stick that the dashboard caches by age.
        let org = &options.org;
        for (path, kind) in [
            ("/api/v1/me".to_owned(), "reader_me"),
            (format!("/api/v1/orgs/{org}/activity"), "reader_activity"),
            (format!("/api/v1/orgs/{org}/sticks"), "reader_list"),
            (format!("/api/v1/orgs/{org}/allowed-sites"), "reader_sites"),
        ] {
            request(ctx, "GET", &path, &bearer, b"", kind);
        }
        next += every;
        thread::sleep(next.min(end).saturating_duration_since(Instant::now()));
    }
}

fn drive(ctx: &Ctx, options: &DriveOptions, session: &str, ids: &[String], end: Instant) {
    let org = &options.org;
    let bearer = vec![("Authorization", format!("Bearer {session}"))];
    let json_bearer = vec![
        ("Authorization", format!("Bearer {session}")),
        ("Content-Type", "application/json".to_owned()),
    ];
    let stop_sending = end
        .checked_sub(Duration::from_secs(options.drain_s))
        .unwrap_or(end);
    let read_every = Duration::from_secs(options.read_s);
    let (mut next_send, mut next_read) = (Instant::now(), Instant::now());
    let (mut round, mut page, mut shutdowns) = (0_u64, 0_usize, 0_u64);
    while Instant::now() < end {
        let now = Instant::now();
        if now >= next_send && now < stop_sending {
            next_send += options.interval;
            // Only a stick the Hub has heard from: the Hub knows its capabilities from its heartbeat.
            let ready: Vec<&String> = {
                let results = ctx.lock();
                ids.iter()
                    .filter(|id| results.flow.ready.contains(*id))
                    .collect()
            };
            if !ready.is_empty() {
                let action = action_for(round, ids.len() as u64, options.shutdown_every);
                // Shutdowns go round the sticks on a counter of their own, or some sticks never get one.
                let turn = if matches!(action, Action::Shutdown) {
                    shutdowns += 1;
                    shutdowns - 1
                } else {
                    round
                };
                let stick = ready[usize::try_from(turn).unwrap_or(0) % ready.len()];
                round += 1;
                let name = action_name(&action);
                // The Hub takes a pause or a resume only through the pause routes, which answer with the command.
                let (method, path, body) = match &action {
                    Action::Pause { minutes, reason } => (
                        "POST",
                        "pause",
                        serde_json::to_vec(&json!({ "minutes": minutes, "reason": reason }))
                            .expect("json"),
                    ),
                    Action::Resume => ("DELETE", "pause", Vec::new()),
                    _ => (
                        "POST",
                        "commands",
                        serde_json::to_vec(&json!({ "action": action })).expect("json"),
                    ),
                };
                let reply = request(
                    ctx,
                    method,
                    &format!("/api/v1/orgs/{org}/sticks/{stick}/{path}"),
                    &json_bearer,
                    &body,
                    "command",
                );
                let reply_json: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
                let sent = if path == "pause" {
                    &reply_json["command"]
                } else {
                    &reply_json
                };
                if matches!(reply.status, 200 | 201)
                    && let Some(id) = sent["id"].as_str().filter(|id| is_valid_command_id(id))
                {
                    ctx.lock()
                        .flow
                        .sent
                        .insert(id.to_owned(), (stick.clone(), name));
                }
            }
        }
        if now >= next_read {
            next_read += read_every;
            read_dashboard(ctx, org, &bearer, &ids[page % ids.len()], "list");
            page += 1;
        }
        // Past the last send the timer for it is not waited for, or the loop would spin.
        let wake = if now >= stop_sending {
            next_read
        } else {
            next_send.min(next_read)
        }
        .min(end);
        thread::sleep(
            wake.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250)),
        );
    }
}

/// After the run: the Hub's own state of every command sent, and the picture of every screenshot
/// that is done.
fn verify(ctx: &Ctx, options: &DriveOptions, session: &str) {
    let org = &options.org;
    let bearer = vec![("Authorization", format!("Bearer {session}"))];
    let sent: Vec<(String, String)> = ctx
        .lock()
        .flow
        .sent
        .iter()
        .map(|(id, (_, name))| (id.clone(), name.clone()))
        .collect();
    for (id, name) in sent {
        let reply = request(
            ctx,
            "GET",
            &format!("/api/v1/orgs/{org}/commands/{id}"),
            &bearer,
            b"",
            "check",
        );
        let view: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        let state = view["state"].as_str().unwrap_or("unknown").to_owned();
        if name == "screenshot" && state == "done" {
            let picture = request(
                ctx,
                "GET",
                &format!("/api/v1/orgs/{org}/commands/{id}/screenshot"),
                &bearer,
                b"",
                "picture",
            );
            let good = picture.status == 200 && picture.body.starts_with(&[0xFF, 0xD8, 0xFF]);
            let mut results = ctx.lock();
            if good {
                results.flow.pictures_ok += 1;
            } else {
                results.flow.pictures_bad += 1;
            }
        }
        ctx.lock().flow.finals.insert(id, state);
    }
}

// ---------------------------------------------------------------------------------------------
// The run.

/// A paired session is valid for 12 hours; one hour less, so it is never used at its edge.
const SESSION_LIFE: Duration = Duration::from_secs(11 * 3600);

fn run(args: &[String]) {
    let options = RunOptions::parse(args).unwrap_or_else(|why| {
        eprintln!("{why}");
        usage()
    });
    let sticks = read_sticks(&options.registry).unwrap_or_else(|why| die(&why));
    // The pairing comes first: the run clock starts after the person approved.
    let pair_organiser = |drive: &DriveOptions| {
        pair(
            &new_agent(),
            &options.hub,
            Duration::from_secs(3),
            |code, seconds| {
                announce_code(&options.hub, &drive.org, code, seconds);
            },
        )
        .unwrap_or_else(|why| die(&why))
    };
    let session = options.drive.as_ref().map(pair_organiser);
    let paired_at = Instant::now();
    let results = run_with(&options, &sticks, session.as_deref()).unwrap_or_else(|why| die(&why));
    let (text, unanswered) = report(&results, options.duration.as_secs_f64());
    println!("{text}");
    if let (true, Some(drive), Some(session)) = (options.cleanup, &options.drive, &session) {
        let ids: Vec<&str> = sticks.iter().map(|(id, _)| id.as_str()).collect();
        // A paired session lasts 12 hours and a long run can outlive it: every archive would be refused.
        let fresh;
        let session = if paired_at.elapsed() > SESSION_LIFE {
            fresh = pair_organiser(drive);
            &fresh
        } else {
            session
        };
        println!("{}", cleanup(&options.hub, &drive.org, session, &ids));
    }
    if !unanswered.is_empty() {
        eprintln!("FAIL: {} commands were never answered", unanswered.len());
        std::process::exit(1);
    }
}

/// Archives, then deletes, every stick of the run, the way the Hub page does. The Hub takes an
/// online stick too, and neither route counts against the command rate. Returns the summary line
/// and one line per failure.
fn cleanup(hub: &str, org: &str, session: &str, ids: &[&str]) -> String {
    let ctx = Ctx::new(hub);
    let headers = vec![
        ("Authorization", format!("Bearer {session}")),
        ("Content-Type", "application/json".to_owned()),
    ];
    let (mut archived, mut deleted, mut failures) = (0, 0, Vec::new());
    for id in ids {
        let path = format!("/api/v1/orgs/{org}/sticks/{id}");
        let step = |method, path: &str, body: &[u8]| {
            let reply = request(&ctx, method, path, &headers, body, "cleanup");
            (reply.status == 204)
                .then_some(())
                .ok_or(format!("{method} {path}: HTTP {}", reply.status))
        };
        match step("POST", &format!("{path}/archive"), br#"{"days":7}"#).and_then(|()| {
            archived += 1;
            step("DELETE", &path, b"")
        }) {
            Ok(()) => deleted += 1,
            Err(why) => failures.push(why),
        }
    }
    let mut lines = vec![format!(
        "cleanup: archived {archived}, deleted {deleted}, failed {}",
        failures.len()
    )];
    lines.extend(failures.iter().map(|why| format!("  failed: {why}")));
    lines.join("\n")
}

/// At most this many calls at once while preloading.
const PRELOAD_CALLS: usize = 16;
/// The gap between two messages of one stick while preloading: about 109 a minute, under the
/// Hub's 120.
const PRELOAD_PACE: Duration = Duration::from_millis(550);

/// A counting semaphore: `run` waits for a free place.
struct Gate {
    free: Mutex<usize>,
    freed: std::sync::Condvar,
}

impl Gate {
    fn run<T>(&self, call: impl FnOnce() -> T) -> T {
        let mut free = self.free.lock().expect("gate");
        while *free == 0 {
            free = self.freed.wait(free).expect("gate");
        }
        *free -= 1;
        drop(free);
        let answer = call();
        *self.free.lock().expect("gate") += 1;
        self.freed.notify_one();
        answer
    }
}

/// Waits so that `last` is at least `PRELOAD_PACE` ago, then sets it to now.
fn pace(last: &mut Instant) {
    thread::sleep(PRELOAD_PACE.saturating_sub(last.elapsed()));
    *last = Instant::now();
}

/// One stick sends `options.preload` of its normal traffic (boot, heartbeats, network events,
/// recordings), dated across that span, one simulated second per step, and is handed on to the
/// timed run with its chains and counters where the preload left them.
fn preload(
    ctx: &Ctx,
    gate: &Gate,
    options: &RunOptions,
    index: usize,
    id: &str,
    token: &str,
) -> Sim {
    let secret = Token::new(token);
    let span = options.preload.as_secs();
    let mut sim = Sim::new_back(
        index,
        StickId::parse(id).expect("id"),
        None,
        options.preload,
    );
    let size = usize::try_from(options.recording_kb * 1024).unwrap_or(1024);
    let mut last = Instant::now();
    let send_queue = |sim: &mut Sim, last: &mut Instant| {
        // A refusal (429) keeps the event queued: wait and send it again.
        for _ in 0..30 {
            if sim.queue.is_empty() {
                return;
            }
            pace(last);
            gate.run(|| flush(sim, ctx, id, &secret, 1));
            if !sim.queue.is_empty() {
                thread::sleep(Duration::from_secs(2));
            }
        }
    };
    send_queue(&mut sim, &mut last);
    for t in 1..=span {
        sim.back = Duration::from_secs(span - t);
        if t % options.event_s == 0 {
            let seq = sim.event_seq + 1;
            sim.push(
                EventKind::Network,
                network_payload(options.entries, index, seq),
                None,
            );
            send_queue(&mut sim, &mut last);
        }
        if t % options.heartbeat_s == 0 {
            let body = sim.heartbeat(Instant::now());
            pace(&mut last);
            let reply = gate.run(|| {
                stick_call(
                    ctx,
                    "POST",
                    "/api/v1/heartbeat",
                    id,
                    &secret,
                    &body,
                    &[],
                    &body,
                    "heartbeat",
                )
            });
            if (200..300).contains(&reply.status) {
                ctx.lock().flow.ready.insert(id.to_owned());
            }
        }
        if options.recording_s > 0 && t % options.recording_s == 0 {
            sim.segment += 1;
            let file = format!("rec-{}-{:04}.mkv", sim.boot, sim.segment);
            let bytes = filler(&file, size);
            pace(&mut last);
            let done = gate.run(|| {
                upload(
                    ctx,
                    id,
                    &secret,
                    &file,
                    "video",
                    &bytes,
                    Some(options.recording_s),
                    sim.back,
                )
            });
            if done.is_ok() {
                ctx.lock().flow.recordings += 1;
            } else {
                // The same segment is sent again at the next step, as the agent does: new names
                // would leave open uploads behind, and the Hub keeps only 3 per stick.
                sim.segment -= 1;
                ctx.lock().flow.upload_failures += 1;
            }
        }
    }
    sim.back = Duration::ZERO;
    sim
}

/// Every stick preloads at once, then the numbers of the preload are printed and cleared so the
/// timed run reports only itself (the sticks that are ready stay ready).
fn preload_all(
    ctx: &Ctx,
    options: &RunOptions,
    sticks: &[(String, String)],
) -> Result<Vec<Option<Sim>>, String> {
    println!(
        "preloading {} h of history per stick",
        options.preload.as_secs() / 3600
    );
    let gate = Gate {
        free: Mutex::new(PRELOAD_CALLS),
        freed: std::sync::Condvar::new(),
    };
    let began = Instant::now();
    let mut sims = thread::scope(|scope| -> Result<Vec<Option<Sim>>, String> {
        let mut handles = Vec::new();
        for (index, (id, token)) in sticks.iter().enumerate() {
            let gate = &gate;
            handles.push(
                thread::Builder::new()
                    .stack_size(512 * 1024)
                    .spawn_scoped(scope, move || preload(ctx, gate, options, index, id, token))
                    .map_err(|error| format!("a thread: {error}"))?,
            );
        }
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .map(Some)
                    .map_err(|_| "a preload thread failed".to_owned())
            })
            .collect()
    })?;
    let seconds = began.elapsed().as_secs_f64();
    let mut done = std::mem::take(&mut *ctx.lock());
    // What the sticks did in the preload is the preload's, not the timed run's.
    for sim in sims.iter_mut().flatten() {
        done.flow.tally.add(std::mem::take(&mut sim.tally));
    }
    println!("preload took {seconds:.0} s");
    println!("{}", report(&done, seconds).0);
    let mut now = ctx.lock();
    now.flow.ready = done.flow.ready;
    now.flow.preload_ok = done.ok.values().map(|v| v.len() as u64).sum();
    now.flow.preload_errors = done.errors.values().flat_map(BTreeMap::values).sum();
    Ok(sims)
}

/// Runs the sticks (and the organiser, when `session` is given and the options ask for it) and
/// returns what was measured.
fn run_with(
    options: &RunOptions,
    sticks: &[(String, String)],
    session: Option<&str>,
) -> Result<Results, String> {
    println!(
        "{} sticks, heartbeat every {} s, an event of {} requests every {} s, recordings of {} KiB every {} s, {} s{}",
        sticks.len(),
        options.heartbeat_s,
        options.entries,
        options.event_s,
        options.recording_kb,
        options.recording_s,
        options.duration.as_secs(),
        options.drive.as_ref().map_or(String::new(), |d| format!(
            ", organiser of {} sending a command every {:.1} s",
            d.org,
            d.interval.as_secs_f64()
        )),
    );
    let ctx = Ctx::new(&options.hub);
    let mut preloaded: Vec<Option<Sim>> = sticks.iter().map(|_| None).collect();
    if !options.preload.is_zero() {
        preloaded = preload_all(&ctx, options, sticks)?;
    }
    let end = Instant::now() + options.duration;
    let plan = Plan {
        options,
        start: Instant::now(),
        end,
    };
    let ids: Vec<String> = sticks.iter().map(|(id, _)| id.clone()).collect();
    thread::scope(|scope| -> Result<(), String> {
        let mut handles = Vec::new();
        for ((index, (id, token)), sim) in sticks.iter().enumerate().zip(preloaded) {
            let (ctx, plan) = (&ctx, &plan);
            handles.push(
                thread::Builder::new()
                    .stack_size(512 * 1024)
                    .spawn_scoped(scope, move || stick(ctx, plan, index, id, token, sim))
                    .map_err(|error| format!("a thread: {error}"))?,
            );
        }
        if let (Some(drive_options), Some(session)) = (&options.drive, session) {
            for number in 0..usize::try_from(drive_options.readers).unwrap_or(0) {
                let ctx = &ctx;
                handles.push(
                    thread::Builder::new()
                        .stack_size(512 * 1024)
                        .spawn_scoped(scope, move || {
                            reader(ctx, drive_options, session, end, number);
                        })
                        .map_err(|error| format!("a thread: {error}"))?,
                );
            }
            drive(&ctx, drive_options, session, &ids, end);
        }
        for handle in handles {
            let _ = handle.join();
        }
        Ok(())
    })?;
    if let (Some(drive_options), Some(session)) = (&options.drive, session) {
        verify(&ctx, drive_options, session);
    }
    Ok(ctx.results.into_inner().expect("results"))
}

// ---------------------------------------------------------------------------------------------
// The report.

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[at]
}

const KINDS: [&str; 20] = [
    "heartbeat",
    "event",
    "event_dup",
    "upload_start",
    "upload_chunk",
    "upload_done",
    "command",
    "list",
    "page_commands",
    "page_notes",
    "page_messages",
    "page_network",
    "page_recordings",
    "page_submissions",
    "check",
    "picture",
    "reader_me",
    "reader_activity",
    "reader_list",
    "reader_sites",
];

/// The report, and the ids of the commands the Hub never saw answered.
fn report(results: &Results, seconds: f64) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    line(
        "\nkind          ok     errors   p50 ms   p95 ms   p99 ms   max ms   per second".to_owned(),
    );
    for kind in KINDS {
        let mut times = results.ok.get(kind).cloned().unwrap_or_default();
        let errors: u64 = results.errors.get(kind).map_or(0, |m| m.values().sum());
        if times.is_empty() && errors == 0 {
            continue;
        }
        times.sort_by(f64::total_cmp);
        line(format!(
            "{kind:<12} {:>6} {errors:>8} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>11.2}",
            times.len(),
            percentile(&times, 0.50),
            percentile(&times, 0.95),
            percentile(&times, 0.99),
            times.last().copied().unwrap_or(0.0),
            times.len() as f64 / seconds.max(1.0),
        ));
        if let Some(kinds) = results.errors.get(kind) {
            for (what, n) in kinds {
                line(format!("  error: {what} x{n}"));
            }
        }
    }
    let flow = &results.flow;
    line(String::new());
    line(format!(
        "boots {} (one per stick at the start, one more per shutdown), self-tests {}, events sent again on request {}, queue gaps {}",
        flow.tally.boots, flow.tally.self_tests, flow.tally.resent, flow.tally.gaps
    ));
    line(format!(
        "uploaded: screenshots {}, recordings {}, failed uploads (tried again or acked failed) {}",
        flow.screenshots, flow.recordings, flow.upload_failures
    ));
    let t = &flow.tally;
    if t.held_ok + t.held_dup + t.held_rejected + t.held_full + t.held_unsent > 0 {
        line(format!(
            "offline queue: replayed and accepted {}, duplicate (409, counted as sent) {}, lost {} (refused by the Hub {}, refused by the full queue {}, never sent {})",
            t.held_ok,
            t.held_dup,
            t.held_rejected + t.held_full + t.held_unsent,
            t.held_rejected,
            t.held_full,
            t.held_unsent,
        ));
    }
    if flow.unreadable_replies > 0 {
        line(format!(
            "heartbeat replies this tool could not read: {}",
            flow.unreadable_replies
        ));
    }
    let mut unanswered = Vec::new();
    if !flow.sent.is_empty() {
        let mut by_action: BTreeMap<&str, u64> = BTreeMap::new();
        for (_, name) in flow.sent.values() {
            *by_action.entry(name).or_default() += 1;
        }
        let hub_own = flow
            .seen
            .iter()
            .filter(|id| !flow.sent.contains_key(*id))
            .count();
        let seen_sent = flow
            .sent
            .keys()
            .filter(|id| flow.seen.contains(*id))
            .count();
        let mut by_result: BTreeMap<&str, u64> = BTreeMap::new();
        for id in flow.sent.keys() {
            if let Some(result) = flow.acked.get(id) {
                *by_result.entry(result).or_default() += 1;
            }
        }
        let mut by_state: BTreeMap<&str, u64> = BTreeMap::new();
        for id in flow.sent.keys() {
            *by_state
                .entry(flow.finals.get(id).map_or("unread", String::as_str))
                .or_default() += 1;
        }
        let show = |map: &BTreeMap<&str, u64>| {
            map.iter()
                .map(|(k, n)| format!("{k} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        line(format!(
            "commands sent by the organiser: {} ({}); received by a stick: {seen_sent}; acks the Hub took in: {} ({}); the Hub's own state: {}",
            flow.sent.len(),
            show(&by_action),
            by_result.values().sum::<u64>(),
            show(&by_result),
            show(&by_state),
        ));
        line(format!(
            "commands the Hub sent by itself (for example resend), received by a stick: {hub_own}"
        ));
        line(format!(
            "screenshot pictures fetched back: {} good, {} bad",
            flow.pictures_ok, flow.pictures_bad
        ));
        for (id, (stick, name)) in &flow.sent {
            let state = flow.finals.get(id).map_or("unread", String::as_str);
            if !matches!(state, "done" | "refused" | "failed") {
                unanswered.push(id.clone());
                line(format!(
                    "never answered: {name} {id} to {stick}: the Hub says {state}; stick received it: {}; ack taken in: {}",
                    if flow.seen.contains(id) { "yes" } else { "no" },
                    if flow.acked.contains_key(id) {
                        "yes"
                    } else {
                        "no"
                    },
                ));
            }
        }
        if unanswered.is_empty() {
            line("every command sent was answered".to_owned());
        }
    }
    (out, unanswered)
}

/// The Cosmos test store of the Hub's own tests, for the end-to-end test below.
#[cfg(test)]
#[allow(dead_code, unused_imports)]
#[path = "../tests/it/cosmos_fixture.rs"]
mod cosmos_fixture;

#[cfg(test)]
mod tests {
    use ck_protocol::Command;

    use super::*;

    #[test]
    fn registry_has_unique_valid_ids_and_the_given_secrets() {
        let registry = registry_json(10, "sim-abc123", |n| format!("secret-{n}"));
        let sticks = registry["sticks"].as_array().expect("sticks");
        assert_eq!(sticks.len(), 10);
        let ids: BTreeSet<_> = sticks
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

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn run_options_are_checked() {
        let base = "--hub http://127.0.0.1:1 --registry r.json";
        let ok = RunOptions::parse(&words(base)).expect("defaults");
        assert_eq!(ok.duration, Duration::from_secs(1800));
        assert!(ok.drive.is_none());
        for bad in [
            "--hub https://h.example --registry r.json --heartbeat-s 0",
            "--hub https://h.example --registry r.json --heartbeat-s 99999999",
            "--hub https://h.example --registry r.json --event-s 0",
            "--hub https://h.example --registry r.json --event-s -1",
            "--hub https://h.example --registry r.json --entries x",
            "--hub https://h.example --registry r.json --minutes 0",
            "--hub https://h.example --registry r.json --seconds 100000",
            "--hub https://h.example --registry r.json --recording-kb 0",
            "--hub https://h.example --registry r.json --recording-kb 99999999",
            "--hub https://h.example --registry r.json --off-s 0",
            "--hub http://hub.example.org --registry r.json",
            "--hub http://localhost@evil.example --registry r.json",
            "--registry r.json",
            "--hub https://h.example",
            "--hub https://h.example --registry r.json --drive-per-mnt 3",
            "--hub https://h.example --registry r.json --drive --seconds 60",
            "--hub https://h.example --registry r.json --minutes 2 --seconds 60",
            "--hub https://h.example --registry r.json --seconds 30 --drive org",
            "--hub https://h.example --registry r.json --seconds 100 --drive org --drain-s 100",
            "--hub https://h.example --registry r.json --bogus",
            "--hub https://h.example --registry r.json --drive ../x",
            "--hub https://h.example --registry r.json --drive A",
            "--hub https://h.example --registry r.json --drive a/b",
            "--hub https://h.example --registry r.json --drive",
            "--hub https://h.example --registry r.json --drive org --drive-per-minute 0",
            "--hub https://h.example --registry r.json --drive org --drive-per-minute 16",
            "--hub https://h.example --registry r.json --drive org --read-s 0",
            "--hub https://h.example --registry r.json --drive org --shutdown-every 1001",
            "--hub https://h.example --registry r.json --offline-s 10",
            "--hub https://h.example --registry r.json --offline-every 60 --offline-s 60",
            "--hub https://h.example --registry r.json --offline-every 60 --offline-s 0",
            "--hub https://h.example --registry r.json --readers 5",
            "--hub https://h.example --registry r.json --preload-hours 25",
            "--hub https://h.example --registry r.json --preload-hours 24 --event-s 1",
            "--hub https://h.example --registry r.json --preload-hours",
            "--hub https://h.example --registry r.json --offline-every",
            "--hub https://h.example --registry r.json --offline-every 60 --offline-s",
            "--hub https://h.example --registry r.json --cleanup",
            "--hub https://h.example --registry r.json --drive org --readers",
            "--hub https://h.example --registry r.json --drive org --readers 2 --reader-s",
            "--hub https://h.example --registry r.json --reader-s 5",
            "--hub https://h.example --registry r.json --drive org --readers 101",
            "--hub https://h.example --registry r.json --drive org --readers 2 --reader-s 0",
        ] {
            assert!(RunOptions::parse(&words(bad)).is_err(), "{bad}");
        }
        let driven = RunOptions::parse(&words(&format!(
            "{base} --drive loadtest --drive-per-minute 15 --seconds 90"
        )))
        .expect("drive");
        let drive = driven.drive.expect("drive options");
        assert_eq!(drive.interval, Duration::from_secs(4));
        assert_eq!(driven.duration, Duration::from_secs(90));
        assert_eq!(drive.drain_s, 60);
        assert_eq!((drive.readers, drive.reader_s), (0, 5));
        assert_eq!((driven.offline_every, driven.offline_s), (0, 30));
        let both = RunOptions::parse(&words(&format!(
            "{base} --offline-every 120 --offline-s 20 --drive o --readers 5 --reader-s 3"
        )))
        .expect("offline and readers");
        assert_eq!((both.offline_every, both.offline_s), (120, 20));
        let drive = both.drive.expect("drive options");
        assert_eq!((drive.readers, drive.reader_s), (5, 3));
        let cleaning =
            RunOptions::parse(&words(&format!("{base} --drive o --cleanup"))).expect("cleanup");
        assert!(cleaning.cleanup);
        assert!(ok.preload.is_zero());
        let zero = RunOptions::parse(&words(&format!("{base} --readers 0 --preload-hours 5")))
            .expect("no readers and a preload need no drive");
        assert_eq!(zero.preload, Duration::from_secs(5 * 3600));
    }

    #[test]
    fn a_preloaded_stick_dates_its_events_in_the_past_and_ends_in_the_present() {
        let (url, seen) = fake_hub();
        let ctx = Ctx::new(&url);
        let mut options = RunOptions::parse(&words(
            "--hub http://127.0.0.1:1 --registry r.json --heartbeat-s 4 --event-s 2 --recording-s 4 --recording-kb 1",
        ))
        .expect("options");
        options.preload = Duration::from_secs(4);
        let gate = Gate {
            free: Mutex::new(2),
            freed: std::sync::Condvar::new(),
        };
        let sim = preload(&ctx, &gate, &options, 0, "sim-aaaaaa-0001", "secret");
        assert_eq!(sim.back, Duration::ZERO);
        // The boot event, its self-test and the network events at 2 s and 4 s, in order.
        let seqs = seen.lock().expect("seen").clone();
        assert_eq!(seqs.first(), Some(&1));
        assert!(
            seqs.windows(2).all(|w| w[0] < w[1] || w[1] == 0),
            "{seqs:?}"
        );
        assert_eq!(sim.event_seq, 4);
        let age = |seq: u64| {
            let event: Event = serde_json::from_slice(&sim.kept[&seq]).expect("event");
            (OffsetDateTime::now_utc() - event.sent_at.as_offset_date_time()).whole_seconds()
        };
        assert!(age(1) - age(4) >= 3, "the span is spread over the events");
        assert!(age(4) <= 6, "the last event is dated about now");
        // The fake Hub refuses every upload: the segment number is not used up.
        assert_eq!(sim.segment, 0);
    }

    /// A Hub that answers every archive with `archive` and every DELETE with `delete`. Returns its
    /// address and the "METHOD path" of each request it saw.
    fn status_hub(archive: u16, delete: u16) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        use std::io::Read;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let mut data = Vec::new();
                let mut buf = [0_u8; 4096];
                // Read the body too: closing with it unread can reset the client's connection.
                loop {
                    let n = conn.read(&mut buf).unwrap_or(0);
                    data.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if let Some(at) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= at + 4 + length {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&data).into_owned();
                let line = text.lines().next().unwrap_or_default();
                let mut words = line.split(' ');
                let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
                log.lock().expect("log").push(format!("{method} {path}"));
                let status = if method == "DELETE" { delete } else { archive };
                let _ = conn.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                );
            }
        });
        (url, seen)
    }

    #[test]
    fn cleanup_deletes_only_what_it_archived_and_reports_what_failed() {
        // Archive refused: no DELETE, one failure.
        let (url, seen) = status_hub(404, 204);
        let text = cleanup(&url, "org", "s", &["stick-1"]);
        assert!(
            text.starts_with("cleanup: archived 0, deleted 0, failed 1"),
            "{text}"
        );
        assert!(text.contains("HTTP 404"), "{text}");
        assert_eq!(
            *seen.lock().expect("log"),
            ["POST /api/v1/orgs/org/sticks/stick-1/archive"]
        );
        // Archived but not deleted.
        let (url, seen) = status_hub(204, 500);
        let text = cleanup(&url, "org", "s", &["stick-1"]);
        assert!(
            text.starts_with("cleanup: archived 1, deleted 0, failed 1"),
            "{text}"
        );
        assert_eq!(seen.lock().expect("log").len(), 2);
        // Both done.
        let (url, _) = status_hub(204, 204);
        let text = cleanup(&url, "org", "s", &["stick-1", "stick-2"]);
        assert_eq!(text, "cleanup: archived 2, deleted 2, failed 0");
    }

    #[test]
    fn the_network_is_down_for_the_end_of_each_cycle_and_sticks_are_staggered() {
        let at = |s: u64, index: usize| net_down(Duration::from_secs(s), index, 100, 30);
        assert!(!at(0, 0) && !at(69, 0) && at(70, 0) && at(99, 0) && !at(100, 0) && at(170, 0));
        assert!((0..1000).all(|s| !net_down(Duration::from_secs(s), 3, 0, 30)));
        // Over a cycle every stick is down for exactly the stated share, and not all at once.
        for index in [0_usize, 1, 7] {
            let down = (0..100).filter(|s| at(*s, index)).count();
            assert_eq!(down, 30, "stick {index}");
        }
        assert!((0..100).any(|s| at(s, 0) != at(s, 1)));
    }

    /// A Hub that takes events in order: 409 for every third, 400 for the second, 200 for the
    /// rest. Returns its address and the sequence numbers it saw, in order.
    fn fake_hub() -> (String, std::sync::Arc<Mutex<Vec<u64>>>) {
        use std::io::Read;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let mut data = Vec::new();
                let mut buf = [0_u8; 4096];
                let body = loop {
                    let n = conn.read(&mut buf).unwrap_or(0);
                    data.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if let Some(at) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= at + 4 + length {
                            break data[at + 4..at + 4 + length].to_vec();
                        }
                    }
                    if n == 0 {
                        break Vec::new();
                    }
                };
                let seq = serde_json::from_slice::<Event>(&body).map_or(0, |e| e.seq);
                log.lock().expect("log").push(seq);
                let status = match seq {
                    2 => "400 Bad Request",
                    n if n % 3 == 0 => "409 Conflict",
                    _ => "200 OK",
                };
                let _ = conn.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                );
            }
        });
        (url, seen)
    }

    #[test]
    fn events_held_by_a_lost_network_are_replayed_in_order_and_counted() {
        let (url, seen) = fake_hub();
        let ctx = Ctx::new(&url);
        let (mut sim, secret) = sim();
        for q in &mut sim.queue {
            q.held = true;
        }
        for i in 0..6 {
            sim.push(EventKind::Network, network_payload(1, 0, i), None);
            sim.queue.back_mut().expect("event").held = true;
        }
        let total = sim.queue.len() as u64;
        flush(&mut sim, &ctx, "sim-aaaaaa-0001", &secret, 100);
        assert!(sim.queue.is_empty());
        let seen = seen.lock().expect("log").clone();
        assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
        let t = sim.tally;
        assert_eq!(t.held_rejected, 1, "seq 2 is refused");
        assert!(t.held_dup >= 2);
        assert_eq!(t.held_ok + t.held_dup + t.held_rejected, total);
    }

    #[test]
    fn slugs_and_upload_ids_are_path_safe() {
        for good in ["loadtest", "a", "org-1", &"a".repeat(64)] {
            assert!(valid_slug(good), "{good}");
        }
        for bad in [
            "",
            "A",
            "a/b",
            "..",
            "a b",
            "a?b",
            "a#b",
            "a%2fb",
            "é",
            &"a".repeat(65),
        ] {
            assert!(!valid_slug(bad), "{bad}");
        }
        assert!(is_upload_id("0123abcdEF"));
        for bad in [
            "",
            "../x",
            "a/b",
            "a b",
            "a?x=1",
            "a#",
            "a\n",
            "é",
            &"a".repeat(65),
        ] {
            assert!(!is_upload_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_registry_must_be_whole() {
        let good = br#"{"sticks":[{"stick_id":"sim-1-0001","token":"t"}]}"#;
        assert_eq!(sticks_of(good).expect("ok").len(), 1);
        for bad in [
            &b""[..],
            b"[]",
            b"{}",
            br#"{"sticks":[]}"#,
            br#"{"sticks":"x"}"#,
            br#"{"sticks":[{}]}"#,
            br#"{"sticks":[{"stick_id":"sim-1-0001"}]}"#,
            br#"{"sticks":[{"stick_id":"sim-1-0001","token":""}]}"#,
            br#"{"sticks":[{"stick_id":"../x","token":"t"}]}"#,
            br#"{"sticks":[{"stick_id":7,"token":"t"}]}"#,
        ] {
            assert!(sticks_of(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn enrol_refuses_a_bad_hub_org_or_count_before_any_request() {
        let agent = new_agent();
        let call = |hub: &str, org: &str, count: u64| {
            enrol_in(
                &agent,
                hub,
                org,
                count,
                "never-written.json",
                Duration::ZERO,
                |_, _| panic!("no pairing may start"),
            )
        };
        assert!(call("http://hub.example.org", "loadtest", 10).is_err());
        assert!(call("https://hub.example.org", "../x", 10).is_err());
        assert!(call("https://hub.example.org", "Load Test", 10).is_err());
        assert!(call("https://hub.example.org", "loadtest", 0).is_err());
        assert!(call("https://hub.example.org", "loadtest", 501).is_err());
        assert!(!std::path::Path::new("never-written.json").exists());
        // An existing file is refused before any pairing starts.
        let existing = std::env::current_exe().expect("a path");
        let existing = existing.to_str().expect("text");
        let why = enrol_in(
            &agent,
            "https://hub.example.org",
            "loadtest",
            1,
            existing,
            Duration::ZERO,
            |_, _| panic!("no pairing may start"),
        )
        .expect_err("refused");
        assert!(why.contains("exists already"), "{why}");
    }

    // ----- the simulated stick

    const SECRET: &str = "a-test-secret-of-the-stick";

    fn sim() -> (Sim, Token) {
        (
            Sim::new(0, StickId::parse("sim-aaaaaa-0001").expect("id"), None),
            Token::new(SECRET),
        )
    }

    fn command(id: &str, action: Action) -> Command {
        let now = OffsetDateTime::now_utc()
            .replace_nanosecond(0)
            .expect("zero");
        Command {
            id: id.to_owned(),
            stick_id: StickId::parse("sim-aaaaaa-0001").expect("id"),
            issued_at: Timestamp::from(now),
            expires_at: Timestamp::from(now + time::Duration::seconds(300)),
            action,
        }
    }

    fn reply_of(commands: Vec<SignedCommand>) -> Vec<u8> {
        serde_json::to_vec(&json!({ "accepted": 1, "commands": commands })).expect("json")
    }

    fn signed(id: &str, action: Action) -> SignedCommand {
        ck_crypto::sign_command(&Token::new(SECRET), command(id, action))
    }

    fn run_commands(sim: &mut Sim, token: &Token, commands: Vec<SignedCommand>) {
        sim.handle_reply(token, &reply_of(commands), OffsetDateTime::now_utc());
    }

    /// `(kind, payload)` of the queued events after the boot ones.
    fn queued(sim: &Sim) -> Vec<(EventKind, Value)> {
        sim.queue
            .iter()
            .map(|q| {
                let event: Event = serde_json::from_slice(&q.body).expect("event");
                (event.kind, event.payload)
            })
            .collect()
    }

    fn acks(sim: &Sim) -> Vec<(String, String)> {
        queued(sim)
            .into_iter()
            .filter(|(kind, _)| *kind == EventKind::CommandAck)
            .map(|(_, p)| {
                (
                    p["command_id"].as_str().expect("id").to_owned(),
                    p["result"].as_str().expect("result").to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn a_new_boot_starts_with_a_boot_event_and_a_self_test_in_an_unbroken_chain() {
        let (mut sim, _) = sim();
        let kinds: Vec<_> = queued(&sim).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, [EventKind::Boot, EventKind::SelfTest]);
        let boot: BootReport =
            serde_json::from_value(queued(&sim)[0].1.clone()).expect("boot report");
        assert!(boot.is_valid());
        assert!(boot.clean_shutdown);
        assert_eq!(boot.previous_boot_id, None);
        sim.push(EventKind::Network, network_payload(3, 0, 3), None);
        let events: Vec<Event> = sim
            .queue
            .iter()
            .map(|q| serde_json::from_slice(&q.body).expect("event"))
            .collect();
        ck_protocol::verify_chain(&events, 1, FIRST_PREV_HASH, ck_crypto::sha256_hex)
            .expect("the chain holds");
        assert_eq!(sim.head.as_ref().map(|h| h.seq), Some(3));
        assert!(ck_protocol::is_valid_boot_id(&sim.boot));
    }

    #[test]
    fn the_heartbeat_says_what_the_stick_can_take_and_does_not_ask_for_site_lists() {
        let (mut sim, _) = sim();
        let body = sim.heartbeat(Instant::now());
        let beat: Heartbeat = serde_json::from_slice(&body).expect("heartbeat");
        assert!(beat.screenshot && beat.recording_control);
        assert!(beat.reports_within_limits());
        assert_eq!(
            beat.capabilities,
            ["resend", "self_test", "pause", "evidence", "countdown"]
        );
        assert!(beat.allowed_sites_sha256.is_none() && beat.firewall.is_none());
        assert_eq!(beat.queue.expect("queue").pending, 2);
        assert_eq!(beat.event_head.expect("head").seq, 2);
        assert_eq!(beat.seq, 1);
        assert!(sim.heartbeat(Instant::now()).len() > 100);
    }

    #[test]
    fn commands_are_checked_run_once_and_acknowledged() {
        let (mut sim, token) = sim();
        let before = sim.queue.len();
        let message = signed(
            "m1",
            Action::Message {
                text: "hello".to_owned(),
            },
        );
        // The same command comes in the next reply too, until its ack lands: nothing runs twice.
        run_commands(&mut sim, &token, vec![message.clone()]);
        run_commands(&mut sim, &token, vec![message]);
        assert_eq!(acks(&sim), [("m1".to_owned(), "ok".to_owned())]);
        assert_eq!(sim.queue.len(), before + 1);
        assert_eq!(sim.just_seen, ["m1"]);

        let other = Token::new("another-secret");
        let forged = ck_crypto::sign_command(&other, command("bad-sig", Action::SelfTest));
        let mut wrong_stick = command("wrong-stick", Action::SelfTest);
        wrong_stick.stick_id = StickId::parse("sim-bbbbbb-0002").expect("id");
        let mut expired = command("expired", Action::SelfTest);
        expired.issued_at =
            Timestamp::from(OffsetDateTime::now_utc() - time::Duration::seconds(600));
        expired.expires_at =
            Timestamp::from(OffsetDateTime::now_utc() - time::Duration::seconds(300));
        let malformed = command(
            "malformed",
            Action::Message {
                text: "a\u{7}b".to_owned(),
            },
        );
        let bad_id = command("has space", Action::SelfTest);
        run_commands(
            &mut sim,
            &token,
            vec![
                forged,
                ck_crypto::sign_command(&token, wrong_stick),
                ck_crypto::sign_command(&token, expired),
                ck_crypto::sign_command(&token, malformed),
                ck_crypto::sign_command(&token, bad_id),
            ],
        );
        let refused: Vec<_> = acks(&sim).into_iter().skip(1).collect();
        assert_eq!(refused.len(), 5);
        assert!(refused.iter().all(|(_, result)| result == "refused"));
        let reasons: Vec<_> = queued(&sim)
            .into_iter()
            .filter(|(k, _)| *k == EventKind::CommandAck)
            .skip(1)
            .map(|(_, p)| p["refusal"].as_str().expect("reason").to_owned())
            .collect();
        assert_eq!(
            reasons,
            [
                "bad_signature",
                "wrong_stick",
                "expired",
                "malformed",
                "malformed"
            ]
        );
        // No self-test ran for any refused command (only the boot one is there).
        assert_eq!(sim.tally.self_tests, 1);
    }

    #[test]
    fn each_action_has_its_effect() {
        let (mut sim, token) = sim();
        run_commands(
            &mut sim,
            &token,
            vec![
                signed("t", Action::SelfTest),
                signed(
                    "n",
                    Action::Note {
                        text: "look at this".to_owned(),
                    },
                ),
                signed(
                    "p",
                    Action::Pause {
                        minutes: 5,
                        reason: None,
                    },
                ),
                signed("stop", Action::StopRecording),
                signed("lock", Action::LockScreen),
            ],
        );
        assert!(!sim.recording && sim.locked && sim.paused_until.is_some());
        let events = queued(&sim);
        let self_test: SelfTestReport = serde_json::from_value(
            events
                .iter()
                .filter(|(k, _)| *k == EventKind::SelfTest)
                .nth(1)
                .expect("the command self-test")
                .1
                .clone(),
        )
        .expect("report");
        assert_eq!(self_test.trigger, SelfTestTrigger::Command);
        assert!(self_test.is_valid());
        let pause: PauseReport = serde_json::from_value(
            events
                .iter()
                .find(|(k, _)| *k == EventKind::Pause)
                .expect("pause")
                .1
                .clone(),
        )
        .expect("pause report");
        assert!(pause.is_valid() && pause.state == PauseState::Started);
        assert_eq!(pause.command_id.as_deref(), Some("p"));
        let evidence: EvidenceRef = serde_json::from_value(
            events
                .iter()
                .find(|(k, _)| *k == EventKind::Evidence)
                .expect("evidence")
                .1
                .clone(),
        )
        .expect("evidence");
        assert!(evidence.is_valid());

        run_commands(
            &mut sim,
            &token,
            vec![
                signed("r", Action::Resume),
                signed("start", Action::StartRecording),
                signed("unlock", Action::UnlockScreen),
            ],
        );
        assert!(sim.recording && !sim.locked && sim.paused_until.is_none());
        let ended = queued(&sim)
            .into_iter()
            .filter(|(k, _)| *k == EventKind::Pause)
            .map(|(_, p)| serde_json::from_value::<PauseReport>(p).expect("report"))
            .next_back()
            .expect("an end");
        assert_eq!(ended.state, PauseState::Ended);
        assert_eq!(ended.command_id.as_deref(), Some("r"));
        // A resume while not paused is answered and changes nothing.
        let pauses = queued(&sim)
            .iter()
            .filter(|(k, _)| *k == EventKind::Pause)
            .count();
        run_commands(&mut sim, &token, vec![signed("r2", Action::Resume)]);
        assert_eq!(
            queued(&sim)
                .iter()
                .filter(|(k, _)| *k == EventKind::Pause)
                .count(),
            pauses
        );
        assert!(acks(&sim).iter().all(|(_, result)| result == "ok"));
        assert_eq!(acks(&sim).len(), 9);
    }

    #[test]
    fn a_pause_that_runs_out_is_ended_without_a_command() {
        let (mut sim, token) = sim();
        run_commands(
            &mut sim,
            &token,
            vec![signed(
                "p",
                Action::Pause {
                    minutes: 1,
                    reason: None,
                },
            )],
        );
        sim.tick(Instant::now());
        assert!(sim.paused_until.is_some());
        sim.tick(Instant::now() + Duration::from_secs(61));
        assert!(sim.paused_until.is_none());
        let last: PauseReport = serde_json::from_value(
            queued(&sim)
                .into_iter()
                .rfind(|(k, _)| *k == EventKind::Pause)
                .expect("end")
                .1,
        )
        .expect("report");
        assert_eq!((last.state, last.command_id), (PauseState::Ended, None));
    }

    #[test]
    fn a_screenshot_waits_for_its_upload_and_the_ack_follows() {
        let (mut sim, token) = sim();
        run_commands(&mut sim, &token, vec![signed("shot-1", Action::Screenshot)]);
        assert_eq!(sim.shots, ["shot-1"]);
        assert_eq!(acks(&sim).len(), 0);
        sim.ack("shot-1", AckResult::Failed, None);
        assert_eq!(acks(&sim), [("shot-1".to_owned(), "failed".to_owned())]);
        let picture = synthetic_picture(&screenshot_file("shot-1"));
        assert_eq!(&picture[..3], [0xFF, 0xD8, 0xFF]);
        assert!(picture.len() <= 8 * 1024 * 1024 && picture.len() > 4096);
        assert_eq!(picture, synthetic_picture(&screenshot_file("shot-1")));
        assert_ne!(picture, synthetic_picture("other"));
    }

    #[test]
    fn a_shutdown_ends_the_boot_and_the_next_one_says_it_was_clean() {
        let (mut sim, token) = sim();
        let first = sim.boot.clone();
        run_commands(&mut sim, &token, vec![signed("off", Action::Shutdown)]);
        assert!(sim.shutdown);
        let waiting = sim.queue.len();
        sim.reboot();
        assert_ne!(sim.boot, first);
        assert_eq!((sim.heartbeat_seq, sim.event_seq), (0, 2));
        assert!(!sim.shutdown && sim.recording);
        // The old boot's events are still queued, ahead of the new ones.
        assert_eq!(sim.queue.len(), waiting + 2);
        let events: Vec<Event> = sim
            .queue
            .iter()
            .map(|q| serde_json::from_slice(&q.body).expect("event"))
            .collect();
        assert_eq!(events[waiting].kind, EventKind::Boot);
        assert_eq!(events[waiting].boot_id, sim.boot);
        assert_eq!(events[waiting].seq, 1);
        let boot: BootReport =
            serde_json::from_value(events[waiting].payload.clone()).expect("boot");
        assert_eq!(boot.previous_boot_id.as_deref(), Some(first.as_str()));
        assert!(boot.clean_shutdown && boot.is_valid());
        assert_eq!(sim.tally.boots, 2);
    }

    #[test]
    fn a_resend_sends_what_is_kept_and_reports_the_rest_as_a_gap() {
        let (mut sim, token) = sim();
        for n in 0..5 {
            sim.push(EventKind::Network, network_payload(1, 0, n), None);
        }
        let boot = sim.boot.clone();
        let wanted = signed(
            "re",
            Action::Resend {
                boot_id: boot.clone(),
                from_seq: 2,
                to_seq: 4,
            },
        );
        run_commands(&mut sim, &token, vec![wanted]);
        assert_eq!(sim.resend_out.len(), 3);
        let first: Event = serde_json::from_slice(&sim.resend_out[0]).expect("event");
        assert_eq!(first.seq, 2);
        assert_eq!(sim.resend_out[0], sim.kept[&2]);
        assert_eq!(sim.tally.gaps, 0);

        // A range past what this boot made, and a range of another boot, are gaps.
        let beyond = signed(
            "re2",
            Action::Resend {
                boot_id: boot,
                from_seq: 20,
                to_seq: 25,
            },
        );
        let earlier = signed(
            "re3",
            Action::Resend {
                boot_id: "boot-older".to_owned(),
                from_seq: 1,
                to_seq: 3,
            },
        );
        run_commands(&mut sim, &token, vec![beyond, earlier]);
        let gaps: Vec<QueueGap> = queued(&sim)
            .into_iter()
            .filter(|(k, _)| *k == EventKind::QueueGap)
            .map(|(_, p)| serde_json::from_value(p).expect("gap"))
            .collect();
        assert_eq!(gaps.len(), 2);
        assert!(
            gaps.iter()
                .all(|g| g.is_valid() && g.cause == GapCause::ResendMissing)
        );
        assert_eq!((gaps[0].from_seq, gaps[0].to_seq), (20, 25));
        assert_eq!(gaps[1].boot_id.as_deref(), Some("boot-older"));
        assert_eq!(acks(&sim).len(), 3);
    }

    #[test]
    fn a_contest_window_is_reported_by_its_hash() {
        let (mut sim, token) = sim();
        let now = OffsetDateTime::now_utc()
            .replace_nanosecond(0)
            .expect("zero");
        let (start, end) = (
            Timestamp::from(now),
            Timestamp::from(now + time::Duration::hours(2)),
        );
        run_commands(
            &mut sim,
            &token,
            vec![signed("w", Action::SetContestWindow { start, end })],
        );
        let beat: Heartbeat = serde_json::from_slice(&sim.heartbeat(Instant::now())).expect("beat");
        assert_eq!(
            beat.contest_window_sha256,
            Some(ck_protocol::contest_window_sha256(start, end))
        );
        // A window that ends before it starts is refused by the check, and not kept.
        let (mut fresh, token) = (sim, token);
        fresh.window = None;
        let backwards = signed(
            "w2",
            Action::SetContestWindow {
                start: end,
                end: start,
            },
        );
        run_commands(&mut fresh, &token, vec![backwards]);
        assert!(fresh.window.is_none());
        assert_eq!(acks(&fresh).last().map(|a| a.1.as_str()), Some("refused"));
    }

    #[test]
    fn hostile_replies_are_ignored_without_a_panic() {
        let (mut sim, token) = sim();
        let before = sim.queue.len();
        for hostile in [
            &b""[..],
            b"not json",
            b"null",
            b"[]",
            br#"{"commands":"x"}"#,
            br#"{"commands":[1,2,3]}"#,
            br#"{"commands":[{"command":{}}]}"#,
            br#"{"commands":[{"command":{"id":"x","stick_id":"sim-aaaaaa-0001","issued_at":"nope","expires_at":"nope","action":{"type":"shutdown"}},"signature":"00"}]}"#,
            br#"{"commands":[{"command":{"id":"x","stick_id":"sim-aaaaaa-0001","issued_at":"2026-01-01T00:00:00Z","expires_at":"2026-01-01T00:05:00Z","action":{"type":"nothing_known"}},"signature":"00"}]}"#,
            br#"{"hub_time":"yesterday"}"#,
            &[0xFF, 0xFE, 0x00],
        ] {
            sim.handle_reply(&token, hostile, OffsetDateTime::now_utc());
        }
        assert_eq!(sim.queue.len(), before);
        assert!(!sim.shutdown);
        assert!(sim.unreadable >= 8);
        // Many commands in one reply: only the first few are taken.
        let many: Vec<SignedCommand> = (0..100)
            .map(|n| signed(&format!("c{n}"), Action::StopRecording))
            .collect();
        run_commands(&mut sim, &token, many);
        assert_eq!(acks(&sim).len(), MAX_COMMANDS_PER_REPLY);
    }

    #[test]
    fn the_hub_time_gives_the_clock_offset() {
        let (mut sim, token) = sim();
        let hub_time = OffsetDateTime::now_utc() - time::Duration::seconds(30);
        let reply = json!({ "hub_time": Timestamp::from(hub_time).to_string() });
        sim.handle_reply(
            &token,
            reply.to_string().as_bytes(),
            OffsetDateTime::now_utc(),
        );
        let offset = sim.offset_ms.expect("an offset");
        assert!((29_000..=32_000).contains(&offset), "{offset}");
    }

    #[test]
    fn synthetic_files_are_exact_and_repeatable() {
        let a = filler("rec-boot-0001.mkv", 1000);
        assert_eq!(a.len(), 1000);
        assert_eq!(a, filler("rec-boot-0001.mkv", 1000));
        assert_ne!(a, filler("rec-boot-0002.mkv", 1000));
        assert_eq!(filler("x", 0).len(), 0);
        assert_eq!(filler("x", 5 * 1024 * 1024).len(), 5 * 1024 * 1024);
    }

    #[test]
    fn the_commands_of_a_drive_cover_every_action_for_every_stick() {
        let mut seen: BTreeMap<u64, BTreeSet<String>> = BTreeMap::new();
        for round in 0..200 {
            let stick = round % 10;
            let action = action_for(round, 10, 0);
            seen.entry(stick).or_default().insert(action_name(&action));
        }
        for names in seen.values() {
            assert_eq!(names.len(), 8, "{names:?}");
        }
        assert!(matches!(action_for(11, 10, 12), Action::Shutdown));
        assert!(!matches!(action_for(10, 10, 12), Action::Shutdown));
        for round in 0..100 {
            let command = command("x", action_for(round, 3, 7));
            assert!(
                command
                    .check(
                        &command.stick_id,
                        Timestamp::from(OffsetDateTime::now_utc())
                    )
                    .is_ok()
            );
        }
    }

    #[test]
    fn the_report_names_a_command_that_was_never_answered() {
        let mut results = Results::default();
        results.ok.insert("heartbeat", vec![1.0, 2.0, 3.0]);
        results
            .errors
            .entry("event")
            .or_default()
            .insert("HTTP 503".to_owned(), 2);
        let flow = &mut results.flow;
        for (id, name) in [("a1", "message"), ("a2", "screenshot"), ("a3", "shutdown")] {
            flow.sent
                .insert(id.to_owned(), ("sim-x-0001".to_owned(), name.to_owned()));
            flow.seen.insert(id.to_owned());
        }
        flow.seen.insert("hub-own".to_owned());
        flow.acked.insert("a1".to_owned(), "ok");
        flow.finals.insert("a1".to_owned(), "done".to_owned());
        flow.finals.insert("a2".to_owned(), "delivered".to_owned());
        let (text, unanswered) = report(&results, 60.0);
        assert_eq!(unanswered, ["a2", "a3"]);
        assert!(text.contains("never answered: screenshot a2"), "{text}");
        assert!(
            text.contains("never answered: shutdown a3 to sim-x-0001: the Hub says unread"),
            "{text}"
        );
        assert!(text.contains("error: HTTP 503 x2"));
        assert!(text.contains("sent by the organiser: 3"));
        assert!(text.contains("sent by itself (for example resend), received by a stick: 1"));
        assert_eq!(percentile(&[1.0, 2.0, 3.0], 0.5), 2.0);
        assert_eq!(percentile(&[], 0.99), 0.0);
    }

    /// The whole flow against a Hub of this build: pairing, enrolment, sticks that boot, heartbeat,
    /// act on commands and upload, and an organiser who drives them. Needs the Cosmos emulator, like
    /// the Hub's own tests (`CK_TEST_COSMOS_ENDPOINT`, `CK_TEST_COSMOS_KEY`, feature `cosmos-emulator`).
    #[test]
    fn the_whole_flow_runs_against_a_local_hub() {
        use std::net::SocketAddr;
        use std::sync::Arc;

        const PASSWORD: &str = "correct horse battery";
        let Some(store) = cosmos_fixture::TestCosmos::new() else {
            return;
        };
        let dir = tempfile::TempDir::new().expect("temp dir");
        fs::write(dir.path().join("registry.json"), r#"{"sticks":[]}"#).expect("registry");
        let registry = ck_hub::Registry::open(dir.path().join("registry.json")).expect("open");
        let blobs = Arc::new(ck_hub::MemoryBlobs::default());
        let hub = ck_hub::Hub::new(
            registry,
            Arc::new(store),
            None,
            Box::new(OffsetDateTime::now_utc),
        )
        .with_password_cost(ck_hub::PasswordCost {
            memory_kib: 8,
            passes: 1,
        })
        .with_recordings(blobs.clone(), 30);
        hub.create_user("owner@example.org", PASSWORD)
            .expect("a user");
        hub.create_organization("loadtest", "Load test", "owner@example.org")
            .expect("an organization");
        let hub = Arc::new(hub);
        let (session, _) = hub.login("owner@example.org", PASSWORD).expect("login");

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let address = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let address = listener.local_addr().expect("address");
            let app = ck_hub::router(Arc::clone(&hub))
                .into_make_service_with_connect_info::<SocketAddr>();
            tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
            address
        });
        let url = format!("http://{address}");
        let registry_file = dir.path().join("sim.json").to_string_lossy().into_owned();

        // `enrol`: the person approves the code the tool shows.
        let approve = |code: &str, _: u64| {
            assert!(
                hub.answer_pairing(&session, code, true).is_ok(),
                "the pairing is approved"
            );
        };
        let message = enrol_in(
            &new_agent(),
            &url,
            "loadtest",
            1,
            &registry_file,
            Duration::from_millis(200),
            approve,
        )
        .expect("enrolled");
        assert!(message.starts_with("registered 1 sticks"), "{message}");
        // Never over an earlier registry.
        assert!(
            enrol_in(
                &new_agent(),
                &url,
                "loadtest",
                2,
                &registry_file,
                Duration::ZERO,
                |_, _| {}
            )
            .is_err()
        );

        // `run --drive`: the organiser pairs the same way, the session stays in memory.
        let args: Vec<String> = [
            "--hub",
            &url,
            "--registry",
            &registry_file,
            "--seconds",
            "60",
            "--heartbeat-s",
            "2",
            "--event-s",
            "3",
            "--entries",
            "3",
            "--recording-s",
            "5",
            "--recording-kb",
            "8",
            "--off-s",
            "2",
            "--drive",
            "loadtest",
            "--read-s",
            "10",
            "--drain-s",
            "20",
            "--shutdown-every",
            "9",
            "--offline-every",
            "20",
            "--offline-s",
            "5",
            "--readers",
            "2",
            "--reader-s",
            "3",
        ]
        .map(str::to_owned)
        .to_vec();
        let mut options = RunOptions::parse(&args).expect("options");
        // Faster than the command line allows (15 a minute), under the Hub's 20 in a minute.
        options.drive.as_mut().expect("drive").interval = Duration::from_millis(2500);
        options.preload = Duration::from_secs(20);
        let session = pair(&new_agent(), &url, Duration::from_millis(200), |code, _| {
            assert!(hub.answer_pairing(&session, code, true).is_ok());
        })
        .expect("a session");
        let sticks = read_sticks(&registry_file).expect("sticks");
        let results = run_with(&options, &sticks, Some(&session)).expect("run");
        let (text, unanswered) = report(&results, 60.0);
        println!("{text}");

        let flow = &results.flow;
        assert!(flow.sent.len() >= 9, "{text}");
        assert!(unanswered.is_empty(), "{text}");
        assert!(flow.finals.values().all(|s| s == "done"), "{text}");
        let actions: BTreeSet<&str> = flow.sent.values().map(|(_, a)| a.as_str()).collect();
        for wanted in [
            "message",
            "screenshot",
            "self_test",
            "stop_recording",
            "start_recording",
            "note",
            "pause",
            "resume",
            "shutdown",
        ] {
            assert!(actions.contains(wanted), "no {wanted} command: {actions:?}");
        }
        assert!(
            flow.screenshots >= 1 && flow.pictures_ok == flow.screenshots && flow.pictures_bad == 0,
            "{text}"
        );
        assert!(
            flow.preload_ok > 5 && flow.preload_errors == 0,
            "preload: {text}"
        );
        assert!(flow.recordings >= 2, "{text}");
        assert!(flow.tally.boots >= 1, "{text}");
        assert_eq!(flow.upload_failures, 0, "{text}");
        let t = &flow.tally;
        assert!(t.held_ok + t.held_dup > 0, "nothing was replayed: {text}");
        // The run can end inside a stick's outage: those events are counted as never sent.
        assert_eq!(t.held_rejected + t.held_full, 0, "{text}");
        for kind in [
            "reader_me",
            "reader_activity",
            "reader_list",
            "reader_sites",
        ] {
            assert!(results.ok.contains_key(kind), "no {kind}: {text}");
        }
        for kind in [
            "heartbeat",
            "upload_start",
            "upload_chunk",
            "upload_done",
            "command",
            "list",
            "page_commands",
            "page_notes",
            "page_messages",
            "page_network",
            "page_recordings",
            "page_submissions",
            "check",
            "picture",
            "reader_me",
            "reader_activity",
            "reader_list",
            "reader_sites",
        ] {
            assert!(
                !results.errors.contains_key(kind),
                "{kind} had errors: {text}"
            );
        }
        assert!(blobs.names().len() >= 2);
    }
}
