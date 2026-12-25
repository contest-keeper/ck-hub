//! What a stick sent while the Hub was away, taken in later from the queue.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};

use crate::cosmos_fixture::TestCosmos;
use ck_hub::{Hub, Inbox, Registry, Rejection, Store};
use ck_protocol::{Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus};
use ck_protocol::{RecordingMode, StickId, Token};
use tempfile::TempDir;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const TOKEN: &str = "token-of-stick-a";
const NOW: &str = "2026-11-12T20:00:00Z";
/// Inside the stick's contest window, which has closed by [`NOW`].
const SENT: &str = "2026-11-12T10:00:00Z";

fn at(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &Rfc3339).expect("time")
}

fn hub() -> Option<(TempDir, Arc<Hub>, Arc<TestCosmos>)> {
    hub_at(NOW)
}

fn hub_at(now: &'static str) -> Option<(TempDir, Arc<Hub>, Arc<TestCosmos>)> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(
        dir.path().join("registry.json"),
        format!(
            r#"{{"sticks":[{{"stick_id":"stick-a","token":"{TOKEN}","team":"A","site":"Lab",
               "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00",
               "credential_scope":{{"contest_id":"7","valid_from":"2026-11-12T08:00:00Z",
               "valid_until":"2026-11-12T15:00:00Z"}}}}]}}"#
        ),
    )
    .expect("registry");
    let registry = Registry::open(dir.path().join("registry.json")).expect("open");
    let hub = Hub::new(registry, store.clone(), None, Box::new(move || at(now)));
    Some((dir, Arc::new(hub), store))
}

/// The events a stick chains in one boot, each naming the one before it.
fn chain(length: u64) -> Vec<Vec<u8>> {
    let mut previous = FIRST_PREV_HASH.to_owned();
    (1..=length)
        .map(|seq| {
            let next = event_after(seq, &previous);
            previous = ck_crypto::sha256_hex(&next.canonical_bytes());
            serde_json::to_vec(&next).expect("json")
        })
        .collect()
}

fn event(seq: u64) -> Vec<u8> {
    serde_json::to_vec(&event_after(seq, FIRST_PREV_HASH)).expect("json")
}

fn event_after(seq: u64, previous: &str) -> Event {
    Event {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "boot-1".to_owned(),
        seq,
        sent_at: SENT.parse().expect("time"),
        kind: EventKind::Login,
        payload: serde_json::json!({ "user": "ana" }),
        prev_hash: previous.to_owned(),
    }
}

fn heartbeat(seq: u64) -> Vec<u8> {
    serde_json::to_vec(&Heartbeat {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "boot-1".to_owned(),
        seq,
        sent_at: SENT.parse().expect("time"),
        uptime_s: 60,
        hostname: "pc".to_owned(),
        image_version: "1".to_owned(),
        config_sha256: "0".repeat(64),
        team: "A".to_owned(),
        site: "Lab".to_owned(),
        recording: RecorderStatus {
            mode: RecordingMode::Off,
            state: RecorderState::Off,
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
        battery: None,
    })
    .expect("json")
}

fn signature(body: &[u8]) -> String {
    ck_crypto::sign(&Token::new(TOKEN.to_owned()), body)
}

#[test]
fn queued_messages_are_kept_as_of_when_they_were_received() {
    // A day after the window closed.
    let Some((_dir, hub, store)) = hub_at("2026-11-13T15:00:00Z") else {
        return;
    };
    let stick = StickId::parse("stick-a").expect("id");
    let org = {
        // The same body sent live is refused.
        let body = event(1);
        assert_eq!(
            hub.accept_event(Some("stick-a"), Some(&signature(&body)), &body),
            Err(Rejection::Unauthorized)
        );
        store
            .ensure_organization("default", "Default")
            .expect("organization")
            .id
    };

    // Far more than one minute's worth, with the first one arriving last.
    let bodies = chain(200);
    for seq in (2..=200).chain([1, 1]) {
        let body = bodies[usize::try_from(seq - 1).expect("small")].clone();
        let sent = at(SENT) + Duration::seconds(i64::from(seq));
        hub.replay_event(Some("stick-a"), Some(&signature(&body)), &body, sent)
            .expect("kept");
    }
    let kept = store.events(&org, &stick).expect("events");
    let order: Vec<u64> = kept.iter().map(|stored| stored.event.seq).collect();
    assert_eq!(order, (1..=200).collect::<Vec<_>>());
    assert_eq!(kept[0].received_at, at(SENT) + Duration::seconds(1));

    // Nothing is missing, so nothing is flagged; the outage is said instead.
    let view = &hub.sticks(&org).expect("sticks")[0];
    assert_eq!(view.warnings, Vec::<String>::new());
    assert!(
        view.notes[0].contains("was unavailable. 200 reports"),
        "{:?}",
        view.notes
    );

    let body = heartbeat(1);
    hub.replay_heartbeat(Some("stick-a"), Some(&signature(&body)), &body, at(SENT))
        .expect("kept");
    let seen = store
        .last_heartbeat(&org, &stick)
        .expect("read")
        .expect("a heartbeat");
    assert_eq!(seen.received_at, at(SENT));

    // The queue is trusted for the time only: the stick's signature still counts.
    assert_eq!(
        hub.replay_event(Some("stick-a"), Some("00"), &event(201), at(SENT)),
        Err(Rejection::Unauthorized)
    );
}

#[test]
fn an_expired_credential_cannot_accept_events_by_backdating_sent_at() {
    let Some((_dir, hub, _store)) = hub_at("2026-11-12T15:00:00Z") else {
        return;
    };
    let send = |event: &Event| {
        let body = serde_json::to_vec(event).expect("json");
        hub.accept_event(Some("stick-a"), Some(&signature(&body)), &body)
    };
    let held = event_after(1, FIRST_PREV_HASH);
    let mut after = event_after(2, FIRST_PREV_HASH);
    after.sent_at = "2026-11-12T15:00:00Z".parse().expect("time");
    assert_eq!(send(&after), Err(Rejection::Unauthorized));
    assert_eq!(send(&held), Err(Rejection::Unauthorized));
    let body = heartbeat(1);
    assert_eq!(
        hub.accept_heartbeat(Some("stick-a"), Some(&signature(&body)), &body),
        Err(Rejection::Unauthorized)
    );
}

#[test]
fn a_gap_the_queue_fills_stops_being_a_warning() {
    let Some((_dir, hub, store)) = hub_at(SENT) else {
        return;
    };
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let bodies = chain(3);
    let live = |body: &[u8]| hub.accept_event(Some("stick-a"), Some(&signature(body)), body);
    live(&bodies[0]).expect("first");
    live(&bodies[2]).expect("third, while the second waits");
    assert_eq!(hub.sticks(&org).expect("sticks")[0].warnings.len(), 1);

    hub.replay_event(
        Some("stick-a"),
        Some(&signature(&bodies[1])),
        &bodies[1],
        at(SENT),
    )
    .expect("second, from the queue");
    let view = &hub.sticks(&org).expect("sticks")[0];
    assert_eq!(view.warnings, Vec::<String>::new());
    assert!(
        view.notes[0].contains("was unavailable. 1 reports"),
        "{:?}",
        view.notes
    );
}

/// A stick whose queue is full drops reports and leaves a gap in the sequence. Replayed events are
/// only marked as queued, so the gap has to be found when the list is read.
#[test]
fn reports_a_stick_dropped_are_said_once_with_how_many() {
    let Some((_dir, hub, store)) = hub_at(SENT) else {
        return;
    };
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let bodies = chain(9);
    for seq in [1, 2, 5, 6, 9] {
        let body = &bodies[seq - 1];
        hub.replay_event(Some("stick-a"), Some(&signature(body)), body, at(SENT))
            .expect("kept");
    }
    assert_eq!(
        hub.sticks(&org).expect("sticks")[0].warnings,
        [
            "Reports lost: 4 report(s) from this stick are missing from the Hub, the first before event 5 of boot boot-1."
        ]
    );
}

/// Reads a request. Returns its first line and the stream to answer on.
fn request(stream: TcpStream) -> (String, TcpStream) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).expect("request line");
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("header");
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().expect("length");
        }
    }
    reader.read_exact(&mut vec![0; length]).expect("body");
    (first.trim().to_owned(), reader.into_inner())
}

fn answer(mut stream: TcpStream, head: &str, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 {head}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .expect("head");
    stream.write_all(body).expect("body");
}

/// A queue and an identity endpoint that answer the given requests in turn. Returns the first line
/// of each request it got.
fn serve(
    listener: TcpListener,
    answers: Vec<(String, Vec<u8>)>,
) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let mut seen = Vec::new();
        for (head, body) in answers {
            let (stream, _) = listener.accept().expect("accept");
            let (first, stream) = request(stream);
            answer(stream, &head, &body);
            seen.push(first);
        }
        seen
    })
}

#[test]
fn a_wide_devices_report_is_kept_before_removal_from_the_queue() {
    let Some((_dir, hub, store)) = hub() else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let event = crate::bodies::wide_devices_event(1);
    let body = serde_json::to_vec(&event).expect("event");
    // The queue returns a text property as a JSON string, with its slashes escaped.
    let received = format!(
        "201 Created\r\nLocation: {base}/hub/messages/1/lock\r\nck-path: \"\\/api\\/v1\\/events\"\r\n\
         ck-received-at: \"{SENT}\"\r\nx-ck-stick: \"stick-a\"\r\nx-ck-signature: \"{}\"\r\n",
        signature(&body)
    );
    let legacy_body = crate::bodies::oversized_login_event();
    let legacy = format!(
        "201 Created\r\nLocation: {base}/hub/messages/2/lock\r\nck-path: \"/api/v1/events\"\r\n\
         ck-received-at: \"{SENT}\"\r\nx-ck-stick: \"stick-a\"\r\nx-ck-signature: \"{}\"\r\n",
        signature(&legacy_body)
    );
    let elsewhere =
        "201 Created\r\nLocation: http://example.invalid/hub/messages/3/lock\r\n".to_owned();
    let server = serve(
        listener,
        vec![
            ("200 OK\r\n".to_owned(), br#"{"access_token":"t"}"#.to_vec()),
            (received, body),
            ("200 OK\r\n".to_owned(), Vec::new()),
            (legacy, legacy_body),
            ("200 OK\r\n".to_owned(), Vec::new()),
            (elsewhere, Vec::new()),
            ("204 No Content\r\n".to_owned(), Vec::new()),
        ],
    );
    let inbox = Inbox::new(
        &format!("{base}/hub"),
        format!("{base}/token"),
        "header".to_owned(),
        None,
    );

    assert_eq!(inbox.take_one(&hub), Ok(true));
    assert_eq!(inbox.take_one(&hub), Ok(true), "drop the oversized login");
    assert!(inbox.take_one(&hub).is_err(), "a lock address elsewhere");
    assert_eq!(inbox.take_one(&hub), Ok(false));

    let seen = server.join().expect("server");
    assert!(seen[1].starts_with("POST /hub/messages/head?timeout=30 "));
    assert!(seen[2].starts_with("DELETE /hub/messages/1/lock "));
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let stick = StickId::parse("stick-a").expect("id");
    let kept = store.device_events(&org, &stick).expect("events");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].event.payload, event["payload"]);
    assert_eq!(kept[0].received_at, at(SENT));
    assert_eq!(store.events(&org, &stick).expect("all events").len(), 1);
}

/// The queue is slow to remove the first message of stick-a: it waits until the one of stick-b is
/// gone. A Hub that keeps one message at a time would wait for ever.
#[test]
fn a_slow_stick_does_not_hold_up_the_others_and_its_own_messages_stay_in_order() {
    let Some((_dir, hub, _store)) = hub() else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let mut waiting = Vec::new();
    for (name, stick, seq) in [
        ("a1", "stick-a", 1),
        ("a2", "stick-a", 2),
        ("b1", "stick-b", 1),
    ] {
        let body = heartbeat(seq);
        let head = format!(
            "201 Created\r\nLocation: {base}/hub/messages/{name}/lock\r\nck-path: \"/api/v1/heartbeat\"\r\n\
             ck-received-at: \"{SENT}\"\r\nx-ck-stick: \"{stick}\"\r\nx-ck-signature: \"{}\"\r\n",
            signature(&body)
        );
        waiting.push((head, body));
    }
    let waiting = Mutex::new(waiting.into_iter());
    let removed = Arc::new((Mutex::new(Vec::<String>::new()), Condvar::new()));
    let limit = std::time::Duration::from_secs(20);
    let queue = {
        let removed = Arc::clone(&removed);
        Arc::new(move |stream: TcpStream| {
            let (first, stream) = request(stream);
            if first.starts_with("POST /hub/messages/head") {
                let next = waiting.lock().expect("waiting").next();
                let Some((head, body)) = next else {
                    std::thread::sleep(limit);
                    return;
                };
                answer(stream, &head, &body);
            } else if first.starts_with("DELETE ") {
                let name = first.split('/').nth(3).expect("name").to_owned();
                let (names, changed) = &*removed;
                let mut names = names.lock().expect("removed");
                if name == "a1" {
                    names = changed
                        .wait_while(names, |names| !names.contains(&"b1".to_owned()))
                        .expect("removed");
                }
                names.push(name);
                changed.notify_all();
                answer(stream, "200 OK\r\n", b"");
            } else {
                answer(stream, "200 OK\r\n", br#"{"access_token":"t"}"#);
            }
        })
    };
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || queue(stream.expect("accept")));
        }
    });
    let inbox = Inbox::new(
        &format!("{base}/hub"),
        format!("{base}/token"),
        "header".to_owned(),
        None,
    );
    Arc::new(inbox).start(&hub).expect("start");

    let (names, changed) = &*removed;
    let (names, _) = changed
        .wait_timeout_while(names.lock().expect("removed"), limit, |names| {
            names.len() < 3
        })
        .expect("removed");
    assert_eq!(*names, ["b1", "a1", "a2"]);
}

#[test]
fn an_older_queued_heartbeat_still_keeps_its_network_once() {
    let Some((_dir, hub, store)) = hub() else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    let mut answers = vec![("200 OK\r\n".to_owned(), br#"{"access_token":"t"}"#.to_vec())];
    let earlier = at(SENT);
    let later = earlier + Duration::seconds(10);
    for (seq, received, network) in [
        (2, later, "198.51.100.0"),
        (1, earlier, "203.0.113.0"),
        (1, earlier, "192.0.2.0"),
    ] {
        let body = heartbeat(seq);
        let received = received.format(&Rfc3339).expect("time");
        let head = format!(
            "201 Created\r\nLocation: {base}/hub/messages/{seq}/lock\r\nck-path: \"/api/v1/heartbeat\"\r\n\
             ck-received-at: \"{received}\"\r\nx-ck-stick: \"stick-a\"\r\nx-ck-signature: \"{}\"\r\n\
             ck-source-network: \"{network}\"\r\n",
            signature(&body)
        );
        answers.push((head, body));
        answers.push(("200 OK\r\n".to_owned(), Vec::new()));
    }
    let server = serve(listener, answers);
    let inbox = Inbox::new(
        &format!("{base}/hub"),
        format!("{base}/token"),
        "header".to_owned(),
        None,
    );
    for _ in 0..3 {
        assert_eq!(inbox.take_one(&hub), Ok(true));
    }
    server.join().expect("server");

    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let stick = StickId::parse("stick-a").expect("id");
    let ip = |text: &str| text.parse::<std::net::IpAddr>().expect("ip");
    assert_eq!(
        store
            .heartbeat_networks(&org, &stick, earlier, later + Duration::SECOND)
            .expect("both networks"),
        [ip("203.0.113.0"), ip("198.51.100.0")],
        "the older receipt is kept once, and the duplicate is not"
    );
    assert_eq!(
        store
            .heartbeat_networks(&org, &stick, earlier, later)
            .expect("only one earlier network"),
        [ip("203.0.113.0")]
    );
    let last = store
        .last_heartbeat(&org, &stick)
        .expect("last")
        .expect("heartbeat");
    assert_eq!(last.heartbeat.seq, 2);
    assert_eq!(last.count, 1);
    let removed = store
        .delete_stick_data_before(&org, &stick, later, 10)
        .expect("retention");
    assert_eq!(removed.get("heartbeat_networks"), Some(&1));
    assert_eq!(
        store
            .heartbeat_networks(&org, &stick, earlier, later + Duration::SECOND)
            .expect("only the later network remains"),
        [ip("198.51.100.0")]
    );
}

#[test]
fn the_last_message_time_is_the_latest_one_received_not_the_last_stored() {
    let Some((_dir, hub, store)) = hub_at("2026-11-13T15:00:00Z") else {
        return;
    };
    let stick = StickId::parse("stick-a").expect("id");
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let first = event_after(1, FIRST_PREV_HASH);
    let second = Event {
        seq: 2,
        prev_hash: ck_crypto::sha256_hex(&first.canonical_bytes()),
        kind: EventKind::Message,
        payload: serde_json::json!({ "text": "hello" }),
        ..first.clone()
    };
    let third = Event {
        seq: 3,
        prev_hash: ck_crypto::sha256_hex(&second.canonical_bytes()),
        ..second.clone()
    };
    // The later message is stored after the earlier one, but was received before it.
    for (event, seconds) in [(first, 1), (second, 500), (third, 10)] {
        let body = serde_json::to_vec(&event).expect("json");
        hub.replay_event(
            Some("stick-a"),
            Some(&signature(&body)),
            &body,
            at(SENT) + Duration::seconds(seconds),
        )
        .expect("kept");
    }
    let view = &hub.sticks(&org).expect("sticks")[0];
    assert_eq!(
        view.last_message_at,
        Some(at(SENT) + Duration::seconds(500))
    );
    assert_eq!(store.events(&org, &stick).expect("events").len(), 3);
}
