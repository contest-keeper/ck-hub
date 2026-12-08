//! Bodies the Hub refuses are counted per stick and hour (W1 1.2), so a stick whose reports do not
//! arrive shows it on its page.

use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use ck_hub::{Hub, RefusalCounts, RefusalHour, Registry, Rejection, Store};
use ck_protocol::{
    Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus, RecordingMode,
    StickId, Token,
};
use tempfile::TempDir;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const TOKEN: &str = "token-of-stick-a";
const START: &str = "2026-11-12T10:20:00Z";

struct Setup {
    dir: TempDir,
    hub: Hub,
    store: Arc<TestCosmos>,
    now: Arc<Mutex<OffsetDateTime>>,
    org: String,
}

fn at(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &Rfc3339).expect("time")
}

fn setup() -> Option<Setup> {
    setup_with("")
}

/// `extra` is added to the stick's registry entry, for example its credential scope.
fn setup_with(extra: &str) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(
        dir.path().join("registry.json"),
        format!(
            r#"{{"sticks":[{{"stick_id":"stick-a","token":"{TOKEN}","team":"A","site":"Lab",
               "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00"{extra}}}]}}"#
        ),
    )
    .expect("registry");
    let registry = Registry::open(dir.path().join("registry.json")).expect("open");
    let now = Arc::new(Mutex::new(at(START)));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    let hub = Hub::new(registry, store.clone(), None, clock);
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    Some(Setup {
        dir,
        hub,
        store,
        now,
        org,
    })
}

fn stick() -> StickId {
    StickId::parse("stick-a").expect("id")
}

fn heartbeat(seq: u64) -> Vec<u8> {
    serde_json::to_vec(&Heartbeat {
        stick_id: stick(),
        boot_id: "boot-1".to_owned(),
        seq,
        sent_at: START.parse().expect("time"),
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
    })
    .expect("json")
}

fn event(seq: u64) -> Vec<u8> {
    serde_json::to_vec(&Event {
        stick_id: stick(),
        boot_id: "boot-1".to_owned(),
        seq,
        sent_at: START.parse().expect("time"),
        kind: EventKind::Login,
        payload: serde_json::json!({ "user": "ana" }),
        prev_hash: FIRST_PREV_HASH.to_owned(),
    })
    .expect("json")
}

fn sign(body: &[u8]) -> String {
    ck_crypto::sign(&Token::new(TOKEN.to_owned()), body)
}

fn refused(setup: &Setup) -> RefusalCounts {
    setup
        .hub
        .refused_last_hour(&setup.org, &stick())
        .expect("counts")
}

#[test]
fn each_refusal_reason_is_counted() {
    let Some(setup) = setup() else { return };
    let hub = &setup.hub;
    let ok = heartbeat(1);
    hub.accept_heartbeat(Some("stick-a"), Some(&sign(&ok)), &ok)
        .expect("accepted");

    // Bad signature, on a heartbeat and on an event.
    let wrong = sign(b"something else");
    assert_eq!(
        hub.accept_heartbeat(Some("stick-a"), Some(&wrong), &heartbeat(2)),
        Err(Rejection::Unauthorized)
    );
    assert_eq!(
        hub.accept_event(Some("stick-a"), Some(&wrong), &event(1)),
        Err(Rejection::Unauthorized)
    );
    // Signed, but not a heartbeat.
    let junk = b"{not json".to_vec();
    assert!(matches!(
        hub.accept_heartbeat(Some("stick-a"), Some(&sign(&junk)), &junk),
        Err(Rejection::BadRequest(_))
    ));
    // The same heartbeat again.
    assert!(matches!(
        hub.accept_heartbeat(Some("stick-a"), Some(&sign(&ok)), &ok),
        Err(Rejection::Conflict(_))
    ));
    // From the queue, with a bad signature: the stick has already dropped it.
    assert_eq!(
        hub.replay_event(Some("stick-a"), Some(&wrong), &event(2), at(START)),
        Err(Rejection::Unauthorized)
    );

    assert_eq!(
        refused(&setup),
        RefusalCounts {
            bad_signature: 2,
            replay: 1,
            malformed: 1,
            queued: 1,
        }
    );
    let view = &hub.sticks(&setup.org).expect("sticks")[0];
    assert_eq!(view.refused_last_hour, refused(&setup));
    assert!(
        view.warnings.contains(
            &"reports refused in the last hour: 2 bad signature, 1 unreadable, \
              1 refused from the queue"
                .to_owned()
        ),
        "{:?}",
        view.warnings
    );
    let json = serde_json::to_value(view).expect("json");
    assert_eq!(json["refused_last_hour"]["bad_signature"], 2);
}

#[test]
fn what_is_not_lost_is_not_counted() {
    let Some(setup) = setup() else { return };
    let hub = &setup.hub;
    // An unknown stick: anyone can name one, and it must not fill the store.
    let body = heartbeat(1);
    assert_eq!(
        hub.accept_heartbeat(Some("stick-zz"), Some(&sign(&body)), &body),
        Err(Rejection::Unauthorized)
    );
    // No stick named at all.
    assert!(hub.accept_heartbeat(None, None, &body).is_err());
    // A queued copy of what the Hub already has.
    hub.accept_heartbeat(Some("stick-a"), Some(&sign(&body)), &body)
        .expect("accepted");
    assert!(matches!(
        hub.replay_heartbeat(Some("stick-a"), Some(&sign(&body)), &body, at(START)),
        Err(Rejection::Conflict(_))
    ));
    hub.flush_refusals().expect("flushed");

    assert_eq!(refused(&setup), RefusalCounts::default());
    let unknown = StickId::parse("stick-zz").expect("id");
    assert_eq!(
        setup
            .store
            .refusals(&setup.org, &unknown, at("2026-01-01T00:00:00Z"))
            .expect("read"),
        Vec::<RefusalHour>::new()
    );
    let view = &hub.sticks(&setup.org).expect("sticks")[0];
    assert!(view.warnings.is_empty(), "{:?}", view.warnings);
}

#[test]
fn counts_reach_the_store_once_per_flush_and_age_out_after_two_hours() {
    let Some(setup) = setup() else { return };
    let hub = &setup.hub;
    let wrong = sign(b"something else");
    for seq in 1..=5 {
        let _ = hub.accept_heartbeat(Some("stick-a"), Some(&wrong), &heartbeat(seq));
    }
    // Counted before it is written, so the page is current.
    assert_eq!(refused(&setup).bad_signature, 5);
    let since = at("2026-11-12T00:00:00Z");
    assert_eq!(
        setup
            .store
            .refusals(&setup.org, &stick(), since)
            .expect("read"),
        Vec::<RefusalHour>::new()
    );

    hub.flush_refusals().expect("flushed");
    hub.flush_refusals().expect("nothing more to write");
    let stored = setup
        .store
        .refusals(&setup.org, &stick(), since)
        .expect("read");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].hour, at("2026-11-12T10:00:00Z"));
    assert_eq!(stored[0].counts.bad_signature, 5);
    assert_eq!(refused(&setup).bad_signature, 5);

    // Still shown in the next hour, gone the hour after.
    *setup.now.lock().expect("clock") = at(START) + Duration::hours(1);
    assert_eq!(refused(&setup).bad_signature, 5);
    *setup.now.lock().expect("clock") = at(START) + Duration::hours(2);
    assert_eq!(refused(&setup), RefusalCounts::default());
}

#[test]
fn a_restarted_hub_reads_the_stored_counts() {
    let Some(first) = setup() else { return };
    let wrong = sign(b"something else");
    let _ = first
        .hub
        .accept_heartbeat(Some("stick-a"), Some(&wrong), &heartbeat(1));
    first.hub.flush_refusals().expect("flushed");

    // A new Hub on the same store, with one more refusal before its page is read.
    let registry = Registry::open(first.dir.path().join("registry.json")).expect("open");
    let now = at(START) + Duration::minutes(5);
    let second = Hub::new(registry, first.store.clone(), None, Box::new(move || now));
    let _ = second.accept_heartbeat(Some("stick-a"), Some(&wrong), &heartbeat(2));
    second.flush_refusals().expect("flushed");
    let counts = second
        .refused_last_hour(&first.org, &stick())
        .expect("counts");
    assert_eq!(counts.bad_signature, 2);
}

#[test]
fn a_count_of_a_stick_gone_before_the_flush_is_not_written() {
    let Some(setup) = setup() else { return };
    let wrong = sign(b"something else");
    let _ = setup
        .hub
        .accept_heartbeat(Some("stick-a"), Some(&wrong), &heartbeat(1));
    assert_eq!(refused(&setup).bad_signature, 1);
    // The stick leaves the Hub between the refusal and the flush.
    std::fs::write(setup.dir.path().join("registry.json"), r#"{"sticks":[]}"#).expect("registry");

    setup.hub.flush_refusals().expect("flushed");
    assert_eq!(
        setup
            .store
            .refusals(&setup.org, &stick(), at("2026-11-12T00:00:00Z"))
            .expect("read"),
        Vec::<RefusalHour>::new()
    );
}

#[test]
fn a_stick_left_on_after_its_contest_is_not_counted_as_forged() {
    // The credential ended at 10:00; the stick keeps sending correctly signed heartbeats.
    let Some(setup) = setup_with(
        r#","credential_scope":{"contest_id":"7","valid_from":"2026-11-12T08:00:00Z",
           "valid_until":"2026-11-12T10:00:00Z"}"#,
    ) else {
        return;
    };
    let hub = &setup.hub;
    for seq in 1..=3 {
        let body = heartbeat(seq);
        assert_eq!(
            hub.accept_heartbeat(Some("stick-a"), Some(&sign(&body)), &body),
            Err(Rejection::Unauthorized)
        );
    }
    let body = heartbeat(4);
    assert_eq!(
        hub.replay_heartbeat(Some("stick-a"), Some(&sign(&body)), &body, at(START)),
        Err(Rejection::Unauthorized)
    );
    assert_eq!(refused(&setup), RefusalCounts::default());

    // A wrong signature is still a bad signature, inside the window or not.
    let wrong = sign(b"something else");
    let _ = hub.accept_heartbeat(Some("stick-a"), Some(&wrong), &heartbeat(5));
    assert_eq!(refused(&setup).bad_signature, 1);
}
