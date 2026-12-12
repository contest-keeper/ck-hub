//! Gap repair (W1 1.4): a hole in a stick's events is asked for with `resend`, filled only by an
//! event that links into the chain on both sides, and settled by a `queue_gap` or after three asks.

use std::fs;
use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{Hole, HoleState, Hub, PasswordCost, Registry, Role, Store, router};
use ck_protocol::{
    Action, Event, EventHead, EventKind, FIRST_PREV_HASH, Heartbeat, QueueState, SIGNATURE_HEADER,
    STICK_HEADER, SignedCommand, StickId, Token,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const TOKEN: &str = "token-of-stick-a";
const PASSWORD: &str = "correct horse battery";
const BOOT: &str = "boot-1";

struct Setup {
    _dir: TempDir,
    app: Router,
    store: Arc<TestCosmos>,
    org: String,
    now: Arc<Mutex<OffsetDateTime>>,
    /// The events the stick made, in order; `made[i]` has seq `i + 1`.
    made: Vec<Event>,
    heartbeats: u64,
}

fn setup() -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    fs::write(
        dir.path().join("registry.json"),
        r#"{"sticks":[
            {"stick_id":"stick-a","token":"token-of-stick-a","team":"Team A","site":"Lab 1",
             "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00","machine_number":1}
        ]}"#,
    )
    .expect("registry");
    let registry = Registry::open(dir.path().join("registry.json")).expect("open");
    let now = Arc::new(Mutex::new(
        OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time"),
    ));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    let hub = Hub::new(registry, store.clone(), None, clock).with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    hub.create_user("owner@example.org", PASSWORD)
        .expect("a user");
    hub.create_organization("default", "Default", "owner@example.org")
        .expect("an organization");
    let org = store
        .organization_by_slug("default")
        .expect("read")
        .expect("the organization")
        .id;
    hub.add_member("default", "owner@example.org", Role::Owner)
        .ok();
    Some(Setup {
        _dir: dir,
        app: router(Arc::new(hub)),
        store,
        org,
        now,
        made: Vec::new(),
        heartbeats: 0,
    })
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn post(app: &Router, path: &str, body: Vec<u8>) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, ck_crypto::sign(&Token::new(TOKEN), &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await
}

fn hash(event: &Event) -> String {
    ck_crypto::sha256_hex(&event.canonical_bytes())
}

impl Setup {
    /// Makes the next `count` events of the stick, chained, without sending them.
    fn make(&mut self, count: usize) {
        for _ in 0..count {
            let prev_hash = self.made.last().map_or(FIRST_PREV_HASH.to_owned(), hash);
            let seq = self.made.len() as u64 + 1;
            self.made.push(Event {
                stick_id: StickId::parse("stick-a").expect("id"),
                boot_id: BOOT.to_owned(),
                seq,
                prev_hash,
                sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
                kind: EventKind::Login,
                payload: json!({ "username": format!("user{seq}") }),
            });
        }
    }

    async fn send_event(&self, event: &Event) -> StatusCode {
        post(&self.app, "/api/v1/events", event.canonical_bytes())
            .await
            .0
    }

    /// Sends the made events with these sequence numbers.
    async fn send(&self, seqs: &[u64]) {
        for &seq in seqs {
            let event = &self.made[usize::try_from(seq).expect("seq") - 1];
            assert_eq!(self.send_event(event).await, StatusCode::OK, "event {seq}");
        }
    }

    /// A heartbeat that reports the last made event and `pending` events still waiting; returns
    /// the commands of the reply.
    async fn heartbeat(&mut self, capabilities: &[&str], pending: u32) -> Vec<SignedCommand> {
        self.heartbeats += 1;
        let mut heartbeat: Heartbeat = serde_json::from_value(json!({
            "stick_id": "stick-a", "boot_id": BOOT, "seq": self.heartbeats,
            "sent_at": "2026-11-12T10:00:00Z", "uptime_s": 45, "hostname": "team-1",
            "image_version": "ck-os development", "config_sha256": "0".repeat(64),
            "team": "Team", "site": "Lab 1", "recording": { "mode": "low", "state": "recording" },
        }))
        .expect("heartbeat");
        heartbeat.capabilities = capabilities.iter().map(|&c| c.to_owned()).collect();
        heartbeat.event_head = self.made.last().map(|last| EventHead {
            seq: last.seq,
            hash: hash(last),
        });
        heartbeat.queue = Some(QueueState {
            pending,
            ..QueueState::default()
        });
        let body = serde_json::to_vec(&heartbeat).expect("json");
        let (status, reply) = post(&self.app, "/api/v1/heartbeat", body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        serde_json::from_value(reply["commands"].clone()).unwrap_or_default()
    }

    async fn resends(&mut self) -> Vec<(u64, u64)> {
        self.heartbeat(&["resend"], 0)
            .await
            .into_iter()
            .filter_map(|c| match c.command.action {
                Action::Resend {
                    boot_id,
                    from_seq,
                    to_seq,
                } if boot_id == BOOT => Some((from_seq, to_seq)),
                _ => None,
            })
            .collect()
    }

    fn later(&self, seconds: i64) {
        *self.now.lock().expect("clock") += Duration::seconds(seconds);
    }

    fn holes(&self) -> Vec<Hole> {
        let stick = StickId::parse("stick-a").expect("id");
        self.store.holes(&self.org, &stick, false).expect("holes")
    }

    /// The open holes as `(from, to, attempts)`.
    fn open_holes(&self) -> Vec<(u64, u64, u32)> {
        let mut open: Vec<_> = self
            .holes()
            .into_iter()
            .filter(|h| h.state == HoleState::Open)
            .map(|h| (h.from_seq, h.to_seq, h.attempts))
            .collect();
        open.sort_unstable();
        open
    }

    /// Makes a `queue_gap` event that says `from` to `to` are gone.
    fn push_gap(&mut self, from: u64, to: u64) {
        let last = self.made.last().expect("an event before").clone();
        self.made.push(Event {
            seq: last.seq + 1,
            prev_hash: hash(&last),
            kind: EventKind::QueueGap,
            payload: json!({ "from_seq": from, "to_seq": to, "cause": "resend_missing" }),
            ..last
        });
    }
}

#[tokio::test]
async fn a_hole_is_asked_for_filled_and_not_asked_again() {
    let Some(mut s) = setup() else { return };
    s.make(6);
    s.send(&[1, 2, 5, 6]).await;
    assert_eq!(
        s.resends().await,
        [],
        "a new hole waits a minute: 3 may be on its way"
    );
    s.later(61);
    assert_eq!(s.resends().await, [(3, 4)]);
    assert_eq!(s.resends().await, [], "at most one ask a minute");

    s.send(&[3, 4]).await;
    let [hole] = s.holes().try_into().expect("one hole");
    assert_eq!(hole.state, HoleState::Filled);
    s.later(61);
    assert_eq!(s.resends().await, [], "a filled hole is not asked for");
}

#[tokio::test]
async fn only_a_true_event_fills_a_hole() {
    let Some(mut s) = setup() else { return };
    s.make(4);
    s.send(&[1, 2, 4]).await;
    let true_three = s.made[2].clone();

    // A wrong link to event 2.
    let mut forged = true_three.clone();
    forged.prev_hash = "0".repeat(64);
    assert_eq!(s.send_event(&forged).await, StatusCode::CONFLICT);
    // The right link to event 2, but not the event 4 links to.
    let mut forged = true_three.clone();
    forged.payload = json!({ "username": "someone-else" });
    assert_eq!(s.send_event(&forged).await, StatusCode::CONFLICT);

    assert_eq!(s.send_event(&true_three).await, StatusCode::OK);
    assert_eq!(
        s.send_event(&true_three).await,
        StatusCode::CONFLICT,
        "an event the Hub has is still a repeat"
    );
    // Below the newest and outside any hole.
    assert_eq!(s.send_event(&s.made[1].clone()).await, StatusCode::CONFLICT);
    assert_eq!(s.holes()[0].state, HoleState::Filled);
}

#[tokio::test]
async fn a_hole_is_asked_for_three_times_and_then_given_up() {
    let Some(mut s) = setup() else { return };
    s.make(3);
    s.send(&[1, 3]).await;
    for ask in 1..=3 {
        s.later(61);
        assert_eq!(s.resends().await, [(2, 2)], "ask {ask}");
    }
    s.later(61);
    assert_eq!(s.resends().await, []);
    assert_eq!(
        s.holes()[0].state,
        HoleState::Open,
        "the last ask may still be answered"
    );
    s.later(61);
    assert_eq!(s.resends().await, []);
    assert_eq!(s.holes()[0].state, HoleState::GaveUp);
    assert_eq!(
        s.send_event(&s.made[1].clone()).await,
        StatusCode::CONFLICT,
        "a hole given up takes nothing"
    );
}

#[tokio::test]
async fn events_missing_above_a_given_up_hole_are_a_hole_of_their_own() {
    let Some(mut s) = setup() else { return };
    s.make(2);
    s.send(&[1]).await;
    s.heartbeat(&["resend"], 0).await;
    for _ in 0..4 {
        s.later(121);
        s.resends().await;
    }
    assert_eq!(s.holes()[0].state, HoleState::GaveUp);
    s.make(2);
    s.send(&[4]).await;
    assert_eq!(
        s.open_holes(),
        [(3, 3, 0)],
        "2 stays given up, 3 is asked for"
    );
}

#[tokio::test]
async fn an_ask_that_brings_events_back_starts_the_count_again() {
    let Some(mut s) = setup() else { return };
    s.make(4);
    s.send(&[1, 4]).await;
    for _ in 0..2 {
        s.later(61);
        assert_eq!(s.resends().await, [(2, 3)]);
    }
    s.send(&[2]).await;
    s.later(61);
    assert_eq!(s.resends().await, [(3, 3)]);
    let open: Vec<_> = s.open_holes();
    assert_eq!(open, [(3, 3, 1)]);
}

#[tokio::test]
async fn one_open_hole_covers_a_missing_span() {
    let Some(mut s) = setup() else { return };
    s.make(4);
    s.send(&[1, 2]).await;
    s.heartbeat(&["resend"], 0).await;
    s.make(2);
    s.heartbeat(&["resend"], 0).await;
    assert_eq!(
        s.open_holes(),
        [(3, 6, 0)],
        "the head moved on: the hole widens"
    );
    s.send(&[3]).await;
    s.heartbeat(&["resend"], 0).await;
    assert_eq!(s.open_holes(), [(4, 6, 0)], "no second hole over 4 to 6");
    s.send(&[5]).await;
    assert_eq!(s.open_holes(), [(4, 4, 0), (6, 6, 0)], "split around 5");
}

#[tokio::test]
async fn a_queue_gap_in_the_middle_keeps_both_ends() {
    let Some(mut s) = setup() else { return };
    s.make(5);
    s.send(&[1, 5]).await;
    s.push_gap(3, 3);
    s.send(&[6]).await;
    assert_eq!(s.open_holes(), [(2, 2, 0), (4, 4, 0)]);
    s.push_gap(2, 2);
    s.send(&[7]).await;
    assert_eq!(
        s.open_holes(),
        [(4, 4, 0)],
        "a gap at the bottom settles that part"
    );
}

#[tokio::test]
async fn a_queue_gap_closes_the_hole() {
    let Some(mut s) = setup() else { return };
    s.make(3);
    s.send(&[1, 3]).await;
    let prev_hash = hash(&s.made[2]);
    s.made.push(Event {
        seq: 4,
        prev_hash,
        kind: EventKind::QueueGap,
        payload: json!({ "from_seq": 2, "to_seq": 2, "cause": "resend_missing" }),
        ..s.made[2].clone()
    });
    s.send(&[4]).await;
    assert_eq!(s.holes()[0].state, HoleState::Lost);
    s.later(61);
    assert_eq!(s.resends().await, []);
}

#[tokio::test]
async fn events_the_heartbeat_counts_and_the_hub_lacks_are_a_hole() {
    let Some(mut s) = setup() else { return };
    s.make(2);
    s.send(&[1, 2]).await;
    s.make(2);
    // Still waiting on the stick: on their way, not missing.
    s.heartbeat(&["resend"], 2).await;
    assert_eq!(s.holes(), []);
    s.heartbeat(&["resend"], 0).await;
    s.later(61);
    assert_eq!(s.resends().await, [(3, 4)]);
}

#[tokio::test]
async fn a_stick_that_cannot_resend_is_not_asked() {
    let Some(mut s) = setup() else { return };
    s.make(3);
    s.send(&[1, 3]).await;
    s.later(61);
    assert_eq!(s.heartbeat(&[], 0).await.len(), 0);
    assert_eq!(s.holes()[0].attempts, 0, "the hole is still recorded");
}
