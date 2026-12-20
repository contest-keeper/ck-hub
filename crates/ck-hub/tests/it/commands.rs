//! Commands from the Hub to a stick: who may send, delivery in the heartbeat reply, the ack that
//! closes a command, expiry and the limits.

use std::fs;
use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{Hub, MAX_SNAPSHOT_BYTES, MemoryBlobs, PasswordCost, Registry, Role, Store, router};
use ck_protocol::{
    Action, CommandAck, Event, EventKind, FIRST_PREV_HASH, Firewall, Heartbeat, QueueState,
    RecorderState, RecorderStatus, RecordingMode, SIGNATURE_HEADER, STICK_HEADER, SignedCommand,
    StickId, Token,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const TOKEN_A: &str = "token-of-stick-a";
const TOKEN_B: &str = "token-of-stick-b";
const PASSWORD: &str = "correct horse battery";

struct Setup {
    _dir: TempDir,
    app: Router,
    hub: Arc<Hub>,
    store: Arc<TestCosmos>,
    now: Arc<Mutex<OffsetDateTime>>,
}

fn setup() -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    fs::write(
        dir.path().join("registry.json"),
        r#"{"sticks":[
            {"stick_id":"stick-a","token":"token-of-stick-a","team":"Team A","site":"Lab 1",
             "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00","machine_number":1},
            {"stick_id":"stick-b","token":"token-of-stick-b","team":"Team B","site":"Lab 1",
             "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00","machine_number":2}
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
    let hub = Hub::new(registry, store.clone(), None, clock)
        .with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        })
        .with_recordings(Arc::new(MemoryBlobs::default()), 30);
    for email in [
        "owner@example.org",
        "admin@example.org",
        "viewer@example.org",
    ] {
        hub.create_user(email, PASSWORD).expect("a user");
    }
    hub.create_organization("default", "Default", "owner@example.org")
        .expect("an organization");
    hub.add_member("default", "admin@example.org", Role::Admin)
        .expect("an admin");
    hub.add_member("default", "viewer@example.org", Role::Viewer)
        .expect("a viewer");
    let hub = Arc::new(hub);
    Some(Setup {
        _dir: dir,
        app: router(Arc::clone(&hub)),
        hub,
        store,
        now,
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
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn cookie(app: &Router, email: &str) -> String {
    let request = Request::post("/api/v1/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "email": email, "password": PASSWORD }).to_string(),
        ))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    response.headers()["set-cookie"]
        .to_str()
        .expect("text")
        .split(';')
        .next()
        .expect("cookie")
        .to_owned()
}

async fn send(app: &Router, cookie: &str, stick: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post(format!("/api/v1/orgs/default/sticks/{stick}/commands"))
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    call(app, request).await
}

async fn history(app: &Router, cookie: &str, stick: &str) -> Value {
    let request = Request::get(format!("/api/v1/orgs/default/sticks/{stick}/commands"))
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, json) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    json
}

fn sign(token: &str, body: &[u8]) -> String {
    ck_crypto::sign(&Token::new(token), body)
}

/// A heartbeat from a stick; returns the commands in the reply.
async fn heartbeat(app: &Router, stick: &str, token: &str, seq: u64) -> Vec<SignedCommand> {
    heartbeat_with(app, stick, token, seq, false, false).await
}

async fn heartbeat_with_unlock(
    app: &Router,
    stick: &str,
    token: &str,
    seq: u64,
    screen_unlock: bool,
) -> Vec<SignedCommand> {
    heartbeat_with(app, stick, token, seq, screen_unlock, false).await
}

async fn heartbeat_with(
    app: &Router,
    stick: &str,
    token: &str,
    seq: u64,
    screen_unlock: bool,
    screenshot: bool,
) -> Vec<SignedCommand> {
    heartbeat_caps(app, stick, token, seq, (screen_unlock, screenshot, false)).await
}

/// A heartbeat that advertises (screen unlock, screenshot, recording control).
async fn heartbeat_caps(
    app: &Router,
    stick: &str,
    token: &str,
    seq: u64,
    caps: (bool, bool, bool),
) -> Vec<SignedCommand> {
    heartbeat_reporting(app, stick, token, seq, caps, None).await
}

/// [`heartbeat_caps`] from a stick that also reports the hash of the allowed sites it has applied.
async fn heartbeat_reporting(
    app: &Router,
    stick: &str,
    token: &str,
    seq: u64,
    (screen_unlock, screenshot, recording_control): (bool, bool, bool),
    allowed_sites_sha256: Option<String>,
) -> Vec<SignedCommand> {
    let caps = (screen_unlock, screenshot, recording_control);
    heartbeat_walling(app, stick, token, seq, caps, allowed_sites_sha256, None).await
}

/// [`heartbeat_reporting`] from a stick that may also report its firewall.
async fn heartbeat_walling(
    app: &Router,
    stick: &str,
    token: &str,
    seq: u64,
    (screen_unlock, screenshot, recording_control): (bool, bool, bool),
    allowed_sites_sha256: Option<String>,
    firewall: Option<Firewall>,
) -> Vec<SignedCommand> {
    let heartbeat = Heartbeat {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: "boot-1".to_owned(),
        seq,
        sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
        uptime_s: 45 + seq,
        hostname: "team-1".to_owned(),
        image_version: "ck-os development".to_owned(),
        config_sha256: "0".repeat(64),
        team: "Team".to_owned(),
        site: "Lab 1".to_owned(),
        recording: RecorderStatus {
            mode: RecordingMode::Low,
            state: RecorderState::Recording,
        },
        screen_unlock,
        screenshot,
        recording_control,
        allowed_sites_sha256,
        firewall,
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
    };
    let (status, json) = post_heartbeat(app, token, &heartbeat).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    json.get("commands")
        .map(|list| serde_json::from_value(list.clone()).expect("signed commands"))
        .unwrap_or_default()
}

async fn post_heartbeat(app: &Router, token: &str, heartbeat: &Heartbeat) -> (StatusCode, Value) {
    let body = serde_json::to_vec(heartbeat).expect("json");
    let request = Request::post("/api/v1/heartbeat")
        .header(STICK_HEADER, heartbeat.stick_id.as_str())
        .header(SIGNATURE_HEADER, sign(token, &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await
}

/// An ack event from a stick, the first of its boot.
async fn ack(app: &Router, stick: &str, token: &str, command_id: &str, result: &str) -> StatusCode {
    ack_in(app, "boot-ack", stick, token, command_id, result).await
}

async fn ack_in(
    app: &Router,
    boot: &str,
    stick: &str,
    token: &str,
    command_id: &str,
    result: &str,
) -> StatusCode {
    let payload = serde_json::to_value(CommandAck {
        command_id: command_id.to_owned(),
        result: serde_json::from_value(json!(result)).expect("a result"),
        refusal: None,
    })
    .expect("json");
    let body = Event {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: boot.to_owned(),
        seq: 1,
        prev_hash: FIRST_PREV_HASH.to_owned(),
        sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
        kind: EventKind::CommandAck,
        payload,
    }
    .canonical_bytes();
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, stick)
        .header(SIGNATURE_HEADER, sign(token, &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await.0
}

fn message(text: &str) -> Value {
    json!({ "action": { "type": "message", "text": text } })
}

async fn activity(app: &Router, cookie: &str, method: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri("/api/v1/orgs/default/activity")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::empty())
        .expect("request");
    call(app, request).await
}

/// The log names people, so a viewer gets none of it; it never holds a message's text; and it
/// cannot be emptied at all.
#[tokio::test]
async fn the_hourly_clean_up_removes_old_commands_when_no_new_one_comes() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let (status, sent) = send(&s.app, &admin, "stick-a", &message("old words")).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    *s.now.lock().expect("clock") += Duration::days(91);
    s.hub.purge_expired().expect("purged");
    let admin = cookie(&s.app, "admin@example.org").await;
    let left = history(&s.app, &admin, "stick-a").await;
    assert!(!left.to_string().contains("old words"), "{left}");
}

#[tokio::test]
async fn the_activity_log_is_for_admins_and_nobody_can_empty_it() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let (status, sent) = send(&s.app, &admin, "stick-a", &message("secret words")).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    let id = sent["id"].as_str().expect("id");
    assert!(ack(&s.app, "stick-a", TOKEN_A, id, "ok").await.is_success());
    let refused = activity(&s.app, &viewer, "GET").await.0;
    assert_eq!(refused, StatusCode::FORBIDDEN);
    let (status, list) = activity(&s.app, &admin, "GET").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let text = list.to_string();
    assert!(
        text.contains("sent the message command to Team A"),
        "{text}"
    );
    assert!(
        text.contains("the message command to Team A: done"),
        "{text}"
    );
    assert!(!text.contains("secret words"), "{text}");

    *s.now.lock().expect("clock") += Duration::days(31);
    s.hub.purge_activity().expect("purged");
    let admin = cookie(&s.app, "admin@example.org").await;
    assert_eq!(activity(&s.app, &admin, "GET").await.1, json!([]));
    let (status, sent) = send(&s.app, &admin, "stick-a", &message("again")).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");

    // Append-only: no route empties it.
    assert_eq!(
        activity(&s.app, &admin, "DELETE").await.0,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn unlock_requires_the_right_admin_and_only_reaches_a_capable_stick() {
    let Some(s) = setup() else { return };
    let unlock = json!({ "action": { "type": "unlock_screen" } });
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    assert_eq!(
        send(&s.app, &viewer, "stick-a", &unlock).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, answer) = send(&s.app, &admin, "stick-a", &unlock).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        answer["error"]
            .as_str()
            .expect("error")
            .contains("has not reported support for unlocking the screen")
    );
    assert_eq!(
        heartbeat_with_unlock(&s.app, "stick-a", TOKEN_A, 1, true).await,
        Vec::new()
    );

    s.hub
        .create_user("elsewhere@example.org", PASSWORD)
        .expect("an account");
    s.hub
        .create_organization("elsewhere", "Elsewhere", "elsewhere@example.org")
        .expect("another organization");
    let other_admin = cookie(&s.app, "elsewhere@example.org").await;
    let elsewhere = Request::post("/api/v1/orgs/elsewhere/sticks/stick-a/commands")
        .header("cookie", other_admin)
        .body(Body::from(unlock.to_string()))
        .expect("request");
    assert_eq!(call(&s.app, elsewhere).await.0, StatusCode::NOT_FOUND);

    let (status, queued) = send(&s.app, &admin, "stick-a", &unlock).await;
    assert_eq!(status, StatusCode::CREATED, "{queued}");
    let id = queued["id"].as_str().expect("id");
    assert_eq!(queued["action"]["type"], "unlock_screen");
    assert_eq!(
        send(&s.app, &admin, "stick-a", &message("Still works"))
            .await
            .0,
        StatusCode::CREATED
    );

    // After a downgrade, the old stick can still read normal commands in the reply.
    let legacy_reply = heartbeat(&s.app, "stick-a", TOKEN_A, 2).await;
    assert!(
        matches!(legacy_reply.as_slice(), [one] if matches!(one.command.action, Action::Message { .. }))
    );
    let commands = history(&s.app, &viewer, "stick-a").await;
    let held = commands
        .as_array()
        .expect("commands")
        .iter()
        .find(|command| command["id"] == id)
        .expect("Unlock");
    assert_eq!(held["state"], "failed");
    assert_eq!(
        send(&s.app, &admin, "stick-a", &unlock).await.0,
        StatusCode::BAD_REQUEST
    );

    // The closed command is never delivered, even once the stick reports support.
    let current_reply = heartbeat_with_unlock(&s.app, "stick-a", TOKEN_A, 3, true).await;
    assert!(current_reply.iter().all(|command| command.command.id != id));
}

#[tokio::test]
async fn only_an_admin_or_owner_may_send_and_a_viewer_may_read() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let (status, _) = send(&s.app, &viewer, "stick-a", &message("hi")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let admin = cookie(&s.app, "admin@example.org").await;
    let (status, sent) = send(&s.app, &admin, "stick-a", &message("hi")).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    assert_eq!(sent["state"], "queued");
    assert_eq!(sent["sent_by"], "admin@example.org");
    assert_eq!(
        history(&s.app, &viewer, "stick-a").await[0]["id"],
        sent["id"]
    );

    let request = Request::post("/api/v1/orgs/default/sticks/stick-a/commands")
        .header("content-type", "application/json")
        .body(Body::from(message("hi").to_string()))
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_command_rides_the_heartbeat_reply_signed_and_is_resent_until_acked() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    let (_, sent) = send(
        &s.app,
        &owner,
        "stick-a",
        &message("Contest starts in 5 minutes"),
    )
    .await;
    let id = sent["id"].as_str().expect("id").to_owned();

    // A stick with nothing waiting gets the plain answer.
    assert_eq!(heartbeat(&s.app, "stick-b", TOKEN_B, 1).await, Vec::new());

    let first = heartbeat(&s.app, "stick-a", TOKEN_A, 1).await;
    assert_eq!(first.len(), 1);
    let signed = &first[0];
    assert_eq!(signed.command.id, id);
    assert_eq!(
        signed.command.action,
        Action::Message {
            text: "Contest starts in 5 minutes".to_owned()
        }
    );
    // What the stick checks: the signature with its own secret, then the command itself.
    ck_crypto::verify_command(&Token::new(TOKEN_A), signed).expect("a valid signature");
    // The tagged signature that newer sticks require is sent as well.
    assert!(signed.tagged_signature.is_some());
    let now = s.now.lock().expect("clock").to_owned();
    signed
        .command
        .check(&StickId::parse("stick-a").expect("id"), now.into())
        .expect("a command the stick runs");
    assert_eq!(
        history(&s.app, &owner, "stick-a").await[0]["state"],
        "delivered"
    );

    // A lost reply is no loss: the next heartbeat carries it again.
    assert_eq!(heartbeat(&s.app, "stick-a", TOKEN_A, 2).await.len(), 1);

    assert_eq!(
        ack(&s.app, "stick-a", TOKEN_A, &id, "ok").await,
        StatusCode::OK
    );
    assert_eq!(heartbeat(&s.app, "stick-a", TOKEN_A, 3).await, Vec::new());
    let done = &history(&s.app, &owner, "stick-a").await[0];
    assert_eq!(done["state"], "done");
    assert!(done["finished_at"].is_string());
}

#[tokio::test]
async fn a_refusal_is_kept_with_its_reason() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    let (_, sent) = send(
        &s.app,
        &owner,
        "stick-a",
        &json!({ "action": { "type": "shutdown" } }),
    )
    .await;
    let id = sent["id"].as_str().expect("id");
    heartbeat(&s.app, "stick-a", TOKEN_A, 1).await;
    assert_eq!(
        ack(&s.app, "stick-a", TOKEN_A, id, "refused").await,
        StatusCode::OK
    );
    let shown = &history(&s.app, &owner, "stick-a").await[0];
    assert_eq!(shown["state"], "refused");
}

#[tokio::test]
async fn another_sticks_ack_changes_nothing_and_the_first_ack_decides() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    let (_, sent) = send(
        &s.app,
        &owner,
        "stick-a",
        &json!({ "action": { "type": "lock_screen" } }),
    )
    .await;
    let id = sent["id"].as_str().expect("id");
    heartbeat(&s.app, "stick-a", TOKEN_A, 1).await;

    // Stick B names A's command: the event is kept, the command is not touched.
    assert_eq!(
        ack(&s.app, "stick-b", TOKEN_B, id, "ok").await,
        StatusCode::OK
    );
    assert_eq!(
        history(&s.app, &owner, "stick-a").await[0]["state"],
        "delivered"
    );

    assert_eq!(
        ack(&s.app, "stick-a", TOKEN_A, id, "failed").await,
        StatusCode::OK
    );
    assert_eq!(
        history(&s.app, &owner, "stick-a").await[0]["state"],
        "failed"
    );
    // A late ok does not change the outcome. (A new boot id is needed for a new chain.)
    assert_eq!(
        ack(&s.app, "stick-a", TOKEN_A, id, "ok").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        history(&s.app, &owner, "stick-a").await[0]["state"],
        "failed"
    );
}

#[tokio::test]
async fn a_command_that_expires_is_not_sent_and_shows_as_expired() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    let body = json!({ "action": { "type": "lock_screen" }, "lifetime_seconds": 60 });
    let (status, sent) = send(&s.app, &owner, "stick-a", &body).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    *s.now.lock().expect("clock") += Duration::seconds(61);
    assert_eq!(heartbeat(&s.app, "stick-a", TOKEN_A, 1).await, Vec::new());
    assert_eq!(
        history(&s.app, &owner, "stick-a").await[0]["state"],
        "expired"
    );
}

#[tokio::test]
async fn bad_requests_unknown_sticks_and_the_limits_are_refused() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    assert_eq!(
        send(&s.app, &owner, "nobody", &message("hi")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&s.app, &owner, "stick-a", &message("")).await.0,
        StatusCode::BAD_REQUEST
    );
    for seconds in [5, 3601] {
        let body = json!({ "action": { "type": "shutdown" }, "lifetime_seconds": seconds });
        assert_eq!(
            send(&s.app, &owner, "stick-a", &body).await.0,
            StatusCode::BAD_REQUEST,
            "{seconds}"
        );
    }
    let nonsense = json!({ "action": { "type": "format_disk" } });
    assert_eq!(
        send(&s.app, &owner, "stick-a", &nonsense).await.0,
        StatusCode::BAD_REQUEST
    );

    for i in 0..10 {
        let (status, body) = send(&s.app, &owner, "stick-a", &message(&format!("n{i}"))).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    assert_eq!(
        send(&s.app, &owner, "stick-a", &message("one more"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    // The limit is per stick: another stick still takes commands.
    assert_eq!(
        send(&s.app, &owner, "stick-b", &message("hi")).await.0,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn one_person_may_send_only_so_many_commands_a_minute() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    let mut last = StatusCode::CREATED;
    for i in 0..21 {
        // Sticks take ten each, so alternate and let the clock pass the stick limit by acking none:
        // use short messages on both sticks, then the person limit shows first at the 21st.
        let stick = if i % 2 == 0 { "stick-a" } else { "stick-b" };
        last = send(&s.app, &owner, stick, &message("x")).await.0;
        if i < 20 {
            assert_eq!(last, StatusCode::CREATED, "{i}");
        }
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_command_can_be_read_by_its_id_and_not_across_organizations() {
    let Some(s) = setup() else { return };
    let owner = cookie(&s.app, "owner@example.org").await;
    let (_, sent) = send(&s.app, &owner, "stick-a", &message("hi")).await;
    let request = Request::get(format!(
        "/api/v1/orgs/default/commands/{}",
        sent["id"].as_str().expect("id")
    ))
    .header("cookie", &owner)
    .body(Body::empty())
    .expect("request");
    let (status, one) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["action"]["text"], "hi");
    let request = Request::get("/api/v1/orgs/default/commands/nope")
        .header("cookie", &owner)
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::NOT_FOUND);
}

/// An event of any kind from a stick, the first of its boot.
async fn stick_event(
    app: &Router,
    stick: &str,
    token: &str,
    kind: EventKind,
    payload: Value,
) -> StatusCode {
    stick_event_in(app, "boot-kind", stick, token, kind, payload).await
}

/// [`stick_event`] as the first event of `boot`.
async fn stick_event_in(
    app: &Router,
    boot: &str,
    stick: &str,
    token: &str,
    kind: EventKind,
    payload: Value,
) -> StatusCode {
    let body = Event {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: boot.to_owned(),
        seq: 1,
        prev_hash: FIRST_PREV_HASH.to_owned(),
        sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
        kind,
        payload,
    }
    .canonical_bytes();
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, stick)
        .header(SIGNATURE_HEADER, sign(token, &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await.0
}

#[tokio::test]
async fn screenshot_reaches_only_a_stick_that_reports_support() {
    let Some(s) = setup() else { return };
    let shot = json!({ "action": { "type": "screenshot" } });
    let admin = cookie(&s.app, "admin@example.org").await;
    let (status, answer) = send(&s.app, &admin, "stick-a", &shot).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(
        answer["error"]
            .as_str()
            .expect("error")
            .contains("support for screenshots")
    );

    heartbeat_with(&s.app, "stick-a", TOKEN_A, 1, false, true).await;
    let (status, queued) = send(&s.app, &admin, "stick-a", &shot).await;
    assert_eq!(status, StatusCode::CREATED, "{queued}");
    let id = queued["id"].as_str().expect("id");
    let reply = heartbeat_with(&s.app, "stick-a", TOKEN_A, 2, false, true).await;
    assert!(matches!(reply.as_slice(), [one] if one.command.action == Action::Screenshot));

    // A stick that went back to an agent without it is not sent the command, and it is closed.
    let (_, second) = send(&s.app, &admin, "stick-a", &shot).await;
    let second = second["id"].as_str().expect("id");
    assert_eq!(heartbeat(&s.app, "stick-a", TOKEN_A, 3).await.len(), 0);
    let commands = history(&s.app, &admin, "stick-a").await;
    let state = |wanted: &str| {
        commands
            .as_array()
            .expect("commands")
            .iter()
            .find(|c| c["id"] == wanted)
            .map(|c| c["state"].clone())
    };
    assert_eq!(state(second), Some(json!("failed")));
    // The first one was delivered and not acknowledged, so it is closed the same way.
    assert_eq!(state(id), Some(json!("failed")));
}

#[tokio::test]
async fn messages_and_team_names_are_checked_and_the_team_is_shown() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let team = |name: &str| json!({ "team": name });
    for bad in [json!({}), team(""), team("a\nb"), team(&"x".repeat(65))] {
        let sent = stick_event(&s.app, "stick-a", TOKEN_A, EventKind::Team, bad).await;
        assert_eq!(sent, StatusCode::BAD_REQUEST);
    }
    for bad in [
        json!({}),
        json!({ "text": "" }),
        json!({ "text": "a\u{1b}" }),
    ] {
        let sent = stick_event(&s.app, "stick-a", TOKEN_A, EventKind::Message, bad).await;
        assert_eq!(sent, StatusCode::BAD_REQUEST);
    }
    let sent = stick_event(
        &s.app,
        "stick-a",
        TOKEN_A,
        EventKind::Team,
        team("Los Pollos"),
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (status, list) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let named = |id: &str| {
        list.as_array()
            .expect("sticks")
            .iter()
            .find(|stick| stick["stick_id"] == id)
            .map(|stick| stick["reported_team"].clone())
    };
    assert_eq!(named("stick-a"), Some(json!("Los Pollos")));
    assert_eq!(named("stick-b"), Some(Value::Null));
}

#[tokio::test]
async fn the_person_of_a_team_event_is_checked_and_shown() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let named = |team: &str, person: Value| json!({ "team": team, "person": person });
    // A person with a control character, past the length or not text is refused, as a team is.
    for bad in [
        json!(
            "Ana
Pop"
        ),
        json!("x".repeat(65)),
        json!(7),
    ] {
        let sent = stick_event(&s.app, "stick-a", TOKEN_A, EventKind::Team, named("T", bad)).await;
        assert_eq!(sent, StatusCode::BAD_REQUEST);
    }
    // An older stick sends no person at all.
    let sent = stick_event(
        &s.app,
        "stick-b",
        TOKEN_B,
        EventKind::Team,
        json!({ "team": "Old" }),
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    let sent = stick_event(
        &s.app,
        "stick-a",
        TOKEN_A,
        EventKind::Team,
        named("Team Test", json!(" Ana Pop ")),
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (status, list) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let field = |id: &str, name: &str| {
        list.as_array()
            .expect("sticks")
            .iter()
            .find(|stick| stick["stick_id"] == id)
            .map(|stick| stick[name].clone())
    };
    assert_eq!(field("stick-a", "reported_team"), Some(json!("Team Test")));
    assert_eq!(field("stick-a", "reported_person"), Some(json!("Ana Pop")));
    assert_eq!(field("stick-b", "reported_team"), Some(json!("Old")));
    assert_eq!(field("stick-b", "reported_person"), Some(Value::Null));
}

/// Uploads `data` as a snapshot named `file`; returns the status of the start, of the one chunk and
/// of the completion (the later ones are `None` when an earlier step was refused).
async fn upload_picture(
    app: &Router,
    file: &str,
    data: &[u8],
) -> (StatusCode, Option<StatusCode>, Option<StatusCode>) {
    let digest = ck_crypto::sha256_hex(data);
    let body = json!({ "file": file, "kind": "snapshot", "size": data.len(), "sha256": digest })
        .to_string();
    let request = Request::post("/api/v1/recordings")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, body.as_bytes()))
        .body(Body::from(body))
        .expect("request");
    let (started, json) = call(app, request).await;
    if started != StatusCode::OK {
        return (started, None, None);
    }
    let id = json["id"].as_str().expect("id");
    let signed = format!("ck-recording-chunk\n{id}\n0\n{digest}");
    let request = Request::put(format!("/api/v1/recordings/{id}/chunks/0"))
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, signed.as_bytes()))
        .header("x-ck-chunk-sha256", &digest)
        .body(Body::from(data.to_vec()))
        .expect("request");
    let put = call(app, request).await.0;
    if put != StatusCode::OK {
        return (started, Some(put), None);
    }
    let request = Request::post(format!("/api/v1/recordings/{id}/complete"))
        .header(STICK_HEADER, "stick-a")
        .header(
            SIGNATURE_HEADER,
            sign(TOKEN_A, format!("ck-recording-complete\n{id}").as_bytes()),
        )
        .body(Body::empty())
        .expect("request");
    (started, Some(put), Some(call(app, request).await.0))
}

async fn screenshot_of(
    app: &Router,
    cookie: Option<&str>,
    command: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::get(format!(
        "/api/v1/orgs/default/commands/{command}/screenshot"
    ));
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        body.collect().await.expect("body").to_bytes().to_vec(),
    )
}

#[tokio::test]
async fn a_screenshot_is_shown_to_members_once_it_has_arrived_as_a_jpeg() {
    let Some(s) = setup() else { return };
    heartbeat_with(&s.app, "stick-a", TOKEN_A, 1, false, true).await;
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let shot = json!({ "action": { "type": "screenshot" } });
    let id = send(&s.app, &admin, "stick-a", &shot).await.1["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let other = send(&s.app, &admin, "stick-a", &message("hi")).await.1["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let name = |id: &str| format!("screenshot-{id}.jpg");
    assert_eq!(
        screenshot_of(&s.app, Some(&viewer), &id).await.0,
        StatusCode::NOT_FOUND
    );

    // Not a JPEG, or too big for a picture: never kept.
    let png = b"\x89PNG\r\n\x1a\n and some more bytes".to_vec();
    let (_, put, _) = upload_picture(&s.app, "not-a-jpeg.jpg", &png).await;
    assert_eq!(put, Some(StatusCode::BAD_REQUEST));
    let big = vec![0; usize::try_from(MAX_SNAPSHOT_BYTES).expect("fits") + 1];
    let (started, _, _) = upload_picture(&s.app, &name(&id), &big).await;
    assert_eq!(started, StatusCode::PAYLOAD_TOO_LARGE);

    let jpeg = b"\xFF\xD8\xFF\xE0 a small picture".to_vec();
    let (_, _, done) = upload_picture(&s.app, &name(&id), &jpeg).await;
    assert_eq!(done, Some(StatusCode::OK));
    let (status, headers, body) = screenshot_of(&s.app, Some(&viewer), &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, jpeg);
    assert_eq!(headers["content-type"], "image/jpeg");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(
        headers["content-security-policy"]
            .to_str()
            .expect("text")
            .contains("sandbox")
    );

    // No login, no picture; a command that is not a screenshot has none, even with a file of its name.
    assert_eq!(
        screenshot_of(&s.app, None, &id).await.0,
        StatusCode::UNAUTHORIZED
    );
    upload_picture(&s.app, &name(&other), &jpeg).await;
    assert_eq!(
        screenshot_of(&s.app, Some(&viewer), &other).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        screenshot_of(&s.app, Some(&viewer), "nothing").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn an_old_screenshot_is_found_among_many_newer_recordings() {
    let Some(s) = setup() else { return };
    heartbeat_with(&s.app, "stick-a", TOKEN_A, 1, false, true).await;
    let admin = cookie(&s.app, "admin@example.org").await;
    let shot = json!({ "action": { "type": "screenshot" } });
    let id = send(&s.app, &admin, "stick-a", &shot).await.1["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let jpeg = b"\xFF\xD8\xFF\xE0 a small picture".to_vec();
    let (_, _, done) = upload_picture(&s.app, &format!("screenshot-{id}.jpg"), &jpeg).await;
    assert_eq!(done, Some(StatusCode::OK));
    // More newer files than the 500 a listing of recordings shows.
    for n in 0..501 {
        // The Hub limits how fast a stick starts uploads.
        if n % 100 == 0 {
            *s.now.lock().expect("clock") += Duration::seconds(61);
        }
        let (started, put, done) = upload_picture(&s.app, &format!("later-{n}.jpg"), &jpeg).await;
        assert_eq!(done, Some(StatusCode::OK), "{n}: {started} {put:?}");
    }
    let (status, _, body) = screenshot_of(&s.app, Some(&admin), &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, jpeg);
}

async fn post_messages(app: &Router, cookie: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post("/api/v1/orgs/default/messages")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    call(app, request).await
}

async fn thread(app: &Router, cookie: &str, stick: &str) -> (StatusCode, Value) {
    let request = Request::get(format!("/api/v1/orgs/default/sticks/{stick}/messages"))
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    call(app, request).await
}

#[tokio::test]
async fn a_thread_holds_what_the_stick_wrote_and_what_was_sent_to_it() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let sent = stick_event(
        &s.app,
        "stick-a",
        TOKEN_A,
        EventKind::Message,
        json!({ "text": "Is the printer working?" }),
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    *s.now.lock().expect("clock") += Duration::seconds(5);
    let (status, answer) = post_messages(
        &s.app,
        &admin,
        &json!({ "text": "Yes.\nAsk the proctor.", "stick_ids": ["stick-a", "stick-a", "stick-b", "nope"] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["sent"], 2);
    assert_eq!(answer["skipped"][0]["stick_id"], "nope");

    let (status, list) = thread(&s.app, &viewer, "stick-a").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let list = list.as_array().expect("thread");
    assert_eq!(list.len(), 2, "the repeated id sent one message");
    assert_eq!(list[0]["from"], "stick");
    assert_eq!(list[0]["text"], "Is the printer working?");
    assert_eq!(list[1]["from"], "organizer");
    assert_eq!(list[1]["by"], "admin@example.org");
    assert_eq!(list[1]["state"], "queued");
    assert_eq!(
        thread(&s.app, &viewer, "stick-b")
            .await
            .1
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        thread(&s.app, &viewer, "x/y").await.0,
        StatusCode::NOT_FOUND
    );

    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (_, sticks) = call(&s.app, request).await;
    let at = |id: &str| {
        sticks
            .as_array()
            .expect("sticks")
            .iter()
            .find(|stick| stick["stick_id"] == id)
            .map(|stick| stick["last_message_at"].clone())
    };
    assert!(at("stick-a").is_some_and(|v| v.is_string()));
    assert_eq!(at("stick-b"), Some(Value::Null));
}

#[tokio::test]
async fn only_admins_send_messages_and_the_text_and_list_are_checked() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let body = |text: &str, ids: &[&str]| json!({ "text": text, "stick_ids": ids });
    let (status, _) = post_messages(&s.app, &viewer, &body("hi", &["stick-a"])).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for bad in [
        body("", &["stick-a"]),
        body("a\u{1b}", &["stick-a"]),
        body(&"x".repeat(501), &["stick-a"]),
        body("hi", &[]),
        json!({ "text": "hi" }),
    ] {
        let (status, answer) = post_messages(&s.app, &admin, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    }
    let many: Vec<String> = (0..1001).map(|n| format!("stick-{n}")).collect();
    let (status, _) =
        post_messages(&s.app, &admin, &json!({ "text": "hi", "stick_ids": many })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A message to many sticks is one send; the limit is on sends.
    for _ in 0..20 {
        let (status, _) = post_messages(&s.app, &admin, &body("hi", &["stick-a", "stick-b"])).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _) = post_messages(&s.app, &admin, &body("hi", &["stick-a"])).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn an_announcement_reaches_every_stick_of_its_contest_only() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let org = s
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("org")
        .id;
    let autumn: ck_hub::Stick = serde_json::from_value(json!({
        "stick_id": "stick-c", "token": "token-of-stick-c", "contest": "Autumn", "team": "Team C",
    }))
    .expect("stick");
    s.store.add_stick(&org, autumn).expect("stick");
    let announce = |text: &str, contest: &str| json!({ "text": text, "contest": contest });

    assert_eq!(
        post_messages(&s.app, &viewer, &announce("Lunch at 12", "Spring"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    for bad in [
        announce("   \n ", "Spring"),
        announce(&"x".repeat(501), "Spring"),
        announce("a\tb", "Spring"),
        announce("hi", "Nowhere"),
        announce("hi", " "),
        json!({ "text": "hi", "contest": "Spring", "stick_ids": ["stick-a"] }),
    ] {
        let (status, answer) = post_messages(&s.app, &admin, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {answer}");
    }

    // Neither stick has reported: an announcement waits for them, unlike a batch.
    let text = format!("  Lunch at 12.\n{}  ", "x".repeat(480));
    let (status, sent) = post_messages(&s.app, &admin, &announce(&text, "Spring")).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["sent"], 2);
    assert_eq!(sent["skipped"], json!([]));
    for stick in ["stick-a", "stick-b"] {
        let list = thread(&s.app, &viewer, stick).await.1;
        assert_eq!(list[0]["text"], text.trim(), "{stick}");
        assert_eq!(list[0]["state"], "queued");
    }
    assert_eq!(thread(&s.app, &viewer, "stick-c").await.1, json!([]));

    // One Global line for the whole announcement, findable by its contest, never with the text.
    let log = activity(&s.app, &admin, "GET").await.1;
    let line = log
        .as_array()
        .expect("log")
        .iter()
        .find(|e| e["what"] == "made an announcement to 2 sticks of the contest Spring")
        .unwrap_or_else(|| panic!("no announcement line in {log}"));
    assert_eq!(line["batch"], sent["batch"]);
    assert!(!log.to_string().contains("Lunch"));
}

async fn post_batch(app: &Router, cookie: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::post("/api/v1/orgs/default/batches")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    call(app, request).await
}

fn item<'a>(batch: &'a Value, stick: &str, action: &str) -> &'a Value {
    batch["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["stick_id"] == stick && i["action"] == action)
        .unwrap_or_else(|| panic!("no {action} item for {stick} in {batch}"))
}

#[tokio::test]
async fn a_batch_queues_in_order_and_skips_offline_and_incapable_sticks_with_a_reason() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    // A can control recording; B is online but an old agent; neither has been seen yet.
    let (status, none) = post_batch(
        &s.app,
        &admin,
        &json!({ "contest": "Spring", "actions": [{ "type": "lock_screen" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{none}");
    assert_eq!(
        (none["targets"].as_u64(), none["queued"].as_u64()),
        (Some(2), Some(0))
    );
    assert_eq!(
        item(&none, "stick-a", "lock_screen")["reason"],
        "The stick is offline."
    );

    heartbeat_caps(&s.app, "stick-a", TOKEN_A, 1, (false, false, true)).await;
    heartbeat_caps(&s.app, "stick-b", TOKEN_B, 1, (false, false, false)).await;
    let body = json!({
        "contest": "Spring",
        "actions": [{ "type": "start_recording" }, { "type": "screenshot" }, { "type": "lock_screen" }],
    });
    let (status, batch) = post_batch(&s.app, &admin, &body).await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch["targets"], 2);
    assert_eq!(batch["queued"], 3, "{batch}");
    assert_eq!(batch["skipped"], 3, "{batch}");
    assert_eq!(
        item(&batch, "stick-a", "start_recording")["status"],
        "queued"
    );
    assert_eq!(item(&batch, "stick-a", "screenshot")["status"], "skipped");
    assert!(
        item(&batch, "stick-a", "screenshot")["reason"]
            .as_str()
            .expect("reason")
            .contains("support for screenshots")
    );
    assert_eq!(item(&batch, "stick-b", "lock_screen")["status"], "queued");
    assert!(
        item(&batch, "stick-b", "start_recording")["reason"]
            .as_str()
            .expect("reason")
            .contains("recording control")
    );

    // The commands are the ordinary ones: A gets only its two, never an action it lacks.
    let reply = heartbeat_caps(&s.app, "stick-a", TOKEN_A, 2, (false, false, true)).await;
    assert!(
        matches!(reply.as_slice(), [one, two]
            if one.command.action == Action::StartRecording && two.command.action == Action::LockScreen),
        "{reply:?}"
    );
    let id = item(&batch, "stick-a", "start_recording")["command_id"]
        .as_str()
        .expect("id");
    assert_eq!(
        ack(&s.app, "stick-a", TOKEN_A, id, "ok").await,
        StatusCode::OK
    );
    let commands = history(&s.app, &admin, "stick-a").await;
    assert!(
        commands
            .as_array()
            .expect("commands")
            .iter()
            .any(|c| c["id"] == id && c["state"] == "done")
    );

    // A stick that went quiet is skipped again.
    *s.now.lock().expect("clock") += Duration::seconds(120);
    let (_, late) = post_batch(
        &s.app,
        &admin,
        &json!({ "stick_ids": ["stick-a"], "actions": [{ "type": "start_recording" }] }),
    )
    .await;
    assert_eq!(late["skipped"], 1, "{late}");
}

#[tokio::test]
async fn a_batch_needs_an_admin_a_clear_target_and_a_confirmed_count_for_what_ends_something() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    heartbeat_caps(&s.app, "stick-a", TOKEN_A, 1, (true, true, true)).await;
    heartbeat_caps(&s.app, "stick-b", TOKEN_B, 1, (true, true, true)).await;
    let lock = json!([{ "type": "lock_screen" }]);

    let (status, _) = post_batch(
        &s.app,
        &viewer,
        &json!({ "contest": "Spring", "actions": lock }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    for bad in [
        json!({ "actions": lock }),
        json!({ "contest": "Spring", "stick_ids": ["stick-a"], "actions": lock }),
        json!({ "contest": "Nowhere", "actions": lock }),
        json!({ "contest": "Spring", "actions": [] }),
        json!({ "contest": "Spring", "actions": [{ "type": "lock_screen" }, { "type": "lock_screen" }] }),
        json!({ "contest": "Spring", "actions": [{ "type": "wipe" }] }),
        json!({ "contest": "Spring", "actions": lock, "surprise": 1 }),
    ] {
        let (status, answer) = post_batch(&s.app, &admin, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} -> {answer}");
    }

    for (name, action) in [
        ("shutdown", json!({ "type": "shutdown" })),
        ("unlock", json!({ "type": "unlock_screen" })),
        ("stop", json!({ "type": "stop_recording" })),
    ] {
        let body = json!({ "contest": "Spring", "actions": [action] });
        let (status, answer) = post_batch(&s.app, &admin, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {answer}");
        assert!(
            answer["error"]
                .as_str()
                .expect("error")
                .contains("2 sticks")
        );
        let mut wrong = body.clone();
        wrong["confirm"] = json!(1);
        let (status, _) = post_batch(&s.app, &admin, &wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
    let (status, ok) = post_batch(
        &s.app,
        &admin,
        &json!({ "contest": "Spring", "actions": [{ "type": "shutdown" }], "confirm": 2 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    assert_eq!(ok["queued"], 2);
}

async fn change_sites(app: &Router, cookie: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::post("/api/v1/orgs/default/allowed-sites")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    call(app, request).await
}

async fn make_contest(app: &Router, cookie: &str, method: &str) {
    let request = Request::builder()
        .method(method)
        .uri("/api/v1/orgs/default/contests/Spring")
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"default_profile_id":null,"rounds":[]}"#))
        .expect("request");
    assert_eq!(call(app, request).await.0, StatusCode::NO_CONTENT);
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|site| (*site).to_owned()).collect()
}

/// A heartbeat of stick a that reports having applied `list`.
async fn applied(s: &Setup, seq: u64, list: &[&str]) -> Vec<SignedCommand> {
    let hash = ck_protocol::allowed_sites_sha256(&names(list));
    heartbeat_reporting(
        &s.app,
        "stick-a",
        TOKEN_A,
        seq,
        (false, false, false),
        Some(hash),
    )
    .await
}

fn only_list(commands: &[SignedCommand]) -> (String, Vec<String>) {
    assert_eq!(commands.len(), 1, "{commands:?}");
    let Action::SetAllowedSites { sites } = &commands[0].command.action else {
        panic!("not a site list: {commands:?}");
    };
    (commands[0].command.id.clone(), sites.clone())
}

/// The lists reach a stick that can take them, once, and one that cannot never gets the command.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One stick's story, in order.
async fn allowed_sites_follow_the_contest_and_the_stick() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    make_contest(&s.app, &admin, "PUT").await;
    let add = json!({ "contest": "Spring", "add": ["b.example.org"] });
    assert_eq!(
        change_sites(&s.app, &viewer, add.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    for (bad, status) in [
        (
            json!({ "contest": "Spring", "add": ["ok.example.org", "*.com"] }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "contest": "Autumn", "add": ["a.org"] }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "stick": "stick-z", "add": ["a.org"] }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            change_sites(&s.app, &admin, bad.clone()).await.0,
            status,
            "{bad}"
        );
    }
    // Nothing to send while there is no list.
    assert_eq!(applied(&s, 1, &[]).await, Vec::new());
    assert_eq!(change_sites(&s.app, &admin, add).await.0, StatusCode::OK);

    // A stick that reports no hash cannot read the command.
    assert_eq!(heartbeat(&s.app, "stick-b", TOKEN_B, 1).await, Vec::new());
    assert_eq!(history(&s.app, &admin, "stick-b").await, json!([]));
    // Nor does one that lost the support while a command waited, e.g. booted from an older image.
    let none = Some(ck_protocol::allowed_sites_sha256(&[]));
    let sent =
        heartbeat_reporting(&s.app, "stick-b", TOKEN_B, 2, (false, false, false), none).await;
    assert_eq!(only_list(&sent).1, names(&["b.example.org"]));
    assert_eq!(heartbeat(&s.app, "stick-b", TOKEN_B, 3).await, Vec::new());
    assert_eq!(
        history(&s.app, &admin, "stick-b").await[0]["state"],
        "failed"
    );

    let own = json!({ "stick": "stick-a", "add": ["a.example.org", "b.example.org"] });
    assert_eq!(change_sites(&s.app, &admin, own).await.0, StatusCode::OK);
    let both = ["a.example.org", "b.example.org"];
    let (first, sites) = only_list(&applied(&s, 2, &[]).await);
    assert_eq!(sites, names(&both));
    // Still open: the same command again, not a second one.
    assert_eq!(only_list(&applied(&s, 3, &[]).await).0, first);
    assert_eq!(
        history(&s.app, &admin, "stick-a")
            .await
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // It takes none of the places of what people send.
    for n in 0..10 {
        let (status, answer) = send(&s.app, &admin, "stick-a", &message("hi")).await;
        assert_eq!(status, StatusCode::CREATED, "{n}: {answer}");
    }
    assert!(
        ack(&s.app, "stick-a", TOKEN_A, &first, "ok")
            .await
            .is_success()
    );
    assert!(
        applied(&s, 4, &both)
            .await
            .iter()
            .all(|c| c.command.id != first)
    );
    let log = activity(&s.app, &admin, "GET").await.1.to_string();
    assert!(
        log.contains("allowed b.example.org for the contest Spring"),
        "{log}"
    );
    // The hand-sent attempt above is refused and logged as such; no such command was ever sent.
    assert!(!log.contains("sent the set allowed sites command"), "{log}");

    // By hand it is refused.
    let manual = json!({ "action": { "type": "set_allowed_sites", "sites": [] } });
    assert_eq!(
        send(&s.app, &admin, "stick-a", &manual).await.0,
        StatusCode::BAD_REQUEST
    );

    // Removing the last site sends the empty list.
    *s.now.lock().expect("clock") += Duration::hours(2);
    let admin = cookie(&s.app, "admin@example.org").await;
    for scope in [
        json!({ "contest": "Spring" }),
        json!({ "stick": "stick-a" }),
    ] {
        let mut change = scope;
        change["remove"] = json!(both);
        assert_eq!(change_sites(&s.app, &admin, change).await.0, StatusCode::OK);
    }
    let (cleared, sites) = only_list(&applied(&s, 5, &both).await);
    assert_eq!(sites, Vec::<String>::new());

    // A stick that fails to apply it is not sent it again with every heartbeat.
    assert!(
        ack_in(&s.app, "boot-ack-2", "stick-a", TOKEN_A, &cleared, "failed")
            .await
            .is_success()
    );
    assert_eq!(applied(&s, 6, &both).await, Vec::new());
    *s.now.lock().expect("clock") += Duration::minutes(6);
    assert_ne!(only_list(&applied(&s, 7, &both).await).0, cleared);
    let log = activity(&s.app, &admin, "GET").await.1.to_string();
    // The refused hand-sent attempt is logged as such; a stick is never sent the command.
    assert!(!log.contains("sent the set allowed sites command"), "{log}");
}

#[tokio::test]
async fn a_change_that_would_put_a_stick_over_the_limit_is_refused() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    make_contest(&s.app, &admin, "PUT").await;
    let many = |prefix: &str, count: usize| -> Vec<String> {
        (0..count)
            .map(|n| format!("{prefix}{n}.example.org"))
            .collect()
    };
    let own = json!({ "stick": "stick-b", "add": many("own", 60) });
    assert_eq!(change_sites(&s.app, &admin, own).await.0, StatusCode::OK);
    let (status, answer) = change_sites(
        &s.app,
        &admin,
        json!({ "contest": "Spring", "add": many("c", 141) }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(
        answer["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("Team B")),
        "{answer}"
    );
    let fits = json!({ "contest": "Spring", "add": many("c", 140) });
    assert_eq!(change_sites(&s.app, &admin, fits).await.0, StatusCode::OK);
    let one_more = json!({ "stick": "stick-b", "add": ["last.example.org"] });
    assert_eq!(
        change_sites(&s.app, &admin, one_more).await.0,
        StatusCode::BAD_REQUEST
    );
    // A deleted contest takes its list with it.
    make_contest(&s.app, &admin, "DELETE").await;
    let request = Request::get("/api/v1/orgs/default/allowed-sites")
        .header("cookie", &admin)
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&s.app, request).await.1["contests"], json!({}));
}

/// A list that was replaced is still open for a while; it must never reach the stick again.
#[tokio::test]
async fn a_replaced_list_is_not_sent_again() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    make_contest(&s.app, &admin, "PUT").await;
    let change =
        |add: &str, remove: &str| json!({ "contest": "Spring", "add": [add], "remove": [remove] });
    change_sites(&s.app, &admin, change("a.org", "")).await;
    let (old, _) = only_list(&applied(&s, 1, &[]).await);
    *s.now.lock().expect("clock") += Duration::seconds(1);
    change_sites(&s.app, &admin, change("b.org", "a.org")).await;
    let (new, sites) = only_list(&applied(&s, 2, &[]).await);
    assert_eq!(sites, names(&["b.org"]));
    assert_ne!(new, old);
    assert!(
        ack(&s.app, "stick-a", TOKEN_A, &new, "ok")
            .await
            .is_success()
    );
    assert_eq!(applied(&s, 3, &["b.org"]).await, Vec::new());
    // Back to nothing before the stick took the next list: that one must not go out either.
    *s.now.lock().expect("clock") += Duration::seconds(1);
    change_sites(&s.app, &admin, change("c.org", "")).await;
    only_list(&applied(&s, 4, &["b.org"]).await);
    change_sites(
        &s.app,
        &admin,
        json!({ "contest": "Spring", "remove": ["c.org"] }),
    )
    .await;
    assert_eq!(applied(&s, 5, &["b.org"]).await.iter().filter(|c| matches!(&c.command.action, Action::SetAllowedSites { sites } if sites.contains(&"c.org".to_owned()))).count(), 0);
}

/// A heartbeat of stick a, which can edit its firewall and reports `replaced` as the list in force.
async fn walled(s: &Setup, seq: u64, replaced: Option<&[&str]>) -> Vec<Action> {
    let hash = |list: &[&str]| ck_protocol::allowed_sites_sha256(&names(list));
    let firewall = Firewall {
        allowed: Some(names(replaced.unwrap_or(&["*.own.org", "co.uk"]))),
        replaced_sha256: replaced.map(hash),
    };
    let none = Some(hash(&[]));
    heartbeat_walling(
        &s.app,
        "stick-a",
        TOKEN_A,
        seq,
        (false, false, false),
        none,
        Some(firewall),
    )
    .await
    .into_iter()
    .map(|c| c.command.action)
    .collect()
}

async fn firewall_of(s: &Setup, cookie: &str, stick: &str) -> Value {
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let sticks = call(&s.app, request).await.1;
    sticks
        .as_array()
        .expect("sticks")
        .iter()
        .find(|view| view["stick_id"] == stick)
        .expect("the stick")["firewall"]
        .clone()
}

fn replace(list: &[&str]) -> Action {
    Action::ReplaceAllowedSites { sites: names(list) }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One firewall's story, in order.
async fn a_firewall_list_replaces_the_profile_and_a_sticks_own_wins() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    make_contest(&s.app, &admin, "PUT").await;
    let whole = json!({ "contest": "Spring", "set": ["b.org", "a.org", "b.org"] });
    assert_eq!(
        change_sites(&s.app, &viewer, whole.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    for bad in [
        json!({ "contest": "Spring", "set": ["a.org", "*.com"] }),
        json!({ "contest": "Spring", "set": ["a.org\nb.org"] }),
        json!({ "contest": "Spring", "set": (0..201).map(|n| format!("a{n}.org")).collect::<Vec<_>>() }),
        json!({ "contest": "Spring", "set": [], "reset": true }),
        json!({ "contest": "Spring", "set": [], "add": ["a.org"] }),
        json!({ "contest_firewall": "Spring", "add": ["a.org"] }),
        json!({ "contest_firewall": "Spring", "reset": true }),
    ] {
        assert_eq!(
            change_sites(&s.app, &admin, bad.clone()).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    // Nothing saved: a stick keeps its own list, and what it reports is shown as such.
    assert_eq!(walled(&s, 1, None).await, []);
    assert_eq!(
        firewall_of(&s, &admin, "stick-a").await,
        json!({ "reported": ["*.own.org", "co.uk"], "cannot_keep": ["co.uk"] })
    );

    let (status, answer) = change_sites(&s.app, &admin, whole).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["sites"], json!(["a.org", "b.org"]));
    assert_eq!(walled(&s, 2, None).await, [replace(&["a.org", "b.org"])]);
    assert_eq!(firewall_of(&s, &admin, "stick-a").await["state"], "pending");
    // Not acknowledged yet, so the same command comes along; no second one is made.
    assert_eq!(
        walled(&s, 3, Some(&["a.org", "b.org"])).await,
        [replace(&["a.org", "b.org"])]
    );
    let view = firewall_of(&s, &admin, "stick-a").await;
    assert_eq!(view["state"], "applied");
    assert_eq!(view["saved_for"], "contest");

    // A stick that reports no firewall never gets the command.
    let none = Some(ck_protocol::allowed_sites_sha256(&[]));
    let old = heartbeat_reporting(&s.app, "stick-b", TOKEN_B, 1, (false, false, false), none).await;
    assert_eq!(old, []);
    assert_eq!(
        firewall_of(&s, &admin, "stick-b").await["state"],
        "unsupported"
    );

    // The stick's own list, here one that blocks everything, wins over the contest's.
    let own = json!({ "stick": "stick-a", "set": [] });
    assert_eq!(change_sites(&s.app, &admin, own).await.0, StatusCode::OK);
    assert_eq!(
        walled(&s, 4, Some(&["a.org", "b.org"])).await,
        [replace(&[])]
    );
    let contest = json!({ "contest": "Spring", "set": ["c.org"] });
    assert_eq!(
        change_sites(&s.app, &admin, contest).await.0,
        StatusCode::OK
    );
    assert_eq!(walled(&s, 5, Some(&[])).await, [replace(&[])]);
    assert_eq!(
        firewall_of(&s, &admin, "stick-a").await["saved_for"],
        "stick"
    );

    // Removed: the contest's list again. The replaced command still open does not come back.
    let back = json!({ "stick": "stick-a", "reset": true });
    assert_eq!(change_sites(&s.app, &admin, back).await.0, StatusCode::OK);
    assert_eq!(walled(&s, 6, Some(&[])).await, [replace(&["c.org"])]);
    // And without the contest's, the profile's.
    let added = json!({ "contest": "Spring", "add": ["old.org"] });
    assert_eq!(change_sites(&s.app, &admin, added).await.0, StatusCode::OK);
    let back = json!({ "contest": "Spring", "reset": true });
    assert_eq!(change_sites(&s.app, &admin, back).await.0, StatusCode::OK);
    // The stick reports no added sites, which is what it should hold now that `old.org` is gone.
    assert_eq!(
        walled(&s, 7, Some(&["c.org"])).await,
        [Action::ResetAllowedSites]
    );
    assert_eq!(walled(&s, 8, None).await, [Action::ResetAllowedSites]);
    assert_eq!(firewall_of(&s, &admin, "stick-a").await.get("state"), None);

    let request = Request::get("/api/v1/orgs/default/allowed-sites")
        .header("cookie", &admin)
        .body(Body::empty())
        .expect("request");
    let lists = call(&s.app, request).await.1;
    for kind in ["contests", "sticks", "contest_firewalls", "stick_firewalls"] {
        assert_eq!(lists[kind], json!({}), "{kind}");
    }
    let log = activity(&s.app, &admin, "GET").await.1.to_string();
    assert!(
        log.contains(
            "set the firewall of the contest Spring to 1 site, added c.org, removed a.org, b.org"
        ),
        "{log}"
    );
    let manual = json!({ "action": { "type": "reset_allowed_sites" } });
    assert_eq!(
        send(&s.app, &admin, "stick-a", &manual).await.0,
        StatusCode::BAD_REQUEST
    );
    let profile = |cookie: &str| {
        Request::get("/api/v1/orgs/default/allowed-sites?profile_of=Spring")
            .header("cookie", cookie)
            .body(Body::empty())
            .expect("request")
    };
    assert_eq!(
        call(&s.app, profile(&viewer)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&s.app, profile(&admin)).await.1,
        json!({ "profile": null })
    );
    let body = json!({ "name": "Lab", "settings": { "allowed_domains": ["A.org", ".b.org"] } });
    let request = Request::put("/api/v1/profiles/p-1")
        .header("cookie", &admin)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (status, answer) = call(&s.app, request).await;
    assert!(status.is_success(), "{status} {answer}");
    let request = Request::put("/api/v1/orgs/default/contests/Spring")
        .header("cookie", &admin)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"default_profile_id":"p-1","rounds":[]}"#))
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::NO_CONTENT);
    // As a stick enforces them: every settings entry with its subdomains.
    assert_eq!(
        call(&s.app, profile(&admin)).await.1,
        json!({ "profile": { "name": "Lab", "sites": ["*.a.org", "*.b.org"] } })
    );
}

#[tokio::test]
async fn a_reset_waits_until_the_stick_dropped_the_added_sites_it_should_not_have() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    make_contest(&s.app, &admin, "PUT").await;
    let whole = json!({ "stick": "stick-a", "set": ["a.org"] });
    assert_eq!(change_sites(&s.app, &admin, whole).await.0, StatusCode::OK);
    let back = json!({ "stick": "stick-a", "reset": true });
    assert_eq!(change_sites(&s.app, &admin, back).await.0, StatusCode::OK);
    let report = |seq, added: &[&str]| {
        let hash = |list: &[&str]| ck_protocol::allowed_sites_sha256(&names(list));
        let firewall = Firewall {
            allowed: None,
            replaced_sha256: Some(hash(&["a.org"])),
        };
        let added = Some(hash(added));
        heartbeat_walling(
            &s.app,
            "stick-a",
            TOKEN_A,
            seq,
            (false, false, false),
            added,
            Some(firewall),
        )
    };
    let actions = |commands: Vec<SignedCommand>| -> Vec<Action> {
        commands.into_iter().map(|c| c.command.action).collect()
    };
    // It still holds a site the Hub no longer lists: that is taken away first.
    assert_eq!(
        actions(report(1, &["old.org"]).await),
        [Action::SetAllowedSites { sites: Vec::new() }]
    );
    assert!(actions(report(2, &[]).await).contains(&Action::ResetAllowedSites));
    let more = json!({ "stick": "stick-a", "add": ["new.org"] });
    assert_eq!(change_sites(&s.app, &admin, more).await.0, StatusCode::OK);
    let held = actions(report(3, &[]).await);
    assert!(!held.contains(&Action::ResetAllowedSites), "{held:?}");
    assert!(actions(report(4, &["new.org"]).await).contains(&Action::ResetAllowedSites));
    // A report without the added list's hash takes no whole list at all.
    let firewall = Firewall {
        allowed: None,
        replaced_sha256: None,
    };
    heartbeat_walling(
        &s.app,
        "stick-a",
        TOKEN_A,
        5,
        (false, false, false),
        None,
        Some(firewall),
    )
    .await;
    assert_eq!(
        firewall_of(&s, &admin, "stick-a").await["state"],
        "unsupported"
    );
}

#[tokio::test]
async fn a_reported_firewall_larger_than_a_stick_may_send_is_not_shown() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let many = |n| (0..n).map(|i| format!("a{i}.org")).collect::<Vec<_>>();
    let long = |n| vec!["a".repeat(n)];
    let limit = ck_protocol::MAX_ALLOWED_SITES;
    let length = ck_protocol::MAX_ALLOWED_SITE_LENGTH;
    for (seq, list, shown) in [
        (1, many(limit), true),
        (2, many(limit + 1), false),
        (3, long(length), true),
        (4, long(length + 1), false),
    ] {
        let firewall = Firewall {
            allowed: Some(list.clone()),
            replaced_sha256: None,
        };
        heartbeat_walling(
            &s.app,
            "stick-a",
            TOKEN_A,
            seq,
            (false, false, false),
            Some(ck_protocol::allowed_sites_sha256(&[])),
            Some(firewall),
        )
        .await;
        let view = firewall_of(&s, &admin, "stick-a").await;
        let expected = if shown { json!(list) } else { Value::Null };
        assert_eq!(view["reported"], expected, "report {seq}");
    }
}

/// A heartbeat of stick-a with this `seq` that lists `capabilities` and reports `queue`.
fn reporting(seq: u64, capabilities: &[&str], queue: Option<QueueState>) -> Heartbeat {
    let mut heartbeat: Heartbeat = serde_json::from_value(json!({
        "stick_id": "stick-a", "boot_id": "boot-1", "seq": seq, "sent_at": "2026-11-12T10:00:00Z",
        "uptime_s": 45, "hostname": "team-1", "image_version": "ck-os development",
        "config_sha256": "0".repeat(64), "team": "Team", "site": "Lab 1",
        "recording": { "mode": "low", "state": "recording" },
    }))
    .expect("heartbeat");
    heartbeat.capabilities = capabilities.iter().map(|&c| c.to_owned()).collect();
    heartbeat.queue = queue;
    heartbeat
}

#[tokio::test]
async fn a_capability_action_reaches_only_a_stick_that_lists_it() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let test = json!({ "action": { "type": "self_test" } });
    let (status, answer) = send(&s.app, &admin, "stick-a", &test).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    // Another capability does not stand in for this one.
    post_heartbeat(&s.app, TOKEN_A, &reporting(1, &["pause", "resend"], None)).await;
    let (status, answer) = send(&s.app, &admin, "stick-a", &test).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");

    // Sent while the stick listed it, then the stick went back to an agent without it.
    post_heartbeat(&s.app, TOKEN_A, &reporting(2, &["self_test"], None)).await;
    let (status, answer) = send(&s.app, &admin, "stick-a", &test).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let (status, reply) = post_heartbeat(&s.app, TOKEN_A, &reporting(3, &[], None)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply["commands"].as_array().map_or(0, Vec::len),
        0,
        "{reply}"
    );

    post_heartbeat(&s.app, TOKEN_A, &reporting(4, &["self_test"], None)).await;
    send(&s.app, &admin, "stick-a", &test).await;
    let (_, reply) = post_heartbeat(&s.app, TOKEN_A, &reporting(5, &["self_test"], None)).await;
    let commands: Vec<SignedCommand> =
        serde_json::from_value(reply["commands"].clone()).expect("commands");
    assert!(matches!(commands.as_slice(), [one] if one.command.action == Action::SelfTest));
}

#[tokio::test]
async fn a_capability_list_past_the_limits_is_refused() {
    let Some(s) = setup() else { return };
    let many: Vec<String> = (0..33).map(|n| format!("cap_{n}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    for (seq, list) in [(1, many.as_slice()), (2, &["Self-Test"][..])] {
        let (status, _) = post_heartbeat(&s.app, TOKEN_A, &reporting(seq, list, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{list:?}");
    }
    let mut window = reporting(3, &[], None);
    window.contest_window_sha256 = Some("not a hash".to_owned());
    let (status, _) = post_heartbeat(&s.app, TOKEN_A, &window).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A name the Hub does not know is fine: a newer stick may send it.
    let (status, _) = post_heartbeat(&s.app, TOKEN_A, &reporting(4, &["from_later"], None)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_queue_state_is_shown_with_the_last_heartbeat() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let queue = QueueState {
        pending: 12,
        oldest_pending_seq: Some(40),
        disk_free_mb: 900,
        recordings_pending: 2,
        full_since: None,
    };
    post_heartbeat(&s.app, TOKEN_A, &reporting(1, &[], Some(queue))).await;
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (status, list) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let stick = |id: &str| {
        list.as_array()
            .expect("sticks")
            .iter()
            .find(|stick| stick["stick_id"] == id)
            .expect("stick")
            .clone()
    };
    assert_eq!(
        stick("stick-a")["last"]["queue"],
        json!({ "pending": 12, "oldest_pending_seq": 40, "disk_free_mb": 900, "recordings_pending": 2 })
    );
}

#[tokio::test]
async fn the_new_event_kinds_are_checked_before_they_are_kept() {
    let Some(s) = setup() else { return };
    let sha = "a".repeat(64);
    let protection =
        json!({ "secure_boot": true, "verity": true, "signed_uki": true, "boot_mode": "uefi" });
    let boot = |fingerprint: &str| json!({ "image_version": "1.2.0", "protection": protection, "fingerprint_sha256": fingerprint, "clean_shutdown": true });
    let check = |name: &str| json!({ "trigger": "boot", "checks": [{ "name": name, "ok": true, "duration_ms": 3 }] });
    let fallback = |state: &str, reason: &str| json!({ "state": state, "at": "2026-11-12T10:00:00Z", "reason": reason });
    let gap = |from: u64, to: u64| json!({ "from_seq": from, "to_seq": to, "cause": "full" });
    let refused = [
        (EventKind::Boot, boot("not-a-hash")),
        (EventKind::Boot, json!({})),
        (EventKind::SelfTest, check("Lang CPP")),
        (
            EventKind::SelfTest,
            json!({ "trigger": "boot", "checks": vec![json!({ "name": "a", "ok": true, "duration_ms": 1 }); 65] }),
        ),
        (EventKind::Fallback, fallback("opened", "hub_back")),
        (EventKind::QueueGap, gap(0, 3)),
        (EventKind::QueueGap, gap(5, 4)),
        (EventKind::Pause, json!({ "state": "started" })),
        (
            EventKind::Evidence,
            json!({ "sha256": sha, "size": u64::MAX, "kind": "log" }),
        ),
    ];
    for (kind, payload) in refused {
        let sent = stick_event(&s.app, "stick-a", TOKEN_A, kind, payload.clone()).await;
        assert_eq!(sent, StatusCode::BAD_REQUEST, "{kind:?} {payload}");
    }
    let kept = [
        (EventKind::Boot, boot(&sha)),
        (EventKind::SelfTest, check("lang.cpp")),
        (EventKind::Fallback, fallback("closed", "contest_over")),
        (EventKind::QueueGap, gap(4, 4)),
        (EventKind::Pause, json!({ "state": "ended" })),
        (
            EventKind::Evidence,
            json!({ "sha256": sha, "size": 10, "kind": "log" }),
        ),
    ];
    for (kind, payload) in kept {
        // Each one first of a boot of its own, so it is not a repeat of the one before.
        let boot = format!("boot-{kind:?}");
        let sent = stick_event_in(&s.app, &boot, "stick-a", TOKEN_A, kind, payload.clone()).await;
        assert_eq!(sent, StatusCode::OK, "{kind:?} {payload}");
    }
}

async fn stick_view(app: &Router, cookie: &str, id: &str) -> Value {
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, list) = call(app, request).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    list.as_array()
        .expect("sticks")
        .iter()
        .find(|stick| stick["stick_id"] == id)
        .expect("stick")
        .clone()
}

#[tokio::test]
async fn the_protection_a_stick_reports_at_boot_is_shown_for_that_boot_only() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let sha = "b".repeat(64);
    let boot = |secure_boot: bool, verity: bool, signed_uki: bool, mode: &str| {
        json!({
            "image_version": "1.2.0", "fingerprint_sha256": sha, "clean_shutdown": true,
            "protection": { "secure_boot": secure_boot, "verity": verity, "signed_uki": signed_uki, "boot_mode": mode },
        })
    };
    let on_boot = |name: &str| {
        let mut heartbeat = reporting(1, &[], None);
        heartbeat.boot_id = name.to_owned();
        heartbeat
    };

    // Nothing reported yet: no level is made up.
    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-p1")).await;
    assert!(stick_view(&s.app, &viewer, "stick-a").await["protection"].is_null());

    let cases = [
        ("boot-p1", boot(true, true, true, "uefi"), "full"),
        ("boot-p2", boot(true, false, true, "uefi"), "partial"),
        ("boot-p3", boot(false, false, false, "bios"), "none"),
        // Every flag set, but not booted by UEFI: not full.
        ("boot-p4", boot(true, true, true, "bios"), "partial"),
    ];
    for (name, payload, level) in cases {
        let sent = stick_event_in(&s.app, name, "stick-a", TOKEN_A, EventKind::Boot, payload).await;
        assert_eq!(sent, StatusCode::OK, "{name}");
        post_heartbeat(&s.app, TOKEN_A, &on_boot(name)).await;
        let view = stick_view(&s.app, &viewer, "stick-a").await;
        assert_eq!(view["protection"]["level"], level, "{name}");
        assert_eq!(view["protection"]["fingerprint_sha256"], sha, "{name}");
    }

    // A new boot that has not sent its Boot event yet shows nothing, not the last boot's level.
    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-p5")).await;
    assert!(stick_view(&s.app, &viewer, "stick-a").await["protection"].is_null());
}

#[tokio::test]
async fn the_latest_self_test_is_shown_and_the_button_needs_the_capability() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let admin = cookie(&s.app, "admin@example.org").await;
    let test = json!({ "action": { "type": "self_test" } });
    let on_boot = |name: &str, seq: u64, capabilities: &[&str]| {
        let mut heartbeat = reporting(seq, capabilities, None);
        heartbeat.boot_id = name.to_owned();
        heartbeat
    };

    // Without the capability the button is not offered and the command is refused.
    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-t1", 1, &[])).await;
    let view = stick_view(&s.app, &viewer, "stick-a").await;
    assert_eq!(view["last"]["capabilities"], json!([]));
    assert!(view["self_test"].is_null());
    assert_eq!(
        send(&s.app, &admin, "stick-a", &test).await.0,
        StatusCode::BAD_REQUEST
    );

    // With it: offered, an admin may send it and a viewer may not.
    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-t1", 2, &["self_test"])).await;
    assert_eq!(
        stick_view(&s.app, &viewer, "stick-a").await["last"]["capabilities"],
        json!(["self_test"])
    );
    assert_eq!(
        send(&s.app, &viewer, "stick-a", &test).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&s.app, &admin, "stick-a", &test).await.0,
        StatusCode::CREATED
    );

    let report = |ok: bool| {
        json!({ "trigger": "command", "checks": [
        { "name": "lang.cpp", "ok": true, "duration_ms": 3 },
        { "name": "proxy.judge", "ok": ok, "detail": "no answer", "duration_ms": 9 },
    ] })
    };
    let sent = stick_event_in(
        &s.app,
        "boot-t1",
        "stick-a",
        TOKEN_A,
        EventKind::SelfTest,
        report(false),
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    let shown = stick_view(&s.app, &viewer, "stick-a").await["self_test"].clone();
    assert_eq!(shown["status"], "red");
    assert_eq!(
        shown["failing"],
        json!([{ "name": "proxy.judge", "detail": "no answer" }])
    );
    assert_eq!(shown["this_boot"], true);

    // A new boot that has not tested yet keeps showing the old failure, marked as old.
    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-t2", 1, &["self_test"])).await;
    let shown = stick_view(&s.app, &viewer, "stick-a").await["self_test"].clone();
    assert_eq!(
        (shown["status"].clone(), shown["this_boot"].clone()),
        (json!("red"), json!(false))
    );
    let sent = stick_event_in(
        &s.app,
        "boot-t2",
        "stick-a",
        TOKEN_A,
        EventKind::SelfTest,
        report(true),
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    assert_eq!(
        stick_view(&s.app, &viewer, "stick-a").await["self_test"]["status"],
        "green"
    );
}

#[tokio::test]
async fn a_fallback_window_is_a_warning_only_while_it_is_open() {
    let Some(s) = setup() else { return };
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let report = |state: &str, reason: &str, at: &str| json!({ "state": state, "at": at, "reason": reason, "ssid": "Lab" });
    let on_boot = |name: &str| {
        let mut heartbeat = reporting(1, &[], None);
        heartbeat.boot_id = name.to_owned();
        heartbeat
    };
    let warned = |view: &Value| {
        view["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("network fallback")))
    };

    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-f1")).await;
    assert_eq!(
        stick_view(&s.app, &viewer, "stick-a").await["fallback"],
        json!([])
    );

    let opened = report(
        "opened",
        "hub_and_judges_unreachable",
        "2026-11-12T10:00:00Z",
    );
    let sent = stick_event_in(
        &s.app,
        "boot-f1",
        "stick-a",
        TOKEN_A,
        EventKind::Fallback,
        opened,
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    let view = stick_view(&s.app, &viewer, "stick-a").await;
    assert_eq!(view["fallback"][0]["state"], "open");
    assert_eq!(view["fallback"][0]["ssid"], "Lab");
    assert!(warned(&view), "{view}");

    // The stick went down with it open: the end is unknown, and nobody is warned about the past.
    post_heartbeat(&s.app, TOKEN_A, &on_boot("boot-f2")).await;
    let view = stick_view(&s.app, &viewer, "stick-a").await;
    assert_eq!(view["fallback"][0]["state"], "lost");
    assert!(!warned(&view), "{view}");

    // A close from a later boot does not end a window it did not open.
    let closed = report("closed", "hub_back", "2026-11-12T10:30:00Z");
    let sent = stick_event_in(
        &s.app,
        "boot-f2",
        "stick-a",
        TOKEN_A,
        EventKind::Fallback,
        closed,
    )
    .await;
    assert_eq!(sent, StatusCode::OK);
    let view = stick_view(&s.app, &viewer, "stick-a").await;
    assert_eq!(view["fallback"][0]["state"], "lost");
    assert!(!warned(&view), "{view}");
}

async fn note_call(
    app: &Router,
    cookie: &str,
    org: &str,
    stick: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let path = format!("/api/v1/orgs/{org}/sticks/{stick}/notes");
    let request = match body {
        Some(body) => Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => Request::get(path).body(Body::empty()),
    }
    .map(|mut request| {
        request
            .headers_mut()
            .insert("cookie", cookie.parse().expect("cookie"));
        request
    })
    .expect("request");
    call(app, request).await
}

#[tokio::test]
async fn organizer_notes_are_kept_for_admins_and_bad_text_is_refused() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let note = |text: &str, send: bool| json!({ "text": text, "send_to_stick": send });

    // Kept without being sent: any stick of the organization, even one that never reported.
    let (status, saved) = note_call(
        &s.app,
        &admin,
        "default",
        "stick-a",
        Some(&note("late start", false)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    assert_eq!(saved["author"], "admin@example.org");
    assert!(saved["command_id"].is_null());

    // Refusals: a viewer, text the protocol refuses, an unknown stick.
    for (cookie, stick, body, want) in [
        (&viewer, "stick-a", note("x", false), StatusCode::FORBIDDEN),
        (&admin, "stick-a", note("", false), StatusCode::BAD_REQUEST),
        (
            &admin,
            "stick-a",
            note(&"x".repeat(501), false),
            StatusCode::BAD_REQUEST,
        ),
        (
            &admin,
            "stick-a",
            note("bell\u{7}", false),
            StatusCode::BAD_REQUEST,
        ),
        (
            &admin,
            "stick-a",
            note("   ", false),
            StatusCode::BAD_REQUEST,
        ),
        (&admin, "stick-zz", note("x", false), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            note_call(&s.app, cookie, "default", stick, Some(&body))
                .await
                .0,
            want
        );
    }
    assert_eq!(
        note_call(
            &s.app,
            &admin,
            "default",
            "stick-a",
            Some(&note(&"x".repeat(500), false))
        )
        .await
        .0,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn a_note_goes_to_the_stick_only_with_the_capability_and_is_listed_for_admins() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let note = |text: &str, send: bool| json!({ "text": text, "send_to_stick": send });
    let (status, _) = note_call(
        &s.app,
        &admin,
        "default",
        "stick-a",
        Some(&note("late start", false)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    // Sending needs the capability, and a refusal leaves no note.
    let (status, _) = note_call(
        &s.app,
        &admin,
        "default",
        "stick-a",
        Some(&note("send me", true)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    *s.now.lock().expect("clock") += Duration::seconds(1);
    post_heartbeat(&s.app, TOKEN_A, &reporting(1, &["evidence"], None)).await;
    let (status, sent) = note_call(
        &s.app,
        &admin,
        "default",
        "stick-a",
        Some(&note("send me", true)),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    let queued = history(&s.app, &admin, "stick-a").await;
    assert_eq!(
        queued[0]["action"],
        json!({ "type": "note", "text": "send me" })
    );
    assert_eq!(queued[0]["id"], sent["command_id"]);

    // Listed newest first, to admins only; the text is not in the activity log.
    let (status, list) = note_call(&s.app, &admin, "default", "stick-a", None).await;
    assert_eq!(status, StatusCode::OK);
    let texts: Vec<&str> = list
        .as_array()
        .expect("list")
        .iter()
        .map(|n| n["text"].as_str().expect("text"))
        .collect();
    assert_eq!(texts.len(), 2);
    assert_eq!(texts[0], "send me");
    assert_eq!(texts[1], "late start");
    assert_eq!(
        note_call(&s.app, &viewer, "default", "stick-a", None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        note_call(&s.app, &admin, "default", "stick-b", None)
            .await
            .1,
        json!([])
    );
    let (_, log) = activity(&s.app, &admin, "GET").await;
    assert!(!log.to_string().contains("late start"));

    // Another organization sees nothing of it, and cannot write to the stick.
    s.hub
        .create_user("other@example.org", PASSWORD)
        .expect("user");
    s.hub
        .create_organization("other", "Other", "other@example.org")
        .expect("org");
    let other = cookie(&s.app, "other@example.org").await;
    assert_eq!(
        note_call(&s.app, &other, "other", "stick-a", None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        note_call(&s.app, &other, "other", "stick-a", Some(&note("x", false)))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_note_whose_write_fails_is_not_sent_and_not_answered_with_success() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    post_heartbeat(&s.app, TOKEN_A, &reporting(1, &["evidence"], None)).await;
    s.store
        .hooks
        .fail_note_writes
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let body = json!({ "text": "lost", "send_to_stick": true });
    let (status, _) = note_call(&s.app, &admin, "default", "stick-a", Some(&body)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Nothing reached the stick, so a retry cannot send the note twice.
    assert_eq!(history(&s.app, &admin, "stick-a").await, json!([]));
    s.store
        .hooks
        .fail_note_writes
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let (status, list) = note_call(&s.app, &admin, "default", "stick-a", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn a_contest_note_is_kept_for_admins_listed_and_not_sent_to_a_stick() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let org = s
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("org")
        .id;
    s.store
        .put_contest(
            &org,
            &ck_hub::Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: vec![],
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("contest");
    let call = |cookie: &str, contest: &str, body: Option<Value>| {
        let path = format!("/api/v1/orgs/default/contests/{contest}/notes");
        let mut request = match body {
            Some(body) => Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => Request::get(path).body(Body::empty()),
        }
        .expect("request");
        request
            .headers_mut()
            .insert("cookie", cookie.parse().expect("cookie"));
        call(&s.app, request)
    };
    let (status, saved) = call(&admin, "Spring", Some(json!({"text": "room changed"}))).await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    assert!(saved["command_id"].is_null());
    for (cookie, contest, body, want) in [
        (
            &viewer,
            "Spring",
            Some(json!({"text": "x"})),
            StatusCode::FORBIDDEN,
        ),
        (
            &admin,
            "Spring",
            Some(json!({"text": " "})),
            StatusCode::BAD_REQUEST,
        ),
        (
            &admin,
            "Nope",
            Some(json!({"text": "x"})),
            StatusCode::NOT_FOUND,
        ),
        (&admin, "Nope", None, StatusCode::NOT_FOUND),
        (&viewer, "Spring", None, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(call(cookie, contest, body).await.0, want);
    }
    let (status, list) = call(&admin, "Spring", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().expect("list").len(), 1);
    // A stick's notes do not list it.
    let (_, sticks) = note_call(&s.app, &admin, "default", "stick-a", None).await;
    assert_eq!(sticks.as_array().expect("list").len(), 0);
    assert!(s.hub.delete_contest(&org, "Spring").expect("delete"));
    assert_eq!(
        s.store
            .contest_notes_of(&org, "Spring", 10)
            .expect("notes")
            .len(),
        0
    );
}

#[tokio::test]
async fn a_pause_goes_through_its_own_route_and_not_the_command_one() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    for action in [
        json!({ "type": "pause", "minutes": 5 }),
        json!({ "type": "resume" }),
    ] {
        let (status, body) = send(&s.app, &admin, "stick-a", &json!({ "action": action })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let request = Request::post("/api/v1/orgs/default/sticks/stick-a/pause")
        .header("cookie", &admin)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "minutes": 5, "reason": "break" }).to_string(),
        ))
        .expect("request");
    let (status, body) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["stick_id"], "stick-a");
}

/// Every line a batch writes, and every command it queues, carries one batch id and the size.
#[tokio::test]
async fn a_batch_is_logged_per_stick_under_one_id_and_a_refused_send_is_logged_too() {
    let Some(s) = setup() else { return };
    let admin = cookie(&s.app, "admin@example.org").await;
    heartbeat_caps(&s.app, "stick-a", TOKEN_A, 1, (false, false, true)).await;
    heartbeat_caps(&s.app, "stick-b", TOKEN_B, 1, (false, false, false)).await;
    let (status, batch) = post_batch(
        &s.app,
        &admin,
        &json!({ "contest": "Spring", "actions": [{ "type": "start_recording" }] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    let id = batch["batch"].as_str().expect("a batch id").to_owned();
    let (_, log) = activity(&s.app, &admin, "GET").await;
    let ours: Vec<&Value> = log
        .as_array()
        .expect("list")
        .iter()
        .filter(|e| e["batch"] == id.as_str())
        .collect();
    // The summary and one line for each of the two sticks.
    assert_eq!(ours.len(), 3, "{log}");
    assert!(ours.iter().all(|e| e["batch_size"] == 2));
    assert!(
        ours.iter()
            .any(|e| e["stick_id"] == "stick-a" && e["result"] == "queued")
    );
    assert!(
        ours.iter()
            .any(|e| e["stick_id"] == "stick-b" && e["result"] == "skipped")
    );
    let queued = history(&s.app, &admin, "stick-a").await;
    assert_eq!(
        (
            queued[0]["batch"].as_str(),
            queued[0]["batch_size"].as_u64()
        ),
        (Some(id.as_str()), Some(2))
    );

    // The result of the stick comes back under the same id.
    let command = queued[0]["id"].as_str().expect("id").to_owned();
    heartbeat_caps(&s.app, "stick-a", TOKEN_A, 2, (false, false, true)).await;
    assert_eq!(
        ack(&s.app, "stick-a", TOKEN_A, &command, "ok").await,
        StatusCode::OK
    );
    let (_, log) = activity(&s.app, &admin, "GET").await;
    assert!(
        log.as_array()
            .expect("list")
            .iter()
            .any(|e| e["batch"] == id.as_str() && e["result"] == "done")
    );

    // One stick is not a batch, and a send the Hub refuses is still an entry.
    let (status, _) = send(
        &s.app,
        &admin,
        "stick-b",
        &json!({ "action": { "type": "start_recording" } }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, log) = activity(&s.app, &admin, "GET").await;
    let refused = log
        .as_array()
        .expect("list")
        .iter()
        .find(|e| e["result"] == "failed")
        .expect("a line");
    assert!(
        refused.get("batch").is_none() && refused["stick_id"] == "stick-b",
        "{refused}"
    );
}
