use std::fs;
use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{
    Download, Hub, Image, Judge, MAX_EVENTS_PER_BOOT, MAX_EVENTS_PER_STICK, ONLINE_WINDOW_SECONDS,
    PasswordCost, Registry, Role, StaticImages, Store, router,
};
use ck_protocol::{
    Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus, RecordingMode,
    SIGNATURE_HEADER, STICK_HEADER, StickId, Token,
};
use http_body_util::BodyExt;
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const TOKEN_A: &str = "token-of-stick-a";
const TOKEN_B: &str = "token-of-stick-b";
const ORGANIZER_PASSWORD: &str = "correct horse battery";

struct Setup {
    dir: TempDir,
    hub: Arc<Hub>,
    app: Router,
    now: Arc<Mutex<OffsetDateTime>>,
    store: Arc<TestCosmos>,
}

fn registry_json(sticks: &[(&str, &str, &str, u32)]) -> String {
    let entries: Vec<String> = sticks
        .iter()
        .map(|(id, token, team, number)| {
            format!(
                r#"{{"stick_id":"{id}","token":"{token}","team":"{team}","site":"Lab 1",
                   "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00",
                   "machine_number":{number}}}"#
            )
        })
        .collect();
    format!(r#"{{"sticks":[{}]}}"#, entries.join(","))
}

fn setup() -> Option<Setup> {
    setup_with(None)
}

fn setup_with(judge: Option<Arc<dyn Judge>>) -> Option<Setup> {
    build(judge, false)
}

fn build(judge: Option<Arc<dyn Judge>>, with_images: bool) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    fs::write(
        dir.path().join("registry.json"),
        registry_json(&[
            ("stick-a", TOKEN_A, "Team A", 1),
            ("stick-b", TOKEN_B, "Team B", 2),
        ]),
    )
    .expect("registry");
    let registry = Registry::open(dir.path().join("registry.json")).expect("open");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.path().join("hub.log"))
        .expect("log");
    let now = Arc::new(Mutex::new(
        "2026-11-12T10:00:00Z"
            .parse::<ck_protocol::Timestamp>()
            .expect("time")
            .as_offset_date_time(),
    ));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    // Hashing is made cheap here: the tests log in many times.
    let hub =
        Hub::new(registry, store.clone(), Some(log), clock).with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        });
    hub.create_user("owner@example.org", ORGANIZER_PASSWORD)
        .expect("an owner");
    hub.create_user("organizer@example.org", ORGANIZER_PASSWORD)
        .expect("an organizer");
    hub.create_organization("default", "Default", "owner@example.org")
        .expect("an organization");
    hub.add_member("default", "organizer@example.org", Role::Viewer)
        .expect("a viewer");
    let hub = match judge {
        Some(judge) => hub.with_judge(judge),
        None => hub,
    };
    let hub = if with_images {
        let download =
            Download::new("ckdlabc12", "downloads", "a2V5LWZvci10ZXN0cw==").expect("valid");
        hub.with_download(download)
            .with_images(Arc::new(StaticImages(vec![
                Image {
                    id: "keeper-os-0.3.0".to_owned(),
                    name: "Keeper OS".to_owned(),
                    version: "0.3.0".to_owned(),
                    filename: Some("keeper-os-public-0.3.0.img.zst".to_owned()),
                    blob: "images/keeper-os-0.3.0.img.zst".to_owned(),
                    size: 1_500_000_000,
                    sha256: "a".repeat(64),
                    family: "ubuntu".to_owned(),
                    profile: "generic".to_owned(),
                    source_offer: Some("images/keeper-os-0.3.0.SOURCE-OFFER.txt".to_owned()),
                },
                Image {
                    id: "keeper-os-0.2.0".to_owned(),
                    name: "Keeper OS".to_owned(),
                    version: "0.2.0".to_owned(),
                    filename: None,
                    blob: "images/archive/private-legacy.img.zst".to_owned(),
                    size: 1_400_000_000,
                    sha256: "b".repeat(64),
                    family: "ubuntu".to_owned(),
                    profile: "generic".to_owned(),
                    source_offer: None,
                },
            ])))
    } else {
        hub
    };
    let hub = Arc::new(hub);
    let app = router(Arc::clone(&hub));
    Some(Setup {
        dir,
        hub,
        app,
        now,
        store,
    })
}

fn heartbeat_body(stick: &str, boot: &str, seq: u64) -> Vec<u8> {
    let heartbeat = Heartbeat {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: boot.to_owned(),
        seq,
        sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
        uptime_s: 45 + seq,
        hostname: "team-a-1".to_owned(),
        image_version: "ck-os-base development".to_owned(),
        config_sha256: "0".repeat(64),
        team: "Team A".to_owned(),
        site: "Lab 1".to_owned(),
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
        battery: None,
    };
    serde_json::to_vec(&heartbeat).expect("json")
}

fn sign(token: &str, body: &[u8]) -> String {
    ck_crypto::sign(&Token::new(token), body)
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn send(
    app: &Router,
    stick: Option<&str>,
    signature: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, String) {
    let mut request = Request::post("/api/v1/heartbeat");
    if let Some(stick) = stick {
        request = request.header(STICK_HEADER, stick);
    }
    if let Some(signature) = signature {
        request = request.header(SIGNATURE_HEADER, signature);
    }
    call(app, request.body(Body::from(body)).expect("request")).await
}

/// A correctly signed heartbeat from stick A.
async fn heartbeat(app: &Router, boot: &str, seq: u64) -> (StatusCode, String) {
    let body = heartbeat_body("stick-a", boot, seq);
    let signature = sign(TOKEN_A, &body);
    send(app, Some("stick-a"), Some(&signature), body).await
}

/// Logs in as the organizer and returns the cookie to send back.
async fn organizer_cookie(app: &Router) -> String {
    user_cookie(app, "organizer@example.org").await
}

async fn user_cookie(app: &Router, email: &str) -> String {
    let request = Request::post("/api/v1/login")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({ "email": email, "password": ORGANIZER_PASSWORD }).to_string(),
        ))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let set = response.headers()["set-cookie"]
        .to_str()
        .expect("text")
        .to_owned();
    set.split(';').next().expect("cookie").to_owned()
}

#[tokio::test]
async fn incident_edits_require_an_admin_session_from_the_same_origin() {
    let Some(setup) = setup() else { return };
    let viewer = organizer_cookie(&setup.app).await;
    let owner = user_cookie(&setup.app, "owner@example.org").await;
    let edit = |cookie: &str, origin| {
        Request::put("/api/v1/orgs/default/status/incidents")
            .header("host", "hub.example.org")
            .header("origin", origin)
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::empty())
            .expect("request")
    };
    assert_eq!(
        call(&setup.app, edit(&viewer, "https://hub.example.org"))
            .await
            .0,
        StatusCode::FORBIDDEN,
    );
    assert_eq!(
        call(&setup.app, edit(&owner, "https://other.example.org"))
            .await
            .0,
        StatusCode::FORBIDDEN,
    );
    assert_eq!(
        call(&setup.app, edit(&owner, "https://hub.example.org"))
            .await
            .0,
        StatusCode::NO_CONTENT,
    );
}

async fn list(app: &Router) -> serde_json::Value {
    let cookie = organizer_cookie(app).await;
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(app, request).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_str(&text).expect("json")
}

#[tokio::test]
async fn a_signed_heartbeat_is_accepted_and_shows_in_the_list() {
    let Some(setup) = setup() else { return };
    let (status, body) = heartbeat(&setup.app, "boot-1", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let sticks = list(&setup.app).await;
    let a = &sticks[0];
    assert_eq!(a["stick_id"], "stick-a");
    assert_eq!(a["team"], "Team A");
    assert_eq!(a["machine_number"], 1);
    assert_eq!(a["online"], true);
    assert_eq!(a["last"]["seq"], 1);
    assert_eq!(a["last"]["hostname"], "team-a-1");
    assert_eq!(a["last"]["recorder"], "recording");
    assert_eq!(a["last"]["heartbeats"], 1);

    // The other stick is known to the admin but has said nothing yet.
    assert_eq!(sticks[1]["stick_id"], "stick-b");
    assert_eq!(sticks[1]["online"], false);
    assert!(sticks[1]["last"].is_null());
}

#[tokio::test]
async fn unsigned_forged_tampered_and_unknown_messages_are_refused() {
    let Some(setup) = setup() else { return };
    let body = heartbeat_body("stick-a", "boot-1", 1);
    let good = sign(TOKEN_A, &body);

    let (status, _) = send(&setup.app, Some("stick-a"), None, body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no signature header");
    let (status, _) = send(&setup.app, None, Some(&good), body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no stick header");

    let (status, _) = send(
        &setup.app,
        Some("stick-a"),
        Some(&sign("wrong", &body)),
        body.clone(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "signed with another secret"
    );
    let (status, _) = send(&setup.app, Some("stick-a"), Some("not-hex"), body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "malformed signature");

    let mut tampered = body.clone();
    tampered.extend_from_slice(b" ");
    let (status, _) = send(&setup.app, Some("stick-a"), Some(&good), tampered).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body changed after signing"
    );

    let (status, message) = send(&setup.app, Some("stick-zzz"), Some(&good), body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unknown stick");
    let (_, known) = send(&setup.app, Some("stick-a"), Some("bad"), body).await;
    assert_eq!(
        message, known,
        "an unknown stick and a bad signature look the same"
    );

    assert!(
        list(&setup.app).await[0]["last"].is_null(),
        "nothing was stored"
    );
}

#[tokio::test]
async fn a_message_must_be_for_the_stick_that_signed_it_and_must_be_a_heartbeat() {
    let Some(setup) = setup() else { return };
    // Stick B signs a heartbeat that says it is from stick A.
    let body = heartbeat_body("stick-a", "boot-1", 1);
    let (status, why) = send(
        &setup.app,
        Some("stick-b"),
        Some(&sign(TOKEN_B, &body)),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(why.contains("another stick"), "{why}");

    let garbage = b"{\"hello\": true}".to_vec();
    let (status, _) = send(
        &setup.app,
        Some("stick-a"),
        Some(&sign(TOKEN_A, &garbage)),
        garbage,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_heartbeat_that_is_not_newer_is_refused_until_the_stick_boots_again() {
    let Some(setup) = setup() else { return };
    assert_eq!(heartbeat(&setup.app, "boot-1", 1).await.0, StatusCode::OK);
    assert_eq!(heartbeat(&setup.app, "boot-1", 2).await.0, StatusCode::OK);
    assert_eq!(
        heartbeat(&setup.app, "boot-1", 5).await.0,
        StatusCode::OK,
        "a gap is allowed"
    );

    let (status, why) = heartbeat(&setup.app, "boot-1", 5).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(why.contains("not newer"), "{why}");
    assert_eq!(
        heartbeat(&setup.app, "boot-1", 3).await.0,
        StatusCode::CONFLICT,
        "out of order"
    );

    // After a reboot the sequence starts again at 1.
    assert_eq!(heartbeat(&setup.app, "boot-2", 1).await.0, StatusCode::OK);
    let sticks = list(&setup.app).await;
    assert_eq!(sticks[0]["last"]["boot_id"], "boot-2");
    assert_eq!(sticks[0]["last"]["heartbeats"], 4);
}

#[tokio::test]
async fn a_stick_that_goes_quiet_is_shown_offline() {
    let Some(setup) = setup() else { return };
    assert_eq!(heartbeat(&setup.app, "boot-1", 1).await.0, StatusCode::OK);
    *setup.now.lock().expect("clock") += Duration::seconds(ONLINE_WINDOW_SECONDS);
    let sticks = list(&setup.app).await;
    assert_eq!(sticks[0]["online"], true, "still inside the window");
    assert_eq!(sticks[0]["last"]["seconds_ago"], ONLINE_WINDOW_SECONDS);

    *setup.now.lock().expect("clock") += Duration::seconds(1);
    assert_eq!(list(&setup.app).await[0]["online"], false);
}

#[tokio::test]
async fn a_stick_the_admin_adds_later_is_known_without_restarting() {
    let Some(setup) = setup() else { return };
    let body = heartbeat_body("stick-c", "boot-1", 1);
    let signature = sign("token-of-stick-c", &body);
    let (status, _) = send(&setup.app, Some("stick-c"), Some(&signature), body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "not made yet");

    fs::write(
        setup.dir.path().join("registry.json"),
        registry_json(&[
            ("stick-a", TOKEN_A, "Team A", 1),
            ("stick-b", TOKEN_B, "Team B", 2),
            ("stick-c", "token-of-stick-c", "Team C", 3),
        ]),
    )
    .expect("registry");
    let (status, why) = send(&setup.app, Some("stick-c"), Some(&signature), body).await;
    assert_eq!(status, StatusCode::OK, "{why}");
    assert_eq!(list(&setup.app).await.as_array().expect("array").len(), 3);
}

#[tokio::test]
async fn a_registry_that_cannot_be_read_keeps_the_sticks_already_known() {
    let Some(setup) = setup() else { return };
    assert_eq!(heartbeat(&setup.app, "boot-1", 1).await.0, StatusCode::OK);
    // The admin tool is half way through writing the file.
    fs::write(setup.dir.path().join("registry.json"), "{ \"sticks\": [").expect("half file");
    assert_eq!(heartbeat(&setup.app, "boot-1", 2).await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_log_names_what_happened_and_never_holds_a_secret_or_signature() {
    let Some(setup) = setup() else { return };
    let body = heartbeat_body("stick-a", "boot-1", 1);
    let signature = sign(TOKEN_A, &body);
    send(&setup.app, Some("stick-a"), Some(&signature), body.clone()).await;
    send(&setup.app, Some("stick-a"), Some("bad-signature"), body).await;

    let log = fs::read_to_string(setup.dir.path().join("hub.log")).expect("log");
    let lines: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).expect("one json object per line"))
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["outcome"], "accepted");
    assert_eq!(lines[0]["stick"], "stick-a");
    assert_eq!(lines[0]["seq"], 1);
    assert_eq!(lines[1]["outcome"], "unknown stick or bad signature");
    for secret in [TOKEN_A, signature.as_str(), "bad-signature"] {
        assert!(!log.contains(secret), "the log holds {secret}");
    }
}

#[tokio::test]
async fn an_oversized_body_is_refused_before_it_is_read() {
    let Some(setup) = setup() else { return };
    let huge = vec![b'x'; 100 * 1024];
    let (status, _) = send(&setup.app, Some("stick-a"), Some("x"), huge).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn every_page_of_the_hub_is_served_at_its_own_address() {
    let Some(setup) = setup() else { return };
    for path in [
        "/",
        "/sticks",
        "/contests",
        "/profiles",
        "/setup",
        "/people",
        "/download/image",
        "/forge/connect",
        "/code",
    ] {
        let (status, html) = call(
            &setup.app,
            Request::get(path).body(Body::empty()).expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(html.contains("/assets/app.js"), "{path}");
    }
}

#[tokio::test]
async fn the_readiness_probe_answers_when_the_database_does() {
    let Some(setup) = setup() else { return };
    let (status, text) = call(
        &setup.app,
        Request::get("/healthz")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, "ok");
}

#[tokio::test]
async fn the_readiness_probe_says_503_when_the_database_does_not_answer() {
    let Some(setup) = setup() else { return };
    setup
        .store
        .hooks
        .fail_ping
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (status, text) = call(
        &setup.app,
        Request::get("/healthz")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(text, "the database does not answer");
    // Liveness is the page, which must not depend on the database.
    let (status, _) = call(
        &setup.app,
        Request::get("/").body(Body::empty()).expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_fonts_of_the_design_are_served_and_nothing_else_is() {
    let Some(setup) = setup() else { return };
    for (name, status) in [
        ("inter-latin.woff2", StatusCode::OK),
        ("jetbrains-mono-latin.woff2", StatusCode::OK),
        ("open-sans-latin.woff2", StatusCode::NOT_FOUND),
        ("..%2Fapp.css", StatusCode::NOT_FOUND),
    ] {
        let response = setup
            .app
            .clone()
            .oneshot(
                Request::get(format!("/assets/fonts/{name}"))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), status, "{name}");
    }
}

#[tokio::test]
async fn the_signed_in_frame_has_breadcrumb_groups_search_notifications_and_tiles() {
    let Some(setup) = setup() else { return };
    let response = setup
        .app
        .oneshot(Request::get("/").body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let html = String::from_utf8(bytes.to_vec()).expect("text");
    for part in [
        "id=\"crumbs\"",
        "rail-group",
        "id=\"gsearch\"",
        "id=\"notif-btn\"",
        "id=\"stick-tiles\"",
        "id=\"board\"",
        "id=\"bulk\"",
        "id=\"help-menu\"",
        "id=\"acct-menu\"",
        "id=\"nav-scrim\"",
        "id=\"status-filter\"",
        "id=\"density\"",
        "id=\"page-next\"",
    ] {
        assert!(html.contains(part), "the page has {part}");
    }
}

#[tokio::test]
async fn the_page_is_served_and_needs_nothing_from_outside() {
    let Some(setup) = setup() else { return };
    let response = setup
        .app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).expect("request"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response.headers()["content-type"]
        .to_str()
        .expect("text")
        .to_owned();
    assert!(content_type.starts_with("text/html"), "{content_type}");
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let mut page = html.clone();
    for (path, kind) in [
        ("/assets/theme.js", "text/javascript"),
        ("/assets/app.js", "text/javascript"),
        ("/assets/app.css", "text/css"),
        ("/assets/ck.css", "text/css"),
    ] {
        assert!(html.contains(path), "the page loads {path}");
        let asset = setup
            .app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(asset.status(), StatusCode::OK, "{path}");
        let served = asset.headers()["content-type"].to_str().expect("text");
        assert!(served.starts_with(kind), "{path}: {served}");
        let body = asset.into_body().collect().await.expect("body").to_bytes();
        page.push_str(&String::from_utf8_lossy(&body));
    }
    assert!(
        !html.contains("<script>") && !html.contains("<style>") && !html.contains("style=\""),
        "no inline script or style: the policy refuses them"
    );
    assert!(
        page.contains("/api/v1/orgs/") && page.contains("/sticks"),
        "the page reads the stick list of an organization"
    );
    assert!(
        page.contains("/api/v1/register")
            && page.contains("/api/v1/verify-email")
            && page.contains("/api/v1/password-reset/confirm")
            && page.contains("location.hash"),
        "the page signs people up and handles the links in their mail"
    );
    assert!(
        page.contains("/api/v1/invitations/accept")
            && page.contains("/invitations")
            && page.contains("/members")
            && page.contains("/api/v1/staff/organizations")
            && page.contains("\"invite\""),
        "the page accepts invitations, lists people and lets staff make organizations"
    );
    assert!(
        html.contains("data-settings") && page.contains("ck-mode") && page.contains("data-look"),
        "every page has the Settings button, and the look and theme are kept"
    );
    assert!(
        html.contains("/download/forge") && html.contains("/download/forge/macos"),
        "the downloads view includes links for Keeper Forge on Windows and macOS"
    );
    assert!(
        page.contains("history.pushState") && page.contains("popstate"),
        "the sidebar navigates between views without full reloads"
    );
    assert!(
        page.contains("\"Default\"") && page.contains("\"Classic\"") && page.contains("\"System\""),
        "settings offer the Default and Classic themes and System mode"
    );
    // Script and style come from this server: nothing from another address.
    assert!(
        !page.contains("http://") && !page.contains("https://"),
        "an outside address"
    );
    assert!(
        !page.contains("innerHTML"),
        "stick names must not be put into the page as markup"
    );
    assert!(
        !page.contains("confirm("),
        "confirmations are inline rather than native browser dialogs"
    );
}

fn event_bytes(boot: &str, seq: u64, prev_hash: &str, user: &str) -> Vec<u8> {
    Event {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: boot.to_owned(),
        seq,
        prev_hash: prev_hash.to_owned(),
        sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
        kind: EventKind::Login,
        payload: serde_json::json!({ "username": user }),
    }
    .canonical_bytes()
}

/// A properly chained event, signed by stick A, posted to the events route. Returns what the Hub
/// answered and the hash the next event of the chain must name.
async fn send_event(
    app: &Router,
    boot: &str,
    seq: u64,
    prev_hash: &str,
    user: &str,
) -> (StatusCode, String) {
    let body = event_bytes(boot, seq, prev_hash, user);
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await
}

fn next_hash(boot: &str, seq: u64, prev_hash: &str, user: &str) -> String {
    ck_crypto::sha256_hex(&event_bytes(boot, seq, prev_hash, user))
}

#[tokio::test]
async fn a_wide_devices_report_is_kept_over_http() {
    let Some(setup) = setup() else { return };
    let first = send_event(&setup.app, "boot-1", 1, FIRST_PREV_HASH, "ana").await;
    assert_eq!(first.0, StatusCode::OK);
    let mut event = crate::bodies::wide_devices_event(2);
    event["prev_hash"] = serde_json::json!(next_hash("boot-1", 1, FIRST_PREV_HASH, "ana"));
    let body = serde_json::to_vec(&event).expect("event");
    let status = send_signed_report(&setup.app, "/api/v1/events", TOKEN_A, body).await;
    assert_eq!(status, StatusCode::OK);
    let org = setup
        .store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let id = StickId::parse("stick-a").expect("id");
    let kept = setup.store.device_events(&org, &id).expect("events");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].event.payload, event["payload"]);
    assert_eq!(kept[0].integrity, None);
}

async fn send_signed_report(app: &Router, path: &str, token: &str, body: Vec<u8>) -> StatusCode {
    let request = Request::post(path)
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(token, &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await.0
}

#[tokio::test]
async fn malformed_and_unsigned_devices_reports_are_refused() {
    let Some(setup) = setup() else { return };
    let mut event = crate::bodies::wide_devices_event(1);
    let device = event["payload"]["devices"][0].clone();
    let report = event["payload"].clone();
    for (field, invalid) in [
        ("devices", serde_json::json!(vec![device; 129])),
        ("trigger", serde_json::json!("unknown")),
        ("policy_in_force", serde_json::json!("true")),
    ] {
        event["payload"] = report.clone();
        event["payload"][field] = invalid;
        let body = serde_json::to_vec(&event).expect("event");
        let status = send_signed_report(&setup.app, "/api/v1/events", TOKEN_A, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
    }

    event["payload"] = report;
    for (field, invalid) in [
        ("bus", "x".repeat(81)),
        ("class", "x\n".to_owned()),
        ("name", "x\u{202e}".to_owned()),
        ("vendor_product", "xxxx:yyyy".to_owned()),
        ("serial_sha256", "raw serial".to_owned()),
        ("serial", "injected raw serial".to_owned()),
    ] {
        let mut bad = event.clone();
        bad["payload"]["devices"][0][field] = serde_json::json!(invalid);
        let body = serde_json::to_vec(&bad).expect("event");
        let status = send_signed_report(&setup.app, "/api/v1/events", TOKEN_A, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
    }

    let body = serde_json::to_vec(&event).expect("event");
    assert_eq!(
        send_signed_report(&setup.app, "/api/v1/events", TOKEN_B, body).await,
        StatusCode::UNAUTHORIZED
    );
    let body = crate::bodies::heartbeat_body(1, "2026-11-12T10:00:00Z");
    let mut beat: serde_json::Value = serde_json::from_slice(&body).expect("heartbeat");
    beat["devices_sha256"] = serde_json::json!("an invalid hash");
    let body = serde_json::to_vec(&beat).expect("heartbeat");
    assert_eq!(
        send_signed_report(&setup.app, "/api/v1/heartbeat", TOKEN_A, body).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn the_direct_report_limits_keep_heartbeats_and_other_events_at_64_kib() {
    let Some(setup) = setup() else { return };
    for (path, body) in [
        ("/api/v1/heartbeat", vec![b' '; 64 * 1024 + 1]),
        ("/api/v1/events", crate::bodies::oversized_login_event()),
        ("/api/v1/events", vec![b' '; 160 * 1024 + 1]),
    ] {
        assert_eq!(
            send_signed_report(&setup.app, path, TOKEN_A, body).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}

const DEVICES_URL: &str = "/api/v1/orgs/default/sticks/stick-a/devices";

async fn device_data(app: &Router, path: &str, cookie: Option<&str>) -> (StatusCode, String) {
    let mut request = Request::get(path);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    call(app, request.body(Body::empty()).expect("request")).await
}

async fn devices_heartbeat(app: &Router, boot: &str, seq: u64, hash: &str) {
    let mut beat: Heartbeat =
        serde_json::from_slice(&heartbeat_body("stick-a", boot, seq)).expect("heartbeat");
    beat.capabilities
        .push(ck_protocol::capability::DEVICES.to_owned());
    beat.devices_sha256 = Some(hash.to_owned());
    let body = serde_json::to_vec(&beat).expect("heartbeat");
    assert_eq!(
        send_signed_report(app, "/api/v1/heartbeat", TOKEN_A, body).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn device_history_needs_a_viewer_and_legacy_images_are_unavailable() {
    let Some(setup) = setup() else { return };
    assert_eq!(
        device_data(&setup.app, DEVICES_URL, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(heartbeat(&setup.app, "boot-1", 1).await.0, StatusCode::OK);
    let cookie = organizer_cookie(&setup.app).await;
    let response = setup
        .app
        .clone()
        .oneshot(
            Request::get(DEVICES_URL)
                .header("cookie", &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let view: serde_json::Value = serde_json::from_slice(&body).expect("devices");
    assert_eq!(view["status"]["state"], "unavailable");
    assert!(view["latest"].is_null());
    let missing = DEVICES_URL.replace("stick-a", "other-stick");
    assert_eq!(
        device_data(&setup.app, &missing, Some(&cookie)).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn repeated_heartbeats_do_not_delay_a_missing_inventory_warning() {
    let Some(setup) = setup() else { return };
    let hash = ck_protocol::devices_sha256(&[]);
    devices_heartbeat(&setup.app, "boot-1", 1, &hash).await;
    let first = *setup.now.lock().expect("clock");
    *setup.now.lock().expect("clock") = first + Duration::seconds(110);
    devices_heartbeat(&setup.app, "boot-1", 2, &hash).await;
    let show = |sticks: serde_json::Value| {
        sticks
            .as_array()
            .expect("sticks")
            .iter()
            .find(|stick| stick["stick_id"] == "stick-a")
            .expect("stick")
            .clone()
    };
    let pending = show(list(&setup.app).await);
    assert_eq!(pending["device_status"]["state"], "waiting");
    *setup.now.lock().expect("clock") = first + Duration::seconds(125);
    let missing = show(list(&setup.app).await);
    assert_eq!(missing["device_status"]["state"], "missing");
    assert_eq!(
        missing["device_status"]["flags"][0]["kind"],
        "devices_missing"
    );

    let mut event = crate::bodies::wide_devices_event(1);
    event["payload"]["devices"] = serde_json::json!([]);
    let body = serde_json::to_vec(&event).expect("event");
    assert_eq!(
        send_signed_report(&setup.app, "/api/v1/events", TOKEN_A, body).await,
        StatusCode::OK
    );
    let cleared = show(list(&setup.app).await);
    assert_eq!(cleared["device_status"]["state"], "current");
    assert_eq!(cleared["device_status"]["flags"], serde_json::json!([]));
}

#[tokio::test]
async fn replay_fills_device_history_without_replacing_current_inventory() {
    let Some(setup) = setup() else { return };
    let db = &setup.store;
    let org = db
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    let first = *setup.now.lock().expect("clock");
    let device_a = serde_json::json!({ "bus": "usb", "class": "hid", "name": "Keyboard", "allowed": true, "blocked": false });
    let device_b = serde_json::json!({ "bus": "usb", "class": "net", "name": "Ethernet", "allowed": true, "blocked": false });
    let mut event = crate::bodies::wide_devices_event(4);
    event["boot_id"] = serde_json::json!("old-boot");
    event["payload"]["devices"] = serde_json::json!([device_a]);
    let older: Event = serde_json::from_value(event.clone()).expect("old boot report");
    event["boot_id"] = serde_json::json!("new-boot");
    event["seq"] = serde_json::json!(1);
    let earlier_in_boot: Event =
        serde_json::from_value(event.clone()).expect("new boot, first report");
    event["seq"] = serde_json::json!(2);
    event["payload"]["devices"] = serde_json::json!([device_b]);
    let typed: ck_protocol::DeviceReport =
        serde_json::from_value(event["payload"].clone()).expect("report");
    devices_heartbeat(&setup.app, "old-boot", 1, &ck_protocol::devices_sha256(&[])).await;
    *setup.now.lock().expect("clock") = first + Duration::seconds(15);
    devices_heartbeat(
        &setup.app,
        "new-boot",
        1,
        &ck_protocol::devices_sha256(&typed.devices),
    )
    .await;
    let body = serde_json::to_vec(&event).expect("event");
    assert_eq!(
        send_signed_report(&setup.app, "/api/v1/events", TOKEN_A, body).await,
        StatusCode::OK
    );

    // Replayed events carry the original receipt time. Even with a later receipt, neither can override.
    assert!(
        db.append_event(
            &org,
            older,
            first + Duration::seconds(18),
            Some("queued".to_owned()),
            false,
        )
        .expect("late old boot")
    );
    assert!(
        db.append_event(
            &org,
            earlier_in_boot,
            first + Duration::seconds(19),
            Some("queued".to_owned()),
            false,
        )
        .expect("same boot, older seq")
    );
    let cookie = organizer_cookie(&setup.app).await;
    let (status, body) = device_data(&setup.app, DEVICES_URL, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view: serde_json::Value = serde_json::from_str(&body).expect("devices");
    assert_eq!(view["status"]["state"], "current");
    assert_eq!(view["latest"]["devices"], serde_json::json!([device_b]));
    let change = &view["history"][0];
    assert_eq!(change["changes"][0]["after"]["name"], "Ethernet");
    assert_eq!(change["changes"][1]["before"]["name"], "Keyboard");
    assert_eq!(change["received_at"], "2026-11-12T10:00:15Z");
}

#[tokio::test]
async fn a_chained_login_event_shows_who_is_logged_in() {
    let Some(setup) = setup() else { return };
    let first = send_event(&setup.app, "b1", 1, FIRST_PREV_HASH, "ana").await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let h1 = next_hash("b1", 1, FIRST_PREV_HASH, "ana");
    assert_eq!(
        send_event(&setup.app, "b1", 2, &h1, "ana").await.0,
        StatusCode::OK
    );

    let sticks = list(&setup.app).await;
    assert_eq!(sticks[0]["events"], 2);
    assert_eq!(sticks[0]["current_user"], "ana");
    assert_eq!(
        sticks[0]["warnings"],
        serde_json::json!([]),
        "a clean chain, one user"
    );
    assert!(sticks[1]["current_user"].is_null());
}

#[tokio::test]
async fn network_events_make_a_history_with_sites_and_refused_requests() {
    let Some(setup) = setup() else { return };
    let entries = serde_json::json!([
        { "t": 100, "method": "GET", "host": "Codeforces.com", "path": "/enter", "status": 200,
          "result": "TCP_MISS", "bytes": 1000, "ms": 50, "type": "text/html" },
        { "t": 101, "method": "CONNECT", "host": "codeforces.com:443", "path": "", "status": 200,
          "result": "TCP_TUNNEL", "bytes": 500, "ms": 900, "type": "-" },
        { "t": 102, "method": "GET", "host": "docs.python.org", "path": "/3/", "status": 403,
          "result": "TCP_DENIED", "bytes": 3900, "ms": 0, "type": "text/html" },
        { "t": 103, "method": "GET", "host": "codeforces.com", "path": "/", "status": 200,
          "result": "TCP_HIT", "bytes": 2000, "ms": 5, "type": "text/html" },
        { "t": 104, "method": "GET", "host": "codeforces.com", "path": "/static/app.js", "status": 200,
          "result": "TCP_MISS", "bytes": 9000, "ms": 5, "type": "application/javascript" },
        { "t": 105, "method": "GET", "host": "firefox.settings.services.mozilla.com", "path": "/v1/",
          "status": 403, "result": "TCP_DENIED", "bytes": 100, "ms": 0, "type": "text/html" },
        { "t": 106, "method": "GET", "host": "docs.python.org", "path": "/3/", "status": 403,
          "result": "TCP_DENIED", "bytes": 3900, "ms": 0, "type": "text/html" },
        { "t": 107, "method": "GET", "host": "chat.example.org", "path": "/", "status": 403,
          "result": "NONE_NONE", "bytes": 3900, "ms": 0, "type": "text/html" },
        { "t": 109, "method": "GET", "host": "www.google.com", "path": "/complete/search", "status": 403,
          "result": "TCP_DENIED", "bytes": 100, "ms": 0, "type": "text/html" },
        { "t": 110, "method": "GET", "host": "update.googleapis.com", "path": "/service/update2/crx",
          "status": 403, "result": "TCP_DENIED", "bytes": 100, "ms": 0, "type": "text/html" },
        { "t": 108, "method": "CONNECT", "host": "chat.example.org:443", "path": "", "status": 200,
          "result": "TCP_DENIED", "bytes": 0, "ms": 0, "type": "-" }
    ]);
    let batch = Event {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "boot-1234567890".to_owned(),
        seq: 1,
        prev_hash: FIRST_PREV_HASH.to_owned(),
        sent_at: "2026-11-12T10:05:00Z".parse().expect("time"),
        kind: EventKind::Network,
        payload: serde_json::json!({ "entries": entries, "cookie": "must never be shown" }),
    }
    .canonical_bytes();
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, &batch))
        .body(Body::from(batch))
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::OK);

    // Shown: the two pages, the refused request to docs.python.org twice, and the refused one to
    // chat.example.org (its refused tunnel says the same). Hidden: the tunnel, the script and the
    // browser's own request.
    let sticks = list(&setup.app).await;
    assert_eq!(sticks[0]["network_requests"], 5);
    assert_eq!(sticks[0]["blocked_requests"], 3);
    assert_eq!(sticks[1]["network_requests"], 0);

    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/network")
        .header("cookie", cookie.clone())
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !text.contains("never be shown"),
        "only named fields are passed on"
    );
    let history: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(history["requests"], 5);
    assert_eq!(history["hidden"], 6);
    assert_eq!(history["blocked"], 3);
    assert_eq!(history["bytes"], 1000 + 2000 + 3900 + 3900 + 3900);
    let entries = history["entries"].as_array().expect("entries");
    // The same refused request is one line with a count; newest first.
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0]["host"], "chat.example.org");
    assert_eq!(
        entries[0]["blocked"], true,
        "the proxy's error page is a refusal"
    );
    assert_eq!(entries[1]["host"], "docs.python.org");
    assert_eq!(entries[1]["count"], 2);
    assert_eq!(entries[2]["path"], "/");
    assert_eq!(entries[3]["path"], "/enter");
    assert_eq!(entries[3]["boot"], "boot-123");
    assert!(
        !text.contains("mozilla"),
        "the browser's background traffic is left out"
    );
    // The busiest site first; case and the port do not make a site another one.
    assert_eq!(history["hosts"][0]["host"], "codeforces.com");
    assert_eq!(history["hosts"][0]["requests"], 2);
    assert_eq!(history["hosts"][1]["host"], "docs.python.org");
    assert_eq!(history["hosts"][1]["blocked"], 2);

    let request = Request::get("/api/v1/orgs/default/sticks/stick-b/network")
        .header("cookie", cookie.clone())
        .body(Body::empty())
        .expect("request");
    let (_, text) = call(&setup.app, request).await;
    let empty: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(empty["requests"], 0);

    let request = Request::get("/api/v1/orgs/default/sticks/not%20an%20id/network")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::NOT_FOUND);

    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/network")
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::UNAUTHORIZED);
}

struct FakeJudge;

impl Judge for FakeJudge {
    fn submissions_of(
        &self,
        contest_id: u64,
        handle: &str,
    ) -> Result<Vec<ck_hub::JudgeSubmission>, ck_hub::CodeforcesError> {
        assert_eq!((contest_id, handle), (2285, "ana"));
        let at = |text: &str| {
            text.parse::<ck_protocol::Timestamp>()
                .expect("time")
                .as_offset_date_time()
        };
        let row = |id, problem: &str, when: &str| ck_hub::JudgeSubmission {
            submission_id: Some(id),
            contest_id: 2285,
            handles: vec!["Ana".to_owned()],
            problem_index: problem.to_owned(),
            submitted_at: at(when),
        };
        Ok(vec![
            row(900, "C", "2026-11-12T10:20:00Z"),
            row(800, "A", "2026-11-12T10:05:10Z"),
        ])
    }

    fn history_of(
        &self,
        handle: &str,
    ) -> Result<Vec<ck_hub::JudgeSubmission>, ck_hub::CodeforcesError> {
        let row = |id, contest_id, when: &str| ck_hub::JudgeSubmission {
            submission_id: Some(id),
            contest_id,
            handles: vec![handle.to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: when
                .parse::<ck_protocol::Timestamp>()
                .expect("time")
                .as_offset_date_time(),
        };
        Ok(vec![
            row(5, 77, "2026-11-12T10:30:00Z"),
            row(800, 2285, "2026-11-12T10:05:10Z"),
        ])
    }
}

async fn send_kind(
    app: &Router,
    seq: u64,
    kind: EventKind,
    payload: serde_json::Value,
) -> StatusCode {
    let body = Event {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "boot-1234567890".to_owned(),
        seq,
        prev_hash: String::new(),
        sent_at: "2026-11-12T10:05:00Z".parse().expect("time"),
        kind,
        payload,
    }
    .canonical_bytes();
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, &body))
        .body(Body::from(body))
        .expect("request");
    call(app, request).await.0
}

#[tokio::test]
async fn submissions_are_compared_with_the_judge_and_the_unreported_one_is_a_suspect() {
    let Some(setup) = setup_with(Some(Arc::new(FakeJudge))) else {
        return;
    };
    *setup.now.lock().expect("clock") = "2026-11-12T10:05:00Z"
        .parse::<ck_protocol::Timestamp>()
        .expect("time")
        .as_offset_date_time();
    // The chain is not checked here: only that the events are read.
    let login = serde_json::json!({"platform": "codeforces", "username": "ana"});
    let submit = serde_json::json!({"platform": "codeforces", "username": "ana",
        "contest_id": "2285", "problem": "A", "language": "91", "accepted": true});
    send_kind(&setup.app, 1, EventKind::Login, login).await;
    send_kind(&setup.app, 2, EventKind::Submission, submit).await;

    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .header("cookie", cookie.clone())
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(seen["suspect"], 2);
    assert_eq!(seen["submissions"][0]["judge_id"], 800);
    assert_eq!(seen["judge"][0]["submission_id"], 900);
    assert_eq!(seen["judge"][0]["suspect"], true);
    assert_eq!(seen["judge"][1]["from_stick"], true);

    let request = Request::get("/api/v1/orgs/default/sticks/stick-b/submissions")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (_, text) = call(&setup.app, request).await;
    let none: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(none["suspect"], 0);

    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn without_a_judge_the_submissions_say_nothing_is_compared() {
    let Some(setup) = setup() else { return };
    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (_, text) = call(&setup.app, request).await;
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert!(
        seen["judge_note"]
            .as_str()
            .expect("note")
            .contains("not configured")
    );
}

struct DownJudge;

impl Judge for DownJudge {
    fn submissions_of(
        &self,
        _: u64,
        _: &str,
    ) -> Result<Vec<ck_hub::JudgeSubmission>, ck_hub::CodeforcesError> {
        Err(ck_hub::CodeforcesError::Request("down".to_owned()))
    }
}

#[tokio::test]
async fn the_contest_view_compares_id_time_and_code_and_a_down_judge_does_not_blank_the_stick_page()
{
    let Some(setup) = setup_with(Some(Arc::new(DownJudge))) else {
        return;
    };
    *setup.now.lock().expect("clock") = "2026-11-12T10:05:00Z"
        .parse::<ck_protocol::Timestamp>()
        .expect("time")
        .as_offset_date_time();
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("read")
        .expect("organization")
        .id;
    let at = |text: &str| {
        text.parse::<ck_protocol::Timestamp>()
            .expect("time")
            .as_offset_date_time()
    };
    let row = |id, handle: &str, when: &str| ck_hub::JudgeSubmission {
        submission_id: Some(id),
        contest_id: 2285,
        handles: vec![handle.to_owned()],
        problem_index: "A".to_owned(),
        submitted_at: at(when),
    };
    // What the watcher kept: 800 is the stick's (same code), 900 is another person's.
    let kept = [
        row(800, "ana", "2026-11-12T10:05:00Z"),
        row(900, "bob", "2026-11-12T10:20:00Z"),
    ];
    setup
        .store
        .add_judge_submissions(
            &organization,
            "codeforces",
            &kept,
            at("2026-11-12T10:30:00Z"),
        )
        .expect("kept");
    let login = serde_json::json!({"platform": "codeforces", "username": "ana"});
    let submit = serde_json::json!({"platform": "codeforces", "username": "ana",
        "contest_id": "2285", "problem": "A", "language": "91", "accepted": true,
        "submission_id": 800});
    send_kind(&setup.app, 1, EventKind::Login, login).await;
    send_kind(&setup.app, 2, EventKind::Submission, submit).await;

    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/contests/2285/submissions")
        .header("cookie", cookie.clone())
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(seen["matched"], 0);
    assert_eq!(seen["suspect"], 1, "only the weak match is in scope");
    assert_eq!(seen["submissions"].as_array().expect("rows").len(), 1);
    assert_eq!(seen["submissions"][0]["stick_id"], "stick-a");
    assert_eq!(seen["submissions"][0]["matched_by"], "id");

    // The judge is down, but the Hub still shows what it kept for the stick.
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (_, text) = call(&setup.app, request).await;
    let stick: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(stick["judge"][0]["submission_id"], 800);
    assert_eq!(stick["suspect"], 1);
    assert_eq!(
        stick["judge"][0]["weak_reasons"],
        seen["submissions"][0]["weak_reasons"],
    );

    // A login told after the judge was read brings that person's kept rows into the view.
    let login = serde_json::json!({"platform": "codeforces", "username": "bob"});
    send_kind(&setup.app, 3, EventKind::Login, login).await;
    let request = Request::get("/api/v1/orgs/default/contests/2285/submissions")
        .header("cookie", organizer_cookie(&setup.app).await)
        .body(Body::empty())
        .expect("request");
    let (_, text) = call(&setup.app, request).await;
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(seen["suspect"], 2);
    assert_eq!(seen["submissions"][0]["submission_id"], 900);
    assert_eq!(seen["submissions"][0]["suspect"], true);

    let request = Request::get("/api/v1/orgs/default/contests/2285/submissions")
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_stick_list_marks_a_stick_whose_account_submitted_from_elsewhere() {
    // The list counts only where the details page compares too: with a live judge.
    let Some(setup) = setup_with(Some(Arc::new(DownJudge))) else {
        return;
    };
    *setup.now.lock().expect("clock") = "2026-11-12T10:05:00Z"
        .parse::<ck_protocol::Timestamp>()
        .expect("time")
        .as_offset_date_time();
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("read")
        .expect("organization")
        .id;
    let at = |text: &str| {
        text.parse::<ck_protocol::Timestamp>()
            .expect("time")
            .as_offset_date_time()
    };
    let row = |id, when: &str| ck_hub::JudgeSubmission {
        submission_id: Some(id),
        contest_id: 2285,
        handles: vec!["ana".to_owned()],
        problem_index: "A".to_owned(),
        submitted_at: at(when),
    };
    // 800 is the stick's submit; 900 is the same account, 15 minutes later, not from the stick.
    let kept = [
        row(800, "2026-11-12T10:05:00Z"),
        row(900, "2026-11-12T10:20:00Z"),
    ];
    setup
        .store
        .add_judge_submissions(
            &organization,
            "codeforces",
            &kept,
            at("2026-11-12T10:30:00Z"),
        )
        .expect("kept");
    let login = serde_json::json!({"platform": "codeforces", "username": "ana"});
    let submit = serde_json::json!({"platform": "codeforces", "username": "ana",
        "contest_id": "2285", "problem": "A", "accepted": true, "submission_id": 800});
    send_kind(&setup.app, 1, EventKind::Login, login).await;
    send_kind(&setup.app, 2, EventKind::Submission, submit).await;

    let sticks = list(&setup.app).await;
    let stick = &sticks.as_array().expect("list")[0];
    assert_eq!(stick["submission_problems"], 1);
    assert!(
        stick["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .any(|w| w
                .as_str()
                .is_some_and(|w| w.contains("do not agree with the judge")))
    );
}

#[tokio::test]
async fn a_vjudge_submit_is_matched_by_run_id_and_the_judges_own_time_apart_from_codeforces() {
    let Some(setup) = setup() else { return };
    *setup.now.lock().expect("clock") = "2026-11-12T10:05:00Z"
        .parse::<ck_protocol::Timestamp>()
        .expect("time")
        .as_offset_date_time();
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("read")
        .expect("organization")
        .id;
    let at = |text: &str| {
        text.parse::<ck_protocol::Timestamp>()
            .expect("time")
            .as_offset_date_time()
    };
    let row = |id, handle: &str, when: &str| ck_hub::JudgeSubmission {
        submission_id: Some(id),
        contest_id: 871_412,
        handles: vec![handle.to_owned()],
        problem_index: "C".to_owned(),
        submitted_at: at(when),
    };
    // What the watcher kept of VJudge: 74477117 is the stick's, 74477200 is another person's.
    let kept = [
        row(74_477_117, "robbertp", "2026-11-12T10:03:20Z"),
        row(74_477_200, "other", "2026-11-12T10:20:00Z"),
    ];
    setup
        .store
        .add_judge_submissions(&organization, "vjudge", &kept, at("2026-11-12T10:30:00Z"))
        .expect("kept");
    // The stick's clock says 10:05:00 (the event's sent_at), VJudge's own time says 10:03:20: the
    // judge's time is what is compared, so the stick's clock does not matter.
    let judge_ms = at("2026-11-12T10:03:20Z").unix_timestamp() * 1000;
    let submit = serde_json::json!({"platform": "vjudge", "username": "robbertp",
        "contest_id": "871412", "problem": "C", "accepted": true,
        "submission_id": 74_477_117, "judge_time_ms": judge_ms});
    send_kind(&setup.app, 1, EventKind::Submission, submit).await;

    let cookie = organizer_cookie(&setup.app).await;
    let get = |path: &str| {
        Request::get(path)
            .header("cookie", cookie.clone())
            .body(Body::empty())
            .expect("request")
    };
    let (status, text) = call(
        &setup.app,
        get("/api/v1/orgs/default/contests/871412/submissions?judge=vjudge"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(seen["matched"], 0);
    assert_eq!(seen["suspect"], 1, "only the weak match is in scope");
    let mine = seen["submissions"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["submission_id"] == 74_477_117)
        .expect("the stick's row");
    assert_eq!(mine["matched_by"], "id");
    assert_eq!(mine["time_gap_s"], 0);
    assert_eq!(mine["time_off"], false);

    // The same contest number as a Codeforces contest is another contest: nothing kept there.
    let (_, text) = call(
        &setup.app,
        get("/api/v1/orgs/default/contests/871412/submissions"),
    )
    .await;
    let other: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(other["submissions"].as_array().expect("rows").len(), 0);
    let (status, _) = call(
        &setup.app,
        get("/api/v1/orgs/default/contests/871412/submissions?judge=nope"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The stick's page lists the VJudge submit under `vjudge`, apart from Codeforces.
    let (_, text) = call(
        &setup.app,
        get("/api/v1/orgs/default/sticks/stick-a/submissions"),
    )
    .await;
    let stick: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(stick["submissions"].as_array().expect("rows").len(), 0);
    assert_eq!(stick["vjudge"]["kind"], "vjudge");
    // The page builds its links from the address the Hub sends, so none is written in the page.
    assert_eq!(stick["vjudge"]["site"], "https://vjudge.net");
    assert_eq!(stick["site"], "https://codeforces.com");
    assert_eq!(stick["vjudge"]["submissions"][0]["problem"], "C");
}

#[tokio::test]
async fn a_submission_event_is_counted_and_its_problem_and_language_are_shown() {
    let Some(setup) = setup() else { return };
    assert_eq!(
        send_event(&setup.app, "b1", 1, FIRST_PREV_HASH, "ana")
            .await
            .0,
        StatusCode::OK
    );
    let h1 = next_hash("b1", 1, FIRST_PREV_HASH, "ana");
    let submission = Event {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "b1".to_owned(),
        seq: 2,
        prev_hash: h1,
        sent_at: "2026-11-12T10:05:00Z".parse().expect("time"),
        kind: EventKind::Submission,
        payload: serde_json::json!({
            "platform": "codeforces", "problem": "1A", "language": "C++20", "submission_id": 98765,
            "code_sha256": "ab", "password": "must never be shown"
        }),
    }
    .canonical_bytes();
    let first_hash = ck_crypto::sha256_hex(&submission);
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, &submission))
        .body(Body::from(submission))
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::OK);

    // The site first asked for a check, so the stick saw this one refused: it is not a submission.
    let refused = Event {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "b1".to_owned(),
        seq: 3,
        prev_hash: first_hash,
        sent_at: "2026-11-12T10:05:30Z".parse().expect("time"),
        kind: EventKind::Submission,
        payload: serde_json::json!({ "platform": "codeforces", "problem": "1B", "accepted": false }),
    }
    .canonical_bytes();
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign(TOKEN_A, &refused))
        .body(Body::from(refused))
        .expect("request");
    assert_eq!(call(&setup.app, request).await.0, StatusCode::OK);

    let sticks = list(&setup.app).await;
    assert_eq!(sticks[0]["submissions"], 1);
    assert_eq!(
        sticks[0]["current_user"], "ana",
        "a submission is not a login"
    );
    let last = &sticks[0]["last_submission"];
    assert_eq!(last["problem"], "1A");
    assert_eq!(last["language"], "C++20");
    assert_eq!(last["submission_id"], "98765");
    assert!(
        !last.to_string().contains("never be shown"),
        "only named fields are passed on"
    );
    assert_eq!(sticks[1]["submissions"], 0);
    assert!(sticks[1]["last_submission"].is_null());
}

#[tokio::test]
async fn an_event_the_hub_already_has_is_a_conflict_and_forged_ones_are_refused() {
    let Some(setup) = setup() else { return };
    assert_eq!(
        send_event(&setup.app, "b1", 1, FIRST_PREV_HASH, "ana")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        send_event(&setup.app, "b1", 1, FIRST_PREV_HASH, "ana")
            .await
            .0,
        StatusCode::CONFLICT,
        "the stick counts a 409 as sent"
    );

    let body = event_bytes("b1", 2, "x", "ana");
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign("wrong", &body))
        .body(Body::from(body.clone()))
        .expect("request");
    let response = setup.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Signed by stick B but saying it is from stick A.
    let request = Request::post("/api/v1/events")
        .header(STICK_HEADER, "stick-b")
        .header(SIGNATURE_HEADER, sign(TOKEN_B, &body))
        .body(Body::from(body))
        .expect("request");
    let response = setup.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(list(&setup.app).await[0]["events"], 1);
}

#[tokio::test]
async fn two_boots_heard_at_the_same_time_are_flagged_but_a_reboot_is_not() {
    let Some(setup) = setup() else { return };
    let tick = |seconds: i64| {
        *setup.now.lock().expect("clock") += Duration::seconds(seconds);
    };
    // A normal reboot: boot a stops, boot b starts, and nothing of a is heard again.
    assert_eq!(heartbeat(&setup.app, "boot-a", 1).await.0, StatusCode::OK);
    tick(10);
    assert_eq!(heartbeat(&setup.app, "boot-a", 2).await.0, StatusCode::OK);
    tick(10);
    assert_eq!(heartbeat(&setup.app, "boot-b", 1).await.0, StatusCode::OK);
    tick(10);
    assert_eq!(heartbeat(&setup.app, "boot-b", 2).await.0, StatusCode::OK);
    let warnings = list(&setup.app).await[0]["warnings"].to_string();
    assert!(!warnings.contains("two machines"), "{warnings}");
    // Boot a is heard again while boot b is live: the credential is in two places.
    tick(10);
    assert_eq!(heartbeat(&setup.app, "boot-a", 3).await.0, StatusCode::OK);
    let warnings = list(&setup.app).await[0]["warnings"].to_string();
    assert!(warnings.contains("two machines"), "{warnings}");
    // The flag goes when only one of them is still heard from.
    tick(400);
    assert_eq!(heartbeat(&setup.app, "boot-b", 3).await.0, StatusCode::OK);
    let warnings = list(&setup.app).await[0]["warnings"].to_string();
    assert!(!warnings.contains("two machines"), "{warnings}");
}

#[tokio::test]
async fn a_gap_a_changed_event_and_a_late_start_are_kept_as_warnings_not_refused() {
    let Some(setup) = setup() else { return };
    assert_eq!(
        send_event(&setup.app, "b1", 1, FIRST_PREV_HASH, "ana")
            .await
            .0,
        StatusCode::OK
    );
    // Event 2 never arrives; event 3 does.
    let h2 = next_hash("b1", 2, "whatever", "ana");
    assert_eq!(
        send_event(&setup.app, "b1", 3, &h2, "ana").await.0,
        StatusCode::OK
    );
    // Event 4 does not follow event 3: it names another previous hash.
    assert_eq!(
        send_event(&setup.app, "b1", 4, "forged", "ana").await.0,
        StatusCode::OK
    );
    // The Hub has seen nothing of boot b2 before event 5.
    assert_eq!(
        send_event(&setup.app, "b2", 5, "x", "ana").await.0,
        StatusCode::OK
    );

    let warnings = list(&setup.app).await[0]["warnings"].to_string();
    assert!(warnings.contains("missing"), "{warnings}");
    assert!(warnings.contains("does not follow"), "{warnings}");
    assert!(warnings.contains("no earlier events"), "{warnings}");
}

#[tokio::test]
async fn two_different_users_in_one_boot_are_a_warning_but_a_new_boot_starts_clean() {
    let Some(setup) = setup() else { return };
    assert_eq!(
        send_event(&setup.app, "b1", 1, FIRST_PREV_HASH, "ana")
            .await
            .0,
        StatusCode::OK
    );
    let h1 = next_hash("b1", 1, FIRST_PREV_HASH, "ana");
    assert_eq!(
        send_event(&setup.app, "b1", 2, &h1, "bob").await.0,
        StatusCode::OK
    );

    let stick = &list(&setup.app).await[0];
    assert_eq!(stick["current_user"], "bob");
    let warnings = stick["warnings"].to_string();
    assert!(warnings.contains("2 different users"), "{warnings}");
    assert!(
        warnings.contains("ana") && warnings.contains("bob"),
        "{warnings}"
    );

    // After a reboot only the new boot counts: one user, no warning about users.
    assert_eq!(
        send_event(&setup.app, "b2", 1, FIRST_PREV_HASH, "cris")
            .await
            .0,
        StatusCode::OK
    );
    let stick = &list(&setup.app).await[0];
    assert_eq!(stick["current_user"], "cris");
    assert!(!stick["warnings"].to_string().contains("different users"));
}

/// A script that does not parse leaves the page blank, with nothing to say why, and a Rust test
/// cannot run a browser. Node can at least read the script, so this checks it when Node is there.
#[tokio::test]
async fn the_page_script_is_valid_javascript() {
    let Some(setup) = setup() else { return };
    for path in ["/assets/theme.js", "/assets/app.js"] {
        let request = Request::get(path).body(Body::empty()).expect("request");
        let (_, script) = call(&setup.app, request).await;
        let file = setup.dir.path().join("page.js");
        fs::write(&file, &script).expect("write the script");
        let Ok(output) = tokio::process::Command::new("node")
            .arg("--check")
            .arg(&file)
            .output()
            .await
        else {
            eprintln!("skipped: Node is not installed, so the page script was not parsed");
            return;
        };
        assert!(
            output.status.success(),
            "{path} does not parse:
{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test]
async fn a_recorded_heartbeat_of_an_older_boot_cannot_be_replayed() {
    let Some(setup) = setup() else { return };
    assert_eq!(heartbeat(&setup.app, "boot-1", 1).await.0, StatusCode::OK);
    assert_eq!(heartbeat(&setup.app, "boot-2", 1).await.0, StatusCode::OK);
    assert_eq!(
        heartbeat(&setup.app, "boot-1", 1).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn a_stick_that_sends_too_much_is_slowed_down_and_may_send_again_next_minute() {
    let Some(setup) = setup() else { return };
    for seq in 1..=120 {
        assert_eq!(heartbeat(&setup.app, "b", seq).await.0, StatusCode::OK);
    }
    assert_eq!(
        heartbeat(&setup.app, "b", 121).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    *setup.now.lock().expect("clock") += Duration::seconds(61);
    assert_eq!(heartbeat(&setup.app, "b", 121).await.0, StatusCode::OK);
}

#[tokio::test]
async fn values_the_database_could_not_keep_are_refused_once() {
    let Some(setup) = setup() else { return };
    let body = heartbeat_body("stick-a", "boot", u64::MAX - 100);
    let signature = sign(TOKEN_A, &body);
    let (status, _) = send(&setup.app, Some("stick-a"), Some(&signature), body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let text = String::from_utf8(heartbeat_body("stick-a", "boot", 1)).expect("text");
    let body = text.replace("\"boot\"", "\"bo\\u0000ot\"").into_bytes();
    let signature = sign(TOKEN_A, &body);
    let (status, _) = send(&setup.app, Some("stick-a"), Some(&signature), body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn every_answer_forbids_framing_and_outside_resources() {
    let Some(setup) = setup() else { return };
    let response = setup
        .app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).expect("request"))
        .await
        .expect("response");
    assert_eq!(
        response.headers()["strict-transport-security"],
        "max-age=31536000"
    );
    let policy = response.headers()["content-security-policy"]
        .to_str()
        .expect("text");
    assert!(policy.contains("frame-ancestors 'none'") && policy.contains("default-src 'none'"));
    assert!(
        !policy.contains("unsafe-inline"),
        "no inline script or style: {policy}"
    );
}

#[tokio::test]
async fn the_forge_download_is_not_found_until_a_container_is_set() {
    let Some(setup) = setup() else { return };
    let response = setup
        .app
        .oneshot(
            Request::get("/download/forge")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_forge_download_sends_the_visitor_to_a_short_lived_link() {
    let dir = TempDir::new().expect("temp dir");
    fs::write(dir.path().join("registry.json"), registry_json(&[])).expect("registry");
    let registry = Registry::open(dir.path().join("registry.json")).expect("open");
    let download = Download::new("ckdlabc12", "downloads", "a2V5LWZvci10ZXN0cw==").expect("valid");
    let Some(store) = TestCosmos::new().map(Arc::new) else {
        return;
    };
    let hub = Hub::new(
        registry,
        store,
        None,
        Box::new(|| {
            "2026-11-14T12:00:00Z"
                .parse::<ck_protocol::Timestamp>()
                .expect("a time")
                .as_offset_date_time()
        }),
    )
    .with_download(download);
    let app = router(Arc::new(hub));
    let response = app
        .clone()
        .oneshot(
            Request::get("/download/forge")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response.headers()["location"].to_str().expect("text");
    assert!(location.starts_with(
        "https://ckdlabc12.blob.core.windows.net/downloads/forge/keeper-forge-setup-x64.exe?sv="
    ));
    assert!(location.contains("&se=2026-11-14T12%3A05%3A00Z&"));
    assert_eq!(response.headers()["cache-control"], "no-store");
    let response = app
        .oneshot(
            Request::get("/download/forge/macos")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FOUND);
    assert!(response.headers()["location"].to_str().expect("text").starts_with(
        "https://ckdlabc12.blob.core.windows.net/downloads/forge/keeper-forge-macos-universal.dmg?sv="
    ));
}

#[tokio::test]
async fn the_image_list_and_download_need_a_login() {
    let Some(setup) = build(None, true) else {
        return;
    };
    for path in [
        "/api/v1/images",
        "/download/image/keeper-os-0.3.0",
        "/download/image/keeper-os-0.3.0/source-offer",
    ] {
        let (status, _) = call(
            &setup.app,
            Request::get(path).body(Body::empty()).expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn an_unknown_page_answers_with_a_page_and_the_api_keeps_its_bare_404() {
    let Some(setup) = setup() else { return };
    for path in ["/nope", "/download/forge", "/download/forge/macos"] {
        let response = setup
            .app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        let content_type = response.headers()["content-type"].to_str().expect("text");
        assert!(
            content_type.starts_with("text/html"),
            "{path}: {content_type}"
        );
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("Page not found"), "{path}");
        assert!(text.contains("Back to Keeper Hub"), "{path}");
        assert!(text.contains("href=\"/\""), "{path}");
    }
    for request in [
        Request::get("/api/v1/nope")
            .body(Body::empty())
            .expect("request"),
        Request::post("/nope").body(Body::empty()).expect("request"),
    ] {
        let (status, body) = call(&setup.app, request).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.is_empty(), "{body}");
    }
}

#[tokio::test]
async fn images_are_not_found_until_they_are_set_up() {
    let Some(setup) = setup() else { return };
    let cookie = organizer_cookie(&setup.app).await;
    for path in ["/api/v1/images", "/download/image/keeper-os-0.3.0"] {
        let (status, _) = call(
            &setup.app,
            Request::get(path)
                .header("cookie", &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn the_logged_out_image_page_has_the_same_headers_as_the_dashboard_and_no_image_data() {
    let Some(setup) = build(None, true) else {
        return;
    };
    let get = |path| {
        setup
            .app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).expect("request"))
    };
    let dashboard = get("/").await.expect("dashboard");
    let downloads = get("/download/image").await.expect("downloads");
    assert_eq!(downloads.status(), StatusCode::OK);
    assert_eq!(downloads.headers(), dashboard.headers());
    assert_eq!(downloads.headers()["cache-control"], "no-store");
    let csp = downloads.headers()["content-security-policy"]
        .to_str()
        .expect("text");
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    let body = downloads
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let page = String::from_utf8_lossy(&body);
    assert!(page.contains("id=\"login\""));
    assert!(page.contains("Downloads"));
    assert!(!page.contains("keeper-os-0.3.0"));
    assert!(!page.contains("keeper-os-public-0.3.0.img.zst"));
    assert!(!page.contains(&"a".repeat(64)));
}

#[tokio::test]
async fn an_organizer_sees_the_manifest_without_the_storage_path() {
    let Some(setup) = build(None, true) else {
        return;
    };
    let cookie = organizer_cookie(&setup.app).await;
    let (status, text) = call(
        &setup.app,
        Request::get("/api/v1/images")
            .header("cookie", cookie)
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let json: serde_json::Value = serde_json::from_str(&text).expect("json");
    let image = &json["images"][0];
    assert_eq!(image["id"], "keeper-os-0.3.0");
    assert_eq!(image["url"], "/download/image/keeper-os-0.3.0");
    assert_eq!(image["filename"], "keeper-os-public-0.3.0.img.zst");
    assert_eq!(image["size"], 1_500_000_000u64);
    assert_eq!(image["sha256"], "a".repeat(64));
    assert_eq!(image["family"], "ubuntu");
    assert_eq!(image["profile"], "generic");
    assert_eq!(image["latest"], true);
    assert_eq!(json["images"][1]["latest"], false);
    assert_eq!(
        image["source_offer_url"],
        "/download/image/keeper-os-0.3.0/source-offer"
    );
    let legacy = &json["images"][1];
    assert_eq!(legacy["url"], "/download/image/keeper-os-0.2.0");
    assert!(legacy.get("filename").is_none());
    assert!(!text.contains("blob") && !text.contains("images/keeper"));
    assert!(!text.contains("private-legacy"));
}

#[tokio::test]
async fn an_organizer_is_sent_to_a_five_minute_link_and_a_wrong_id_is_refused() {
    let Some(setup) = build(None, true) else {
        return;
    };
    let cookie = organizer_cookie(&setup.app).await;
    let response = setup
        .app
        .clone()
        .oneshot(
            Request::get("/download/image/keeper-os-0.3.0")
                .header("cookie", &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response.headers()["location"].to_str().expect("text");
    assert!(location.starts_with(
        "https://ckdlabc12.blob.core.windows.net/downloads/images/keeper-os-0.3.0.img.zst?sv="
    ));
    // The test clock reads 10:00:00, so the link ends at 10:05:00.
    assert!(
        location.contains("&se=2026-11-12T10%3A05%3A00Z&"),
        "{location}"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");

    for id in ["nope", "..%2Fsecret", "keeper-os-0.3.0%2F..%2Fx"] {
        let (status, _) = call(
            &setup.app,
            Request::get(format!("/download/image/{id}"))
                .header("cookie", &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
    }
}

#[tokio::test]
async fn the_source_offer_of_an_image_is_served_through_a_short_link_to_organizers() {
    let Some(setup) = build(None, true) else {
        return;
    };
    let cookie = organizer_cookie(&setup.app).await;
    let response = setup
        .app
        .clone()
        .oneshot(
            Request::get("/download/image/keeper-os-0.3.0/source-offer")
                .header("cookie", &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response.headers()["location"].to_str().expect("text");
    assert!(
        location.starts_with(
            "https://ckdlabc12.blob.core.windows.net/downloads/images/keeper-os-0.3.0.SOURCE-OFFER.txt?sv="
        ),
        "{location}"
    );
    let (status, _) = call(
        &setup.app,
        Request::get("/download/image/nope/source-offer")
            .header("cookie", &cookie)
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_page_has_the_command_buttons_with_a_confirm_step() {
    let Some(setup) = setup() else { return };
    let (status, page) = call(
        &setup.app,
        Request::get("/assets/app.js")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for wanted in [
        "commandPanel",
        "/commands",
        "Message",
        "Lock",
        "unlock_screen: \"Unlock\"",
        "Unlock the screen of ",
        "stick.last?.screen_unlock === true",
        "Shutdown",
        "Confirm",
        "Cancel",
    ] {
        assert!(page.contains(wanted), "{wanted}");
    }
    // Only admins and owners see the buttons, and nothing is put into the page as markup.
    assert!(page.contains("myRole === \"owner\" || myRole === \"admin\""));
    assert!(!page.contains("innerHTML"));
}

#[tokio::test]
async fn a_boot_over_its_event_budget_is_told_to_wait_and_a_sequence_at_the_limit_is_kept() {
    let Some(setup) = setup() else { return };
    let (status, _) = send_event(&setup.app, "b", MAX_EVENTS_PER_BOOT + 1, "", "ana").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, _) = send_event(&setup.app, "b", MAX_EVENTS_PER_BOOT, "", "ana").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_stick_over_its_total_event_budget_is_told_to_wait_at_the_start_of_a_boot() {
    let dir = TempDir::new().expect("temp dir");
    fs::write(
        dir.path().join("registry.json"),
        registry_json(&[("stick-a", TOKEN_A, "Team A", 1)]),
    )
    .expect("registry");
    let registry = Registry::open(dir.path().join("registry.json")).expect("open");
    let Some(store) = TestCosmos::new().map(Arc::new) else {
        return;
    };
    let hub = Hub::new(
        registry,
        store.clone(),
        None,
        Box::new(OffsetDateTime::now_utc),
    );
    let organization = store
        .ensure_organization("default", "Default")
        .expect("org");
    let stick = StickId::parse("stick-a").expect("id");
    // Filling the budget for real would take 200 000 appends: the store only claims them, and a
    // few real events of one boot are enough for the answers below.
    store.pretend_events(MAX_EVENTS_PER_STICK);
    for seq in 1..=5 {
        let event = Event {
            stick_id: stick.clone(),
            boot_id: "old-0".to_owned(),
            seq,
            prev_hash: String::new(),
            sent_at: "2026-11-12T10:00:00Z".parse().expect("time"),
            kind: EventKind::Login,
            payload: serde_json::json!({}),
        };
        store
            .append_event(
                &organization.id,
                event,
                OffsetDateTime::now_utc(),
                None,
                false,
            )
            .expect("fill");
    }
    let app = router(Arc::new(hub));
    let (status, _) = send_event(&app, "new", 1, FIRST_PREV_HASH, "ana").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // The next event of a running boot is refused too, whatever its sequence number is.
    let (status, _) = send_event(&app, "old-0", 40_001, "", "ana").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // An event the Hub already has is a conflict, which the stick counts as sent.
    let (status, _) = send_event(&app, "old-0", 5, "", "ana").await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// `.dialog` sets `display:flex`, which beats the browser's rule that hides a closed dialog, so
/// every pop-up showed on the page and could not be closed. A closed dialog must stay hidden.
#[tokio::test]
async fn a_closed_dialog_stays_hidden() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.css")
        .body(Body::empty())
        .expect("request");
    let (status, css) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(css.contains(".dialog:not([open]){display:none}"));
}

/// The click that closes the menus ignores clicks inside these classes. When the markup was rebuilt
/// they were renamed and the old names stayed in the script, so every click on a menu button counted
/// as outside and closed the menu at once: the account, help and bell menus did nothing.
#[tokio::test]
async fn the_menus_close_only_on_clicks_outside_the_classes_the_page_has() {
    let Some(setup) = setup() else { return };
    let (_, html) = call(
        &setup.app,
        Request::get("/").body(Body::empty()).expect("request"),
    )
    .await;
    let (_, script) = call(
        &setup.app,
        Request::get("/assets/app.js")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    let line = script
        .lines()
        .find(|line| {
            line.contains("document.addEventListener(\"click\"") && line.contains("closeMenus")
        })
        .expect("the click handler that closes the menus");
    let selector = line
        .split("closest(\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the selector it passes to closest");
    for class in selector
        .split(',')
        .map(|part| part.trim().trim_start_matches('.'))
    {
        assert!(
            html.contains(&format!("class=\"{class}\""))
                || html.contains(&format!("{class} "))
                || html.contains(&format!(" {class}\"")),
            "the page has no element of class {class}"
        );
    }
}

/// The page links to the privacy notice and the terms only once their address is set: before that
/// the links would lead nowhere.
#[tokio::test]
async fn the_page_links_to_the_legal_texts_only_when_their_address_is_set() {
    for (legal, count) in [(None, 0), (Some("https://www.example/legal/"), 2)] {
        let Some(store) = TestCosmos::new().map(Arc::new) else {
            return;
        };
        let mut hub = Hub::new(
            Registry::empty(),
            store,
            None,
            Box::new(OffsetDateTime::now_utc),
        );
        if let Some(legal) = legal {
            hub = hub.with_legal_url(legal);
        }
        let response = router(Arc::new(hub))
            .oneshot(Request::get("/").body(Body::empty()).expect("request"))
            .await
            .expect("answer");
        let body = response.into_body().collect().await.expect("body");
        let page = String::from_utf8(body.to_bytes().to_vec()).expect("text");
        for slug in ["privacy", "terms"] {
            let href = format!("href=\"https://www.example/legal/{slug}/\"");
            assert_eq!(page.matches(&href).count(), count, "{slug}");
        }
        assert!(!page.contains("<!--legal-links-->"));
    }
}

/// The dashboard feedback of 2026-12-04: one recording toggle, no Room column, no stick id in the table,
/// and the firewall list in the Network tab.
#[tokio::test]
async fn the_dashboard_follows_the_ui_feedback() {
    let Some(setup) = setup() else { return };
    let get = |path: &'static str| Request::get(path).body(Body::empty()).expect("request");
    let (_, script) = call(&setup.app, get("/assets/app.js")).await;
    let (_, page) = call(&setup.app, get("/sticks")).await;
    assert!(page.contains(">Team</th>") && !page.contains(">Room</th>"));
    assert!(script.contains("recordingToggleHidden(stick)"));
    assert!(!script.contains("stick.stick_id.slice(0, 8)"));
    assert!(!script.contains("stick.site || \"—\""));
    let network = script.find("if (id === \"network\")").expect("network tab");
    assert!(script[network..network + 400].contains("stickSites(stick)"));
    assert!(script.contains("last.identity_required"));
    assert!(script.contains("stick.account_switched") && script.contains("data.activity"));
    assert!(script.contains("data.history"));
    assert!(script.contains("stick.network_alerts"));
    assert!(script.contains("panel.appendChild(networkAlerts(stick))"));
    // Each table pages on its own: two judges' histories must not share a page number.
    assert!(script.contains("\"history:\" + name") && script.contains("\"acct:\" + key"));
    // The alerts of one Bluetooth device and the full list page apart.
    assert!(script.contains("\"bt:\" + id") && script.contains("\"device:\" + d.address"));
}

/// The stick's submissions are one line each with an expander, and a match is not listed twice.
#[tokio::test]
async fn stick_submissions_are_compact_and_not_listed_twice() {
    let Some(setup) = setup() else { return };
    let (_, script) = call(
        &setup.app,
        Request::get("/assets/app.js")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert!(
        script.contains("subList(\"reported:\" + name") && script.contains("subList(\"activity\"")
    );
    assert!(script.contains(
        "const isMatch = (j) => j.from_stick && reported.has(j.stick_submission_id) && !j.suspect"
    ));
    assert!(script.contains("Pages visited on the judges"));
    // The contest page groups per account (suspect first) and pages the accounts, never one long list.
    assert!(
        script.contains("b.suspect - a.suspect") && script.contains("view.shown += ACCOUNT_STEP")
    );
    assert!(script.contains("submissionState(s) !== view.status"));
}

/// Saved and edited profiles are everyday editing: the overview and the admin's bell leave them out.
/// The filter matches the Hub's own wording, so a reworded entry must fail here.
#[tokio::test]
async fn profile_edits_stay_out_of_the_bell_and_the_overview() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert!(script.contains("const ROUTINE = /^((saved|edited) the profile |opened (recording|screenshot) |downloaded all recordings)/;"));
    assert!(script.contains("activity.filter((entry) => !ROUTINE.test(entry.what))"));
    // Both lists read the filtered entries, and the definition is the third mention.
    assert!(script.contains("const entries = worthTelling();"));
    assert!(script.contains("const logged = worthTelling().filter("));
    let routes = include_str!("../../src/routes/profiles.rs");
    assert!(
        routes.contains("\"saved the profile {}\"") && routes.contains("\"edited the profile {}\"")
    );
}

/// The page has no JavaScript test runner, so this only checks that the served script still holds
/// the call sites: an announcement is sent to the ticked sticks, a reply to its one stick, and the
/// old choice of recipient is gone. It does not run them.
#[tokio::test]
async fn the_script_sends_an_announcement_from_the_ticked_sticks() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert!(script.contains("sendMessage([...msg.picked], msg)"));
    assert!(script.contains("sendMessage([stick.stick_id], reply)"));
    assert!(!script.contains("msg.to"));
    // The redraw every few seconds keeps what was scrolled.
    assert!(script.contains("log.dataset.scroll") && script.contains("list.dataset.scroll"));
    // How it went is shown and spoken with the teams it is about, and stays in its organization.
    assert!(script.contains("Sending the announcement…"));
    assert!(script.contains("getElementById(\"msg-status\")"));
    assert!(script.contains("if (about) state.note = about + state.note;"));
    assert!(script.contains("if (state !== msg) { state.busy = false; render(); }"));
}

/// One button runs one action. What ends something asks first with the number of sticks, also when
/// it is retried for the sticks that did not do it.
#[tokio::test]
async fn an_action_that_ends_something_asks_first() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert!(script.contains(
        "BATCH_CONFIRM = new Set([\"shutdown\", \"unlock_screen\", \"stop_recording\"])"
    ));
    assert!(script.contains("if (BATCH_CONFIRM.has(type)) { batch.asking = type;"));
    // The buttons and the retry go through that question; only its yes and the message box do not.
    assert!(
        script.contains("() => startBatch(type)")
            && script.contains("startBatch(batch.ran.type, batch.ran.text)")
    );
    assert_eq!(script.matches("void runBatch(").count(), 3);
    // The outcome is spoken, and one that arrives after the organization changed is dropped.
    assert!(script.contains("getElementById(\"batch-status\")"));
    assert!(script.contains("if (batch.states !== states) return;"));
    // A message goes only from the box that shows it, and a retry sends what was sent.
    assert!(script.contains("batch.writing = true; render(\"batch-text\")"));
    assert!(script.contains("batch.result.queued + \" queued, \""));
    // What was sent is what a retry sends again, and only that text is cleared from the box.
    assert!(script.contains("else void runBatch(type, words);"));
    assert!(
        script.contains("const action = type === \"message\" ? { type, text: words } : { type };")
    );
    assert!(script.contains("batch.ran = { type, text: action.text, at: new Date() };"));
    assert!(script.contains(
        "batch.text.trim() === action.text) { batch.writing = false; batch.text = \"\"; }"
    ));
    // A whole firewall still on its way counts as waiting, as added sites do.
    assert!(
        script
            .contains("stick.sites_state === \"pending\" || stick.firewall.state === \"pending\"")
    );
}

/// The bell and the overview draw one list of what needs a person, by kind. The page has no
/// JavaScript test runner, so this checks the served script only.
#[tokio::test]
async fn the_script_draws_the_bell_and_the_overview_from_one_list() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert_eq!(script.matches("const items = attention();").count(), 2);
    for kind in ["blocked", "verify", "warning", "message", "offline"] {
        assert!(script.contains(&format!("add(\"{kind}\", ")), "{kind}");
    }
    // The read marks are removed at logout with the rest of what this browser kept.
    assert!(script.contains("key.startsWith(\"ck-attn:\")"));
    // Marks that storage refused are forgotten at logout too, and no warning is listed twice.
    assert!(script.contains("readFallback.clear();"));
    assert!(!script.contains("stick.warnings, stick.network_flag"));
}

/// "Flagged" means the pictures the Hub links to a firewall alert, never a guess by time. The page
/// has no JavaScript test runner, so this checks the served script only.
#[tokio::test]
async fn the_script_flags_the_recordings_an_alert_links_to() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert!(script.contains("cached.data.filter((r) => r.flagged)"));
    // Signing out closes what is open and drops a list still on its way.
    assert!(script.contains("detailDialog.close();"));
    assert!(script.contains("if (session !== sessionEnds) return;"));
    assert!(script.contains("flagged: [\"Flagged\", (r) => flagged.has(r.id)]"));
    assert!(script.contains("thumbs.clear();"));
    assert!(script.contains("() => thumbs.delete(recording.id)"));
}

/// The stick panel moves only for a click: the page is drawn again every few seconds, so a class set by the click
/// and cleared at the end of the animation drives it, and the stylesheet never plays it for a new element.
#[tokio::test]
async fn the_stick_panel_animates_from_click_flags_only() {
    let Some(setup) = setup() else { return };
    let get = |path: &'static str| Request::get(path).body(Body::empty()).expect("request");
    let (_, script) = call(&setup.app, get("/assets/app.js")).await;
    for needle in [
        "\"Expand to full screen\"",
        "\"Back to side panel\"",
        "classList.add(\"is-leaving\")",
        "classList.remove(\"is-entering\")",
        "classList.remove(\"swap-in\")",
    ] {
        assert!(script.contains(needle), "{needle}");
    }
    let (_, css) = call(&setup.app, get("/assets/app.css")).await;
    assert!(css.contains("#detail-dialog.is-entering { animation: detail-in"));
    assert!(css.contains("#detail-dialog.is-leaving { animation: detail-out"));
    // Nothing starts on `[open]` or on a created element: that would replay at every redraw.
    assert!(css.contains("#detail-dialog[open], #detail-dialog::backdrop { animation: none; }"));
    assert!(css.contains("textarea { resize: none; }"));
}

/// As above, only the served script is looked at: only the Debian image is marked "Recommended" and listed
/// first, and the retired debian-light family (still in an old manifest) shows under its own name, never recommended.
#[tokio::test]
async fn the_script_recommends_only_the_debian_image() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert!(!script.contains("debian-light\":"));
    assert!(script.contains(
        "LINUX_NAMES[image.family] || image.family.charAt(0).toUpperCase() + image.family.slice(1)"
    ));
    assert!(script.contains("const RECOMMENDED_FAMILY = \"debian\";"));
    // One image only: the newest stable Debian across hardware profiles, whatever the manifest order.
    assert!(script.contains("function pickRecommended(images) {"));
    assert!(script.contains("image.family === RECOMMENDED_FAMILY && !isDevBuild(image)"));
    assert!(script.contains("const recommended = image === recommendedImage;"));
    // The recommended image is listed first, even when another image comes before it.
    assert!(
        script.contains(".sort((a, b) => (b === recommendedImage) - (a === recommendedImage));")
    );
}

#[tokio::test]
async fn a_submission_in_another_contest_is_listed_in_the_history_as_a_suspect() {
    let Some(setup) = setup_with(Some(Arc::new(FakeJudge))) else {
        return;
    };
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("organization")
        .id;
    setup
        .store
        .put_contest(
            &organization,
            &ck_hub::Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: vec![ck_hub::Round {
                    judge: ck_hub::JudgeKind::Codeforces,
                    round_id: 2285,
                }],
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("contest");
    // Another contest the Hub follows: what the watcher kept of it is part of the history even
    // when the judge's own list does not show it.
    setup
        .store
        .put_contest(
            &organization,
            &ck_hub::Contest {
                name: "Other".to_owned(),
                default_profile_id: None,
                rounds: vec![ck_hub::Round {
                    judge: ck_hub::JudgeKind::Codeforces,
                    round_id: 99,
                }],
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("contest");
    setup
        .store
        .add_judge_submissions(
            &organization,
            "codeforces",
            &[ck_hub::JudgeSubmission {
                submission_id: Some(77),
                contest_id: 99,
                handles: vec!["Ana".to_owned()],
                problem_index: "B".to_owned(),
                submitted_at: "2026-11-12T10:40:00Z"
                    .parse::<ck_protocol::Timestamp>()
                    .expect("time")
                    .as_offset_date_time(),
            }],
            "2026-11-12T10:41:00Z"
                .parse::<ck_protocol::Timestamp>()
                .expect("time")
                .as_offset_date_time(),
        )
        .expect("kept");
    send_kind(
        &setup.app,
        1,
        EventKind::Login,
        serde_json::json!({"platform": "codeforces", "username": "ana"}),
    )
    .await;
    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(
        seen["history"][0]["contest_id"], 99,
        "kept from a followed contest"
    );
    assert_eq!(seen["history"][0]["reason"], "other_contest");
    assert_eq!(seen["history"][1]["contest_id"], 77);
    assert_eq!(seen["history"][1]["suspect"], true);
    assert_eq!(seen["history"][2]["suspect"], false);
    assert_eq!(seen["history"][2]["in_contest"], true);
    assert_eq!(seen["history_note"], serde_json::Value::Null);
}

#[tokio::test]
async fn a_judge_that_gives_no_history_says_so_instead_of_an_empty_list() {
    let Some(setup) = setup_with(Some(Arc::new(DownJudge))) else {
        return;
    };
    send_kind(
        &setup.app,
        1,
        EventKind::Login,
        serde_json::json!({"platform": "codeforces", "username": "ana"}),
    )
    .await;
    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(seen["history"].as_array().expect("history").len(), 0);
    assert!(
        seen["history_note"]
            .as_str()
            .is_some_and(|note| note.contains("could not read history for ana")),
        "{seen}"
    );
}

#[tokio::test]
async fn a_vjudge_account_only_an_account_event_names_still_gets_a_history_note() {
    let Some(setup) = setup_with(None) else {
        return;
    };
    send_kind(
        &setup.app,
        1,
        EventKind::Account,
        serde_json::json!({"kind": "login", "platform": "vjudge", "account": "ana_v"}),
    )
    .await;
    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/submissions")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert!(
        seen["vjudge"]["history_note"]
            .as_str()
            .is_some_and(|note| note.contains("could not read history for ana_v")),
        "{seen}"
    );
}

#[tokio::test]
async fn a_network_alert_and_a_name_show_on_the_stick_list() {
    let Some(setup) = setup_with(None) else {
        return;
    };
    let sent = [
        send_kind(
            &setup.app,
            1,
            EventKind::NetworkAlert,
            serde_json::json!({"what": "odd.example:443", "screenshot": "screenshot-alert-1.jpg"}),
        )
        .await,
        send_kind(
            &setup.app,
            2,
            EventKind::Name,
            serde_json::json!({"name": "Ana Pop"}),
        )
        .await,
        // Refused: an alert with no host.
        send_kind(
            &setup.app,
            3,
            EventKind::NetworkAlert,
            serde_json::json!({"what": ""}),
        )
        .await,
    ];
    assert_eq!(sent[..2], [StatusCode::OK, StatusCode::OK]);
    assert_ne!(sent[2], StatusCode::OK);
    // The limits hold: a host past 80 characters and a name past the identity rule are refused.
    let long = "h".repeat(81);
    for (seq, kind, payload) in [
        (
            4,
            EventKind::NetworkAlert,
            serde_json::json!({ "what": long }),
        ),
        (
            5,
            EventKind::Name,
            serde_json::json!({ "name": "x".repeat(200) }),
        ),
    ] {
        assert_ne!(
            send_kind(&setup.app, seq, kind, payload).await,
            StatusCode::OK
        );
    }

    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let sticks: serde_json::Value = serde_json::from_str(&text).expect("json");
    let stick = sticks
        .as_array()
        .expect("list")
        .iter()
        .find(|s| s["stick_id"] == "stick-a")
        .expect("stick-a");
    assert_eq!(stick["network_alerts"].as_array().expect("alerts").len(), 1);
    assert_eq!(stick["network_alerts"][0]["what"], "odd.example:443");
    assert_eq!(
        stick["network_alerts"][0]["screenshot"],
        "screenshot-alert-1.jpg"
    );
    assert_eq!(
        stick["network_alerts"][0].get("recording_id"),
        Some(&serde_json::Value::Null),
        "the key is there, with no picture yet"
    );
    assert_eq!(stick["reported_person"], "Ana Pop");
}

/// Sends a heartbeat of stick A carrying `connectivity` and returns the stick as the list shows it.
async fn stick_reporting(app: &Router, connectivity: serde_json::Value) -> serde_json::Value {
    let mut report: serde_json::Value =
        serde_json::from_slice(&heartbeat_body("stick-a", "boot-1", 1)).expect("json");
    report["connectivity"] = connectivity;
    let body = serde_json::to_vec(&report).expect("json");
    let signature = sign(TOKEN_A, &body);
    let (status, text) = send(app, Some("stick-a"), Some(&signature), body).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    list(app)
        .await
        .as_array()
        .expect("list")
        .iter()
        .find(|s| s["stick_id"] == "stick-a")
        .expect("stick-a")
        .clone()
}

#[tokio::test]
async fn connectivity_reaches_the_stick_view() {
    let Some(setup) = setup_with(None) else {
        return;
    };
    let stick = stick_reporting(
        &setup.app,
        serde_json::json!({
            "networks": [{"kind": "wifi", "name": "Venue", "signal_percent": 70}],
            "bluetooth": [{"address": "11:22:33:44:55:66", "connected": true}],
            "local_overrides": ["wifi"],
        }),
    )
    .await;
    let seen = &stick["last"]["connectivity"];
    assert_eq!(seen["networks"][0]["name"], "Venue");
    assert_eq!(seen["bluetooth"][0]["address"], "11:22:33:44:55:66");
    assert_eq!(seen["local_overrides"][0], "wifi");
}

/// A stick must not fill the store: an over-limit report is dropped and the heartbeat kept.
#[tokio::test]
async fn an_over_limit_connectivity_report_is_dropped_but_the_heartbeat_is_kept() {
    let Some(setup) = setup_with(None) else {
        return;
    };
    let devices: Vec<_> = (0..33)
        .map(|n| serde_json::json!({"address": format!("11:22:33:44:55:{n:02x}")}))
        .collect();
    let stick = stick_reporting(&setup.app, serde_json::json!({"bluetooth": devices})).await;
    assert_eq!(stick["last"]["seq"], 1, "the heartbeat is kept");
    assert!(stick["last"].get("connectivity").is_none());
}

/// The dropped report may hold a NUL (a value the store cannot keep): the heartbeat must still be stored.
#[tokio::test]
async fn a_connectivity_report_with_a_nul_is_dropped_but_the_heartbeat_is_kept() {
    let Some(setup) = setup_with(None) else {
        return;
    };
    let stick = stick_reporting(
        &setup.app,
        serde_json::json!({"local_overrides": ["wifi\u{0}"]}),
    )
    .await;
    assert_eq!(stick["last"]["seq"], 1, "the heartbeat is kept");
    assert!(stick["last"].get("connectivity").is_none());
}

#[tokio::test]
async fn a_bluetooth_alert_is_not_a_refused_site_on_the_stick_view() {
    let Some(setup) = setup_with(None) else {
        return;
    };
    let what = "Bluetooth: sent 64 KiB to 11:22:33:44:55:66";
    let status = send_kind(
        &setup.app,
        1,
        EventKind::NetworkAlert,
        serde_json::json!({ "what": what }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stick = list(&setup.app)
        .await
        .as_array()
        .expect("list")
        .iter()
        .find(|s| s["stick_id"] == "stick-a")
        .expect("stick-a")
        .clone();
    assert_eq!(stick["network_alerts"], serde_json::json!([]));
    assert_eq!(stick["bluetooth_alerts"][0]["what"], what);
    assert_eq!(stick["blocked_requests"], 0);
}

/// A judge that knows when one round runs: 2285, from 10:00 to 12:00 on 12 November 2026.
struct RoundJudge;

impl Judge for RoundJudge {
    fn submissions_of(
        &self,
        _contest_id: u64,
        _handle: &str,
    ) -> Result<Vec<ck_hub::JudgeSubmission>, ck_hub::CodeforcesError> {
        Ok(Vec::new())
    }

    fn round_of(
        &self,
        contest_id: u64,
    ) -> Result<Option<ck_hub::RoundWindow>, ck_hub::CodeforcesError> {
        Ok((contest_id == 2285)
            .then(|| ck_hub::RoundWindow::from_seconds(1_794_477_600, 2 * 60 * 60))
            .flatten())
    }
}

/// Forge reads both UTC boundaries. A contest with no known round has neither.
#[tokio::test]
async fn the_contest_list_says_when_each_contest_starts_and_ends() {
    let Some(setup) = setup_with(Some(Arc::new(RoundJudge))) else {
        return;
    };
    let contest = |name: &str, rounds: &[u64]| ck_hub::Contest {
        name: name.to_owned(),
        default_profile_id: None,
        rounds: rounds
            .iter()
            .map(|&round_id| ck_hub::Round {
                judge: ck_hub::JudgeKind::Codeforces,
                round_id,
            })
            .collect(),
        notice_language: None,
        starts_at: None,
        ends_at: None,
    };
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("organization");
    for (name, rounds) in [
        ("Spring", &[2285][..]),
        ("Unknown", &[99][..]),
        ("Plain", &[][..]),
    ] {
        setup
            .store
            .put_contest(&organization.id, &contest(name, rounds))
            .expect("kept");
    }
    let cookie = organizer_cookie(&setup.app).await;
    // The list never waits for a judge: the first one may lack the end times, which a later one has
    // once the Hub has asked in the background.
    let mut listed = serde_json::Value::Null;
    for _ in 0..100 {
        let request = Request::get("/api/v1/orgs/default/contests")
            .header("cookie", cookie.as_str())
            .body(Body::empty())
            .expect("request");
        let (status, text) = call(&setup.app, request).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        listed = serde_json::from_str(&text).expect("json");
        if listed[0].get("ends_at").is_some() || listed[1].get("ends_at").is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let boundary = |name: &str, field: &str| {
        listed
            .as_array()
            .expect("a list")
            .iter()
            .find(|c| c["name"] == name)
            .expect("listed")
            .get(field)
            .cloned()
    };
    assert_eq!(
        boundary("Spring", "starts_at"),
        Some(serde_json::json!("2026-11-12T10:00:00Z"))
    );
    assert_eq!(
        boundary("Spring", "ends_at"),
        Some(serde_json::json!("2026-11-12T12:00:00Z"))
    );
    for contest in ["Unknown", "Plain"] {
        assert_eq!(boundary(contest, "starts_at"), None);
        assert_eq!(boundary(contest, "ends_at"), None);
    }
}

#[tokio::test]
async fn countdown_updates_are_signed_capability_gated_and_limited_per_stick() {
    let Some(setup) = setup_with(Some(Arc::new(RoundJudge))) else {
        return;
    };
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("organization");
    setup
        .store
        .put_contest(
            &organization.id,
            &ck_hub::Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: vec![ck_hub::Round {
                    judge: ck_hub::JudgeKind::Codeforces,
                    round_id: 2285,
                }],
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("kept");
    let start = "2026-11-12T10:00:00Z".parse().expect("start");
    let end = "2026-11-12T12:00:00Z".parse().expect("end");
    let hash = ck_protocol::contest_window_sha256(start, end);
    let expected = ck_protocol::Action::SetContestWindow { start, end };
    let send_report = |seq, countdown, hash: Option<String>| {
        let mut report: Heartbeat =
            serde_json::from_slice(&heartbeat_body("stick-a", "boot-1", seq)).expect("fixture");
        if countdown {
            report
                .capabilities
                .push(ck_protocol::capability::COUNTDOWN.to_owned());
        }
        report.contest_window_sha256 = hash;
        let body = serde_json::to_vec(&report).expect("json");
        let signature = sign(TOKEN_A, &body);
        let app = &setup.app;
        async move {
            let (status, text) = send(app, Some("stick-a"), Some(&signature), body).await;
            assert_eq!(status, StatusCode::OK, "{text}");
            let value: serde_json::Value = serde_json::from_str(&text).expect("reply");
            assert_eq!(value["accepted"], seq);
            let reply: ck_protocol::HeartbeatReply =
                serde_json::from_value(value.clone()).expect("wire reply");
            if reply.commands.is_empty() {
                assert!(value.get("commands").is_none());
            }
            reply
        }
    };
    let legacy = send_report(1, false, Some("0".repeat(64))).await;
    assert_eq!(legacy.hub_time, Some(start));
    assert_eq!(legacy.commands, []);

    // Heartbeats warm the window by themselves.
    let mut seq = 2;
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let reply = send_report(seq, true, None).await;
            seq += 1;
            if let Some(command) = reply.commands.into_iter().next() {
                break command;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("expected the cached contest window");
    assert_eq!(first.command.action, expected);
    ck_crypto::verify_command(&Token::new(TOKEN_A), &first).expect("signed for this stick");

    *setup.now.lock().expect("clock") += Duration::seconds(59);
    assert_eq!(send_report(seq, true, None).await.commands, []);
    *setup.now.lock().expect("clock") += Duration::seconds(1);
    assert_eq!(send_report(seq + 1, true, Some(hash)).await.commands, []);
    let retry = send_report(seq + 2, true, Some("0".repeat(64))).await;
    assert_eq!(retry.commands.len(), 1);
    assert_eq!(retry.commands[0].command.action, expected);
    assert_ne!(retry.commands[0].command.id, first.command.id);
    assert_eq!(retry.hub_time, Some(retry.commands[0].command.issued_at));
}

#[tokio::test]
async fn an_organizer_window_overrides_a_rescheduled_gym_on_the_list_and_on_sticks() {
    let Some(setup) = setup_with(Some(Arc::new(RoundJudge))) else {
        return;
    };
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("organization");
    let window = ck_protocol::ContestWindow {
        start: "2026-11-13T10:00:00Z".parse().expect("start"),
        end: "2026-11-13T13:00:00Z".parse().expect("extended end"),
    };
    setup
        .store
        .put_profile(
            &organization.id,
            ck_hub::NewProfile {
                id: "gym".to_owned(),
                name: "Gym".to_owned(),
                settings: serde_json::json!({"contest_window": window}),
                wallpaper: None,
            },
            *setup.now.lock().expect("clock"),
        )
        .expect("profile");
    setup
        .store
        .put_contest(
            &organization.id,
            &ck_hub::Contest {
                name: "Spring".to_owned(),
                default_profile_id: Some("gym".to_owned()),
                rounds: vec![ck_hub::Round {
                    judge: ck_hub::JudgeKind::Codeforces,
                    round_id: 2285,
                }],
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("contest");
    let cookie = organizer_cookie(&setup.app).await;
    let list = || async {
        let request = Request::get("/api/v1/orgs/default/contests")
            .header("cookie", cookie.as_str())
            .body(Body::empty())
            .expect("request");
        let (status, text) = call(&setup.app, request).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        serde_json::from_str::<serde_json::Value>(&text).expect("json")
    };
    assert_eq!(
        list().await[0]["starts_at"],
        serde_json::json!(window.start)
    );
    assert_eq!(list().await[0]["ends_at"], serde_json::json!(window.end));
    let mut report: Heartbeat =
        serde_json::from_slice(&heartbeat_body("stick-a", "boot-1", 1)).expect("fixture");
    report
        .capabilities
        .push(ck_protocol::capability::COUNTDOWN.to_owned());
    let body = serde_json::to_vec(&report).expect("json");
    let signature = sign(TOKEN_A, &body);
    let (status, text) = send(&setup.app, Some("stick-a"), Some(&signature), body).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let reply: ck_protocol::HeartbeatReply = serde_json::from_str(&text).expect("wire reply");
    assert_eq!(reply.commands.len(), 1);
    assert_eq!(
        reply.commands[0].command.action,
        ck_protocol::Action::SetContestWindow {
            start: window.start,
            end: window.end,
        },
    );
}

/// A judge that answers about round 2285 only once its gate is opened, or after ten seconds.
struct Gate {
    open: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl Gate {
    fn open(&self) {
        *self.open.lock().expect("gate") = true;
        self.changed.notify_all();
    }
}

/// Opens the gate when dropped, so a failed test leaves no judge request waiting.
struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

struct GatedJudge(Arc<Gate>);

impl Judge for GatedJudge {
    fn submissions_of(
        &self,
        _contest_id: u64,
        _handle: &str,
    ) -> Result<Vec<ck_hub::JudgeSubmission>, ck_hub::CodeforcesError> {
        Ok(Vec::new())
    }

    fn round_of(
        &self,
        _contest_id: u64,
    ) -> Result<Option<ck_hub::RoundWindow>, ck_hub::CodeforcesError> {
        let open = self.0.open.lock().expect("gate");
        let _ = self
            .0
            .changed
            .wait_timeout_while(open, std::time::Duration::from_secs(10), |open| !*open)
            .expect("gate");
        Ok(ck_hub::RoundWindow::from_seconds(
            1_794_477_600,
            2 * 60 * 60,
        ))
    }
}

/// The list answers while the judge is still being asked, without the end time; once the judge has
/// answered, a later list has it.
#[tokio::test]
async fn the_contest_list_does_not_wait_for_the_judge() {
    let gate = Arc::new(Gate {
        open: Mutex::new(false),
        changed: std::sync::Condvar::new(),
    });
    let _release = OpenOnDrop(Arc::clone(&gate));
    let Some(setup) = setup_with(Some(Arc::new(GatedJudge(Arc::clone(&gate))))) else {
        return;
    };
    let organization = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("organization");
    setup
        .store
        .put_contest(
            &organization.id,
            &ck_hub::Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: vec![ck_hub::Round {
                    judge: ck_hub::JudgeKind::Codeforces,
                    round_id: 2285,
                }],
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("kept");
    let cookie = organizer_cookie(&setup.app).await;
    let list = || async {
        let request = Request::get("/api/v1/orgs/default/contests")
            .header("cookie", cookie.as_str())
            .body(Body::empty())
            .expect("request");
        let (status, text) = call(&setup.app, request).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        serde_json::from_str::<serde_json::Value>(&text).expect("json")
    };
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), list())
        .await
        .expect("the list waited for the judge");
    assert_eq!(first[0].get("ends_at"), None);
    gate.open();
    let mut later = first;
    for _ in 0..100 {
        later = list().await;
        if later[0].get("ends_at").is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        later[0].get("ends_at"),
        Some(&serde_json::json!("2026-11-12T12:00:00Z"))
    );
}

/// As above, only the served script is looked at: once a contest is over, its sticks are left out of
/// the bell and of what needs attention.
#[tokio::test]
async fn the_script_stops_notifying_about_sticks_of_an_ended_contest() {
    let Some(setup) = setup() else { return };
    let request = Request::get("/assets/app.js")
        .body(Body::empty())
        .expect("request");
    let (_, script) = call(&setup.app, request).await;
    assert!(script.contains("Date.now() > Date.parse(contest.ends_at) + QUIET_AFTER_MS"));
    // Only the contests loaded for the organization shown count, and a change of it loads them again.
    assert!(script.contains("contestsOrg === org && contests.find("));
    assert!(script.contains("if (contestsOrg !== org) contestsLoaded = false;"));
    // Contests are asked for again only while some lack their end time, and not at every poll.
    assert!(script.contains("Date.now() - contestsAt > ENDS_RETRY_MS"));
    assert!(script.contains("if (isInactive(stick) || contestOver(stick)) return [];"));
    // The sidebar counters, and the two tile filters that list what they count, leave them out too.
    assert!(
        script.contains("const live = sticks.filter((s) => !isInactive(s) && !contestOver(s));")
    );
    assert!(script.contains("filter === \"attn\" && (!needsLook(stick) || contestOver(stick))"));
    assert!(script.contains("filter === \"offline\" && (!isOffline(stick) || contestOver(stick))"));
    assert!(script.contains("const events = kept.events.filter((item) => !stickOver(item.id));"));
    assert!(script.contains("worthTelling().filter((entry) => !stickOver(entry.stick_id))"));
}

/// Outside the contest window (more than 30 min before start or after end), an offline stick's
/// overview banner shows only the muted offline duration without the red check-power advice.
#[tokio::test]
async fn the_script_mutes_offline_advice_outside_the_contest_window() {
    let Some(setup) = setup() else { return };
    let (_, script) = call(
        &setup.app,
        Request::get("/assets/app.js")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert!(script.contains("Date.now() < Date.parse(contest.starts_at) - QUIET_BEFORE_MS"));
    assert!(
        script.contains(
            "const outsideContest = (stick) => contestOver(stick) || beforeContest(stick);"
        )
    );
    assert!(script.contains("list.push(outsideContest(stick)\n      ? { text, muted: true }"));
    assert!(script.contains("if (alert && contestOver(stick) && !alert.hub_outage)"));
    assert!(script.contains("muted: \"ck-muted\""));
    assert!(script.contains("issue.muted ? \" muted\" : \"\""));
    assert!(script.contains("if (issue.fix) why.appendChild(el(\"span\", \"\", issue.fix));"));

    let (_, css) = call(
        &setup.app,
        Request::get("/assets/app.css")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert!(css.contains(".attn.ck-muted{background:var(--soft);color:var(--muted)}"));
    assert!(css.contains(
        ":root[data-look=\"classic\"] .attn.ck-muted{border-color:var(--line);background:var(--soft);color:var(--muted)}"
    ));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn jury_report_checks_organization_and_contest_and_escapes_the_html() {
    let Some(setup) = setup() else { return };
    let default = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("org");
    let private = setup
        .store
        .ensure_organization("private", "Private")
        .expect("org");
    let name = "Spring <img src=x>";
    let contest = ck_hub::Contest {
        name: name.into(),
        default_profile_id: None,
        rounds: Vec::new(),
        notice_language: None,
        starts_at: None,
        ends_at: None,
    };
    for org in [&default.id, &private.id] {
        setup.store.put_contest(org, &contest).expect("kept");
    }
    let cookie = organizer_cookie(&setup.app).await;
    let style_path = "/assets/jury-report.css";
    let req = Request::get(style_path)
        .body(Body::empty())
        .expect("request");
    let css = setup.app.clone().oneshot(req).await.expect("stylesheet");
    assert_eq!(css.status(), StatusCode::OK);
    assert_eq!(css.headers()["content-type"], "text/css; charset=utf-8");
    let bytes = css
        .into_body()
        .collect()
        .await
        .expect("stylesheet body")
        .to_bytes();
    assert!(String::from_utf8_lossy(&bytes).contains("@media print"));
    let encoded = "Spring%20%3Cimg%20src=x%3E";
    for (org, name, session, expected) in [
        ("default", encoded, None, StatusCode::UNAUTHORIZED),
        (
            "private",
            encoded,
            Some(cookie.as_str()),
            StatusCode::NOT_FOUND,
        ),
        (
            "default",
            "Unknown",
            Some(cookie.as_str()),
            StatusCode::NOT_FOUND,
        ),
        ("default", encoded, Some(cookie.as_str()), StatusCode::OK),
    ] {
        for suffix in ["report", "report.json", "report.csv", "report.pdf"] {
            let mut req = Request::get(format!("/api/v1/orgs/{org}/contests/{name}/{suffix}"));
            if let Some(session) = session {
                req = req.header("cookie", session);
            }
            let response = setup
                .app
                .clone()
                .oneshot(req.body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), expected);
            if expected != StatusCode::OK {
                continue;
            }
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            if suffix == "report" {
                assert!(
                    response.headers()["content-security-policy"]
                        .to_str()
                        .expect("CSP")
                        .contains("style-src 'self'")
                );
            }
            let body = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            if suffix == "report.pdf" {
                assert!(body.starts_with(b"%PDF-"));
                continue;
            }
            let body = std::str::from_utf8(&body).expect("text");
            if suffix == "report" {
                assert!(body.contains("Spring &lt;img src=x&gt;"));
                assert!(!body.contains("<img"));
                assert!(body.contains(&format!(r#"href="{style_path}?v="#)));
            } else if suffix == "report.csv" {
                assert!(body.starts_with("\"Row\",\"Contest\""));
            } else {
                let report: serde_json::Value = serde_json::from_str(body).expect("JSON");
                assert_eq!(report["contest"], contest.name);
                assert_eq!(report["contestants"], serde_json::json!([]));
            }
        }
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "shares seeded contest data across both report formats"
)]
async fn jury_report_scopes_a_shared_round_to_its_own_sticks_and_window() {
    let Some(setup) = setup_with(Some(Arc::new(RoundJudge))) else {
        return;
    };
    let at = time::macros::datetime!(2026-11-12 10:05 UTC);
    *setup.now.lock().expect("clock") = at;
    let org = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("org");
    for name in ["Spring", "Autumn"] {
        setup
            .store
            .put_contest(
                &org.id,
                &ck_hub::Contest {
                    name: name.into(),
                    default_profile_id: None,
                    rounds: vec![ck_hub::Round {
                        judge: ck_hub::JudgeKind::Codeforces,
                        round_id: 2285,
                    }],
                    notice_language: None,
                    starts_at: None,
                    ends_at: None,
                },
            )
            .expect("contest");
    }
    let autumn: ck_hub::Stick = serde_json::from_value(serde_json::json!({
        "stick_id": "stick-c", "token": ck_crypto::generate_stick_token().expose(),
        "contest": "Autumn", "team": "Autumn team",
    }))
    .expect("stick");
    setup.store.add_stick(&org.id, autumn).expect("stick");
    let row = |id, handle: &str, when| ck_hub::JudgeSubmission {
        submission_id: Some(id),
        contest_id: 2285,
        handles: vec![handle.into()],
        problem_index: "A".into(),
        submitted_at: when,
    };
    setup
        .store
        .add_judge_submissions(
            &org.id,
            "codeforces",
            &[
                row(800, "alice", at),
                row(900, "bob", at),
                row(901, "alice", at - Duration::hours(1)),
            ],
            at,
        )
        .expect("judge rows");
    for (seq, kind, payload) in [
        (
            1,
            EventKind::Login,
            serde_json::json!({"platform": "codeforces", "username": "alice"}),
        ),
        (
            2,
            EventKind::Submission,
            serde_json::json!({"platform": "codeforces", "username": "alice",
             "contest_id": "2285", "problem": "A", "language": "91", "accepted": true, "submission_id": 800}),
        ),
    ] {
        assert_eq!(
            send_kind(&setup.app, seq, kind, payload).await,
            StatusCode::OK
        );
    }
    let names = [ck_hub::RosterName {
        handle: "ALICE".into(),
        name: "=Alice A".into(),
        team: Some("Red".into()),
    }];
    assert!(
        setup
            .store
            .save_contest_names(&org.id, "Spring", &names)
            .expect("names")
    );
    let cookie = organizer_cookie(&setup.app).await;
    let request = Request::get("/api/v1/orgs/default/contests/Spring/report.csv")
        .header("cookie", cookie.clone())
        .body(Body::empty())
        .expect("request");
    let (status, csv) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{csv}");
    assert!(csv.contains(",\"'=Alice A\",\"Red\""), "{csv}");
    let request = Request::get("/api/v1/orgs/default/contests/Spring/report.json")
        .header("cookie", cookie.clone())
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let report: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let people = report["contestants"].as_array().expect("people");
    let rows = people
        .iter()
        .flat_map(|person| person["submissions"].as_array().expect("submissions"))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "{text}");
    assert_eq!(rows[0]["submission_id"], 800);
    assert_eq!(rows[0]["suspect"], true);
    assert!(
        rows[0]["weak_reasons"]
            .as_array()
            .expect("reasons")
            .contains(&"not_online_keyed".into())
    );
    let request = Request::get("/api/v1/orgs/default/contests/Spring/report")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, html) = call(&setup.app, request).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    assert!(html.contains("Suspect"));
    assert!(!html.contains("Matched (weak)"));
    assert!(html.contains("did not verify this event with an online boot key"));
    let sticks = people
        .iter()
        .flat_map(|person| person["sticks"].as_array().expect("sticks"))
        .map(|stick| stick["stick_id"].as_str().expect("id"))
        .collect::<Vec<_>>();
    assert!(
        sticks.contains(&"stick-a") && !sticks.contains(&"stick-c"),
        "{text}"
    );
}

fn assign_readiness_contest(
    setup: &Setup,
    now: OffsetDateTime,
    window: ck_protocol::ContestWindow,
) {
    let org = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("org");
    setup
        .store
        .put_profile(
            &org.id,
            ck_hub::NewProfile {
                id: "spring".into(),
                name: "Spring".into(),
                settings: serde_json::json!({"contest_window": window}),
                wallpaper: None,
            },
            now,
        )
        .expect("profile");
    setup
        .store
        .put_contest(
            &org.id,
            &ck_hub::Contest {
                name: "Spring".into(),
                default_profile_id: Some("spring".into()),
                rounds: Vec::new(),
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("contest");
}

#[tokio::test]
async fn readiness_uses_the_current_stick_evidence_and_masks_the_venue_address() {
    let Some(setup) = setup() else { return };
    let now = time::macros::datetime!(2026-11-12 10:05 UTC);
    *setup.now.lock().expect("clock") = now;
    let start = "2026-11-12T10:10:00Z".parse().expect("start");
    let end = "2026-11-12T12:00:00Z".parse().expect("end");
    assign_readiness_contest(&setup, now, ck_protocol::ContestWindow { start, end });

    let boot = serde_json::json!({
        "image_version": "test", "fingerprint_sha256": "a".repeat(64), "clean_shutdown": true,
        "protection": {"secure_boot": true, "verity": true, "signed_uki": true, "boot_mode": "uefi"}
    });
    let self_test = serde_json::json!({
        "trigger": "schedule", "checks": [{"name": "lang.cpp", "ok": true, "duration_ms": 5}]
    });
    for (seq, kind, payload) in [
        (1, EventKind::Boot, boot),
        (2, EventKind::SelfTest, self_test),
    ] {
        assert_eq!(
            send_kind(&setup.app, seq, kind, payload).await,
            StatusCode::OK
        );
    }
    let cookie = organizer_cookie(&setup.app).await;
    let peer = "203.0.113.91:12345"
        .parse::<std::net::SocketAddr>()
        .expect("address");
    let window_digest = ck_protocol::contest_window_sha256(start, end);
    let no_issue: &[&str] = &[];
    for (seq, hash, policy_in_force, status, expected) in [
        (1, window_digest.clone(), None, "ready", no_issue),
        (
            2,
            "c".repeat(64),
            None,
            "failing",
            &["Contest window differs from the Hub"],
        ),
        (3, window_digest.clone(), Some(true), "ready", no_issue),
        (
            4,
            window_digest,
            Some(false),
            "warning",
            &["The stick reported that its configured device controls were not applied."],
        ),
    ] {
        let mut heartbeat: Heartbeat =
            serde_json::from_slice(&heartbeat_body("stick-a", "boot-1234567890", seq))
                .expect("heartbeat");
        heartbeat.sent_at = now.into();
        heartbeat.contest_window_sha256 = Some(hash);
        heartbeat.allowed_sites_sha256 = Some(ck_protocol::allowed_sites_sha256(&[]));
        heartbeat.clock_offset_ms = Some(0);
        heartbeat.queue = Some(ck_protocol::QueueState {
            disk_free_mb: 1024,
            ..Default::default()
        });
        if let Some(policy_in_force) = policy_in_force {
            let payload = serde_json::json!({
                "trigger": "selftest", "policy_in_force": policy_in_force, "devices": []
            });
            assert_eq!(
                send_kind(&setup.app, seq, EventKind::Devices, payload).await,
                StatusCode::OK
            );
            heartbeat
                .capabilities
                .push(ck_protocol::capability::DEVICES.to_owned());
            heartbeat.devices_sha256 = Some(ck_protocol::devices_sha256(&[]));
        }
        let body = serde_json::to_vec(&heartbeat).expect("body");
        let request = Request::post("/api/v1/heartbeat")
            .extension(axum::extract::ConnectInfo(peer))
            .header(STICK_HEADER, "stick-a")
            .header(SIGNATURE_HEADER, sign(TOKEN_A, &body))
            .body(Body::from(body))
            .expect("request");
        assert_eq!(call(&setup.app, request).await.0, StatusCode::OK);
        let request = Request::get("/api/v1/orgs/default/sticks")
            .header("cookie", &cookie)
            .body(Body::empty())
            .expect("request");
        let (code, text) = call(&setup.app, request).await;
        assert_eq!(code, StatusCode::OK, "{text}");
        let sticks: Vec<serde_json::Value> = serde_json::from_str(&text).expect("JSON");
        let stick = sticks
            .iter()
            .find(|stick| stick["stick_id"] == "stick-a")
            .expect("assigned stick");
        let readiness = &stick["readiness"];
        assert_eq!(readiness["contest"], "Spring");
        assert_eq!(readiness["network"], "203.0.113.0");
        assert_eq!(readiness["status"], status, "{readiness}");
        assert_eq!(readiness["issues"], serde_json::json!(expected));
    }
}

#[tokio::test]
async fn the_names_csv_is_admin_only_checked_kept_and_survives_a_contest_save() {
    let Some(setup) = setup() else { return };
    let org = setup
        .store
        .organization_by_slug("default")
        .expect("store")
        .expect("org");
    let spring = ck_hub::Contest {
        name: "Spring".into(),
        default_profile_id: None,
        rounds: Vec::new(),
        notice_language: None,
        starts_at: None,
        ends_at: None,
    };
    setup.store.put_contest(&org.id, &spring).expect("contest");
    let viewer = organizer_cookie(&setup.app).await;
    let owner = user_cookie(&setup.app, "owner@example.org").await;
    let upload = |cookie: &str, csv: &str, contest: &str| {
        Request::put(format!("/api/v1/orgs/default/contests/{contest}/names"))
            .header("host", "hub.example.org")
            .header("origin", "https://hub.example.org")
            .header("cookie", cookie)
            .header("content-type", "application/octet-stream")
            .body(Body::from(csv.to_owned()))
            .expect("request")
    };
    let csv = "handle,name,team\nalice,=Alice A,Red\nbob,Bob B\n";
    assert_eq!(
        call(&setup.app, upload(&viewer, csv, "Spring")).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, text) = call(&setup.app, upload(&owner, "alice,A\nalice,B", "Spring")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("line 2"), "{text}");
    assert_eq!(
        call(&setup.app, upload(&owner, csv, "Nope")).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, text) = call(&setup.app, upload(&owner, csv, "Spring")).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    // Saving the contest again must not wipe the names.
    let spring = ck_hub::Contest {
        name: "Spring".into(),
        default_profile_id: None,
        rounds: Vec::new(),
        notice_language: None,
        starts_at: None,
        ends_at: None,
    };
    setup.store.put_contest(&org.id, &spring).expect("contest");
    let kept = setup.store.contest_names(&org.id, "Spring").expect("names");
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].name, "=Alice A");
    let (status, _) = call(&setup.app, upload(&owner, "", "Spring")).await;
    assert_eq!(status, StatusCode::OK);
    let cleared = setup.store.contest_names(&org.id, "Spring").expect("names");
    assert_eq!(cleared.len(), 0);
}

#[tokio::test]
async fn the_notice_language_of_a_contest_is_saved_listed_and_limited_to_the_sticks_languages() {
    let Some(setup) = setup() else { return };
    let owner = user_cookie(&setup.app, "owner@example.org").await;
    let save = |body: &str| {
        Request::put("/api/v1/orgs/default/contests/Lang")
            .header("host", "hub.example.org")
            .header("origin", "https://hub.example.org")
            .header("cookie", owner.clone())
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .expect("request")
    };
    let language = || async {
        let request = Request::get("/api/v1/orgs/default/contests")
            .header("host", "hub.example.org")
            .header("cookie", owner.clone())
            .body(Body::empty())
            .expect("request");
        let (status, text) = call(&setup.app, request).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let list: serde_json::Value = serde_json::from_str(&text).expect("json");
        list.as_array()
            .expect("a list")
            .iter()
            .find(|c| c["name"] == "Lang")
            .expect("the contest")
            .get("notice_language")
            .cloned()
    };
    // An older page that does not send it still saves.
    let (status, text) = call(
        &setup.app,
        save(r#"{"default_profile_id":null,"rounds":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    assert_eq!(language().await, None);
    let body = r#"{"default_profile_id":null,"rounds":[],"notice_language":"ro"}"#;
    assert_eq!(call(&setup.app, save(body)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(language().await, Some(serde_json::json!("ro")));
    // A save that does not mention it keeps it.
    let body = r#"{"default_profile_id":null,"rounds":[]}"#;
    assert_eq!(call(&setup.app, save(body)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(language().await, Some(serde_json::json!("ro")));
    // A code the stick has no text for, or one that is not a code, is refused and nothing changes.
    for bad in ["de", "RO", "r", "romanian", "", "r0"] {
        let body =
            format!(r#"{{"default_profile_id":null,"rounds":[],"notice_language":"{bad}"}}"#);
        let (status, text) = call(&setup.app, save(&body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {text}");
    }
    assert_eq!(language().await, Some(serde_json::json!("ro")));
    // `null` clears it back to English.
    let body = r#"{"default_profile_id":null,"rounds":[],"notice_language":null}"#;
    assert_eq!(call(&setup.app, save(body)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(language().await, None);
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "end-to-end API and contest_mode round-trip on one setup"
)]
async fn contest_times_are_saved_validated_preserved_and_follow_precedence() {
    let Some(setup) = setup_with(Some(Arc::new(RoundJudge))) else {
        return;
    };
    let owner = user_cookie(&setup.app, "owner@example.org").await;
    let save = |name: &str, body: &str| {
        Request::put(format!("/api/v1/orgs/default/contests/{name}"))
            .header("host", "hub.example.org")
            .header("origin", "https://hub.example.org")
            .header("cookie", owner.clone())
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .expect("request")
    };
    let fetch_list = || async {
        let request = Request::get("/api/v1/orgs/default/contests")
            .header("host", "hub.example.org")
            .header("cookie", owner.clone())
            .body(Body::empty())
            .expect("request");
        let (status, text) = call(&setup.app, request).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        (
            serde_json::from_str::<serde_json::Value>(&text).expect("json"),
            text,
        )
    };
    let typed_start = "2026-11-14T09:00:00Z";
    let typed_end = "2026-11-14T11:00:00Z";

    // Invalid ranges and half-specified bounds are refused without saving.
    for bad in [
        format!(r#"{{"default_profile_id":null,"rounds":[],"starts_at":"{typed_start}"}}"#),
        format!(r#"{{"default_profile_id":null,"rounds":[],"ends_at":"{typed_end}"}}"#),
        format!(
            r#"{{"default_profile_id":null,"rounds":[],"starts_at":"{typed_end}","ends_at":"{typed_end}"}}"#
        ),
        format!(
            r#"{{"default_profile_id":null,"rounds":[],"starts_at":"{typed_end}","ends_at":"{typed_start}"}}"#
        ),
    ] {
        let (status, text) = call(&setup.app, save("Private", &bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {text}");
    }

    // Valid typed times on a contest with an unknown judge round (99) are saved and exposed.
    let private_body = format!(
        r#"{{"default_profile_id":null,"rounds":[{{"judge":"codeforces","round_id":99}}],"starts_at":"{typed_start}","ends_at":"{typed_end}"}}"#
    );
    let (status, text) = call(&setup.app, save("Private", &private_body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");

    // An unrelated save that omits starts_at/ends_at keeps the stored typed times.
    let keep_body = r#"{"default_profile_id":null,"rounds":[{"judge":"codeforces","round_id":99}],"notice_language":"ro"}"#;
    let (status, text) = call(&setup.app, save("Private", keep_body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");

    let (list, _) = fetch_list().await;
    let private = list
        .as_array()
        .expect("list")
        .iter()
        .find(|c| c["name"] == "Private")
        .expect("Private");
    assert_eq!(private["starts_at"], serde_json::json!(typed_start));
    assert_eq!(private["ends_at"], serde_json::json!(typed_end));
    assert_eq!(private["window_source"], serde_json::json!("contest"));
    assert_eq!(
        private["configured_starts_at"],
        serde_json::json!(typed_start)
    );
    assert_eq!(private["configured_ends_at"], serde_json::json!(typed_end));

    // The unknown judge round with typed fallback times does not block contest_mode (not Unknown).
    // Restore the clock afterward so the owner's session cookie stays valid for the next HTTP calls.
    let initial_now = *setup.now.lock().expect("clock");
    *setup.now.lock().expect("clock") = time::macros::datetime!(2026-11-14 08:00 UTC);
    let mode = setup
        .hub
        .contest_mode(Duration::minutes(30), Duration::minutes(15))
        .expect("typed fallback keeps contest_mode known");
    *setup.now.lock().expect("clock") = initial_now;
    assert!(!mode.up);
    assert_eq!(
        mode.next_start,
        Some(time::macros::datetime!(2026-11-14 09:00 UTC))
    );

    // Contest with known judge round (2285: 2026-11-12 10:00-12:00 UTC) AND typed fallback times:
    // judge wins for effective starts_at/ends_at, while configured_* preserves the typed times.
    let public_body = format!(
        r#"{{"default_profile_id":null,"rounds":[{{"judge":"codeforces","round_id":2285}}],"starts_at":"{typed_start}","ends_at":"{typed_end}"}}"#
    );
    let (status, text) = call(&setup.app, save("Public", &public_body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    setup.hub.warm_all_rounds();
    let (list, raw_text) = fetch_list().await;
    // Ensure starts_at is not serialized twice per contest object.
    assert_eq!(
        raw_text.matches("\"starts_at\":").count(),
        2,
        "unexpected duplicate starts_at in {raw_text}"
    );
    let public = list
        .as_array()
        .expect("list")
        .iter()
        .find(|c| c["name"] == "Public")
        .expect("Public");
    assert_eq!(
        public["starts_at"],
        serde_json::json!("2026-11-12T10:00:00Z")
    );
    assert_eq!(public["ends_at"], serde_json::json!("2026-11-12T12:00:00Z"));
    assert_eq!(public["window_source"], serde_json::json!("judge"));
    assert_eq!(
        public["configured_starts_at"],
        serde_json::json!(typed_start)
    );
    assert_eq!(public["configured_ends_at"], serde_json::json!(typed_end));

    // Clearing typed times with null removes them.
    let clear_body = r#"{"default_profile_id":null,"rounds":[],"starts_at":null,"ends_at":null}"#;
    let (status, text) = call(&setup.app, save("Private", clear_body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
    let (list, _) = fetch_list().await;
    let private = list
        .as_array()
        .expect("list")
        .iter()
        .find(|c| c["name"] == "Private")
        .expect("Private");
    assert!(private.get("starts_at").is_none());
    assert!(private.get("ends_at").is_none());
    assert!(private.get("configured_starts_at").is_none());
    assert!(private.get("configured_ends_at").is_none());

    // During Public's typed window (Nov 14 09:30), contest_mode is NOT up because the judge's
    // window (Nov 12 10:00-12:00) won over the typed fallback.
    *setup.now.lock().expect("clock") = time::macros::datetime!(2026-11-14 09:30 UTC);
    let mode = setup
        .hub
        .contest_mode(Duration::minutes(30), Duration::minutes(15))
        .expect("judge window known");
    assert!(!mode.up);
}

/// The page files are kept for a year and sent gzipped on request; the page and the API are never
/// compressed or kept.
#[tokio::test]
async fn page_files_are_cacheable_and_gzipped_but_the_page_and_api_are_not() {
    use std::io::Read;
    let Some(setup) = setup() else { return };
    let get = |path: &str, encoding: Option<&str>| {
        let mut request = Request::get(path);
        if let Some(encoding) = encoding {
            request = request.header("accept-encoding", encoding);
        }
        setup
            .app
            .clone()
            .oneshot(request.body(Body::empty()).expect("request"))
    };
    let stale = get("/assets/app.js", None).await.expect("response");
    assert_eq!(stale.headers()["cache-control"], "no-cache");
    // A wrong or look-alike version is not this build's: it must be asked again.
    for query in ["?v=wrong", "?v=", "?x=1&v=wrong", "?vv=1"] {
        let other = get(&format!("/assets/app.js{query}"), None)
            .await
            .expect("response");
        assert_eq!(other.headers()["cache-control"], "no-cache", "{query}");
    }
    let html = call(
        &setup.app,
        Request::get("/").body(Body::empty()).expect("request"),
    )
    .await
    .1;
    let start = html.find("/assets/app.js?v=").expect("versioned link");
    let app_js = &html[start..start + html[start..].find('"').expect("end")];
    let plain = get(app_js, None).await.expect("response");
    assert_eq!(
        plain.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(plain.headers()["vary"], "Accept-Encoding");
    assert!(plain.headers().get("content-encoding").is_none());
    let version = app_js.split_once('?').expect("query").1;
    for path in ["/assets/app.js", "/assets/app.css", "/favicon.svg"] {
        let path = &format!("{path}?{version}");
        let packed = get(path, Some("br, gzip;q=0.8")).await.expect("response");
        assert_eq!(packed.headers()["content-encoding"], "gzip", "{path}");
        assert_eq!(
            packed.headers()["cache-control"],
            "public, max-age=31536000, immutable"
        );
        let bytes = packed.into_body().collect().await.expect("body").to_bytes();
        let mut text = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_end(&mut text)
            .expect("gunzip");
        let again = get(path, None).await.expect("response");
        let want = again.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(text, want.to_vec(), "{path}");
    }
    let refused = get("/assets/app.js", Some("gzip;q=0"))
        .await
        .expect("response");
    assert!(refused.headers().get("content-encoding").is_none());
    let cookie = organizer_cookie(&setup.app).await;
    let api = setup
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/orgs/default/contests")
                .header("accept-encoding", "gzip")
                .header("cookie", cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(api.status(), StatusCode::OK);
    assert!(api.headers().get("content-encoding").is_none());
    assert!(
        api.headers()["cache-control"]
            .to_str()
            .expect("text")
            .contains("no-store")
    );
    let page = get("/", Some("gzip")).await.expect("response");
    assert!(page.headers().get("content-encoding").is_none());
    assert_eq!(page.headers()["cache-control"], "no-store");
    let html = call(
        &setup.app,
        Request::get("/").body(Body::empty()).expect("request"),
    )
    .await
    .1;
    assert!(
        html.contains("<script defer src=\"/assets/app.js?v="),
        "{html}"
    );
    assert!(!html.contains("@v"));
}

/// The Hub is a signed-in dashboard: no search engine may list it.
#[tokio::test]
async fn search_engines_are_told_not_to_index_the_hub() {
    let Some(setup) = setup() else { return };
    for path in ["/", "/healthz", "/robots.txt", "/api/v1/nothing"] {
        let response = setup
            .app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(
            response.headers()["x-robots-tag"],
            "noindex, nofollow",
            "{path}"
        );
    }
    let (status, robots) = call(
        &setup.app,
        Request::get("/robots.txt")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(robots, "User-agent: *\nDisallow: /\n");
    let (_, html) = call(
        &setup.app,
        Request::get("/").body(Body::empty()).expect("request"),
    )
    .await;
    assert!(html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
}
