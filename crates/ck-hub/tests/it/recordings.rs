//! Recordings a stick uploads: the chunked, resumable upload, who may start and watch, the limits
//! and the clean-up of expired files.

use std::fs;
use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{
    CHUNK_BYTES, Hub, MAX_CHUNKS_PER_MINUTE, MemoryBlobs, PasswordCost, Registry, Role, router,
};
use ck_protocol::{SIGNATURE_HEADER, STICK_HEADER, Token};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

struct Setup {
    dir: TempDir,
    app: Router,
    hub: Arc<Hub>,
    store: Arc<TestCosmos>,
    blobs: Arc<MemoryBlobs>,
    now: Arc<Mutex<OffsetDateTime>>,
}

fn setup(with_storage: bool) -> Option<Setup> {
    setup_with(with_storage, |blobs| blobs)
}

fn setup_with(
    with_storage: bool,
    wrap: impl FnOnce(Arc<MemoryBlobs>) -> Arc<dyn ck_hub::Blobs>,
) -> Option<Setup> {
    setup_configured(with_storage, wrap, |hub, _| hub)
}

fn setup_configured(
    with_storage: bool,
    wrap: impl FnOnce(Arc<MemoryBlobs>) -> Arc<dyn ck_hub::Blobs>,
    configure: impl FnOnce(Hub, &dyn ck_hub::Store) -> Hub,
) -> Option<Setup> {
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
    let blobs = Arc::new(MemoryBlobs::default());
    let mut hub = Hub::new(registry, store.clone(), None, clock).with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    if with_storage {
        hub = hub.with_recordings(wrap(blobs.clone()), 30);
    }
    let hub = configure(hub, store.as_ref());
    for email in ["owner@example.org", "viewer@example.org"] {
        hub.create_user(email, PASSWORD).expect("a user");
    }
    hub.create_organization("default", "Default", "owner@example.org")
        .expect("an organization");
    hub.add_member("default", "viewer@example.org", Role::Viewer)
        .expect("a viewer");
    let hub = Arc::new(hub);
    Some(Setup {
        dir,
        app: router(Arc::clone(&hub)),
        hub,
        store,
        blobs,
        now,
    })
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value, Option<String>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .map(|v| v.to_str().expect("text").to_owned());
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        location,
    )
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

fn sign(token: &str, body: &[u8]) -> String {
    ck_crypto::sign(&Token::new(token), body)
}

fn sha(bytes: &[u8]) -> String {
    ck_crypto::sha256_hex(bytes)
}

/// Some bytes that differ from place to place, so a chunk in the wrong place is noticed.
fn bytes_of(size: usize) -> Vec<u8> {
    (0..size)
        .map(|i| u8::try_from(i % 251).expect("fits"))
        .collect()
}

async fn start(
    app: &Router,
    stick: &str,
    token: &str,
    file: &str,
    data: &[u8],
) -> (StatusCode, Value) {
    let body = json!({
        "file": file, "kind": "video", "size": data.len(), "sha256": sha(data),
        "started_at": "2026-11-18T10:15:00Z", "duration_s": 600
    })
    .to_string();
    let request = Request::post("/api/v1/recordings")
        .header(STICK_HEADER, stick)
        .header(SIGNATURE_HEADER, sign(token, body.as_bytes()))
        .body(Body::from(body))
        .expect("request");
    let (status, json, _) = call(app, request).await;
    (status, json)
}

async fn status_of(app: &Router, stick: &str, token: &str, id: &str) -> (StatusCode, Value) {
    let request = Request::get(format!("/api/v1/recordings/{id}"))
        .header(STICK_HEADER, stick)
        .header(
            SIGNATURE_HEADER,
            sign(token, format!("ck-recording-status\n{id}").as_bytes()),
        )
        .body(Body::empty())
        .expect("request");
    let (status, json, _) = call(app, request).await;
    (status, json)
}

async fn chunk(
    app: &Router,
    stick: &str,
    token: &str,
    id: &str,
    index: u32,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let digest = sha(bytes);
    let signed = format!("ck-recording-chunk\n{id}\n{index}\n{digest}");
    let request = Request::put(format!("/api/v1/recordings/{id}/chunks/{index}"))
        .header(STICK_HEADER, stick)
        .header(SIGNATURE_HEADER, sign(token, signed.as_bytes()))
        .header("x-ck-chunk-sha256", digest)
        .body(Body::from(bytes.to_vec()))
        .expect("request");
    let (status, json, _) = call(app, request).await;
    (status, json)
}

async fn complete(app: &Router, stick: &str, token: &str, id: &str) -> (StatusCode, Value) {
    let request = Request::post(format!("/api/v1/recordings/{id}/complete"))
        .header(STICK_HEADER, stick)
        .header(
            SIGNATURE_HEADER,
            sign(token, format!("ck-recording-complete\n{id}").as_bytes()),
        )
        .body(Body::empty())
        .expect("request");
    let (status, json, _) = call(app, request).await;
    (status, json)
}

#[tokio::test]
async fn a_scoped_recording_can_finish_during_its_day_of_grace() {
    let Some(setup) = setup(true) else { return };
    let path = setup.dir.path().join("registry.json");
    let mut registry: Value =
        serde_json::from_slice(&fs::read(&path).expect("fixture registry")).expect("json");
    let expiry = *setup.now.lock().expect("clock");
    let utc = |instant: OffsetDateTime| {
        instant
            .format(&time::format_description::well_known::Rfc3339)
            .expect("utc")
    };
    let mut scoped = registry["sticks"][0].clone();
    scoped["stick_id"] = json!("scoped-stick");
    scoped["token"] = json!("a-distinct-scoped-stick-secret");
    scoped["credential_scope"] = json!({
        "contest_id": "2042", "valid_from": utc(expiry - Duration::hours(2)), "valid_until": utc(expiry),
    });
    registry["sticks"]
        .as_array_mut()
        .expect("sticks")
        .push(scoped);
    fs::write(path, registry.to_string()).expect("scoped registry");
    let app = &setup.app;
    let stick = "scoped-stick";
    let token = "a-distinct-scoped-stick-secret";
    let bytes = bytes_of(100);
    *setup.now.lock().expect("clock") = expiry - Duration::hours(3);
    assert_eq!(
        start(app, stick, token, "finish.mkv", &bytes).await.0,
        StatusCode::UNAUTHORIZED
    );
    *setup.now.lock().expect("clock") = expiry;
    let (status, begun) = start(app, stick, token, "finish.mkv", &bytes).await;
    assert_eq!(status, StatusCode::OK);
    let id = begun["id"].as_str().expect("recording ID");
    assert_eq!(status_of(app, stick, token, id).await.0, StatusCode::OK);
    assert_eq!(
        chunk(app, stick, token, id, 0, &bytes).await.0,
        StatusCode::OK
    );
    *setup.now.lock().expect("clock") = expiry + Duration::hours(24) - Duration::seconds(1);
    assert_eq!(complete(app, stick, token, id).await.0, StatusCode::OK);
    *setup.now.lock().expect("clock") = expiry + Duration::hours(24);
    assert_eq!(
        status_of(app, stick, token, id).await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// A file of two chunks and a bit, uploaded in full.
async fn upload_whole(s: &Setup, file: &str) -> (String, Vec<u8>) {
    let data = bytes_of(2 * CHUNK_BYTES + 1000);
    let (status, started) = start(&s.app, "stick-a", "token-of-stick-a", file, &data).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let id = started["id"].as_str().expect("id").to_owned();
    for (index, part) in data.chunks(CHUNK_BYTES).enumerate() {
        let (status, answer) = chunk(
            &s.app,
            "stick-a",
            "token-of-stick-a",
            &id,
            u32::try_from(index).expect("small"),
            part,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let (status, done) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["complete"], true);
    (id, data)
}

#[tokio::test]
async fn a_file_uploaded_in_chunks_is_stored_whole_and_listed() {
    let Some(s) = setup(true) else { return };
    let (id, data) = upload_whole(&s, "screen-1.mkv").await;
    let blob = s.blobs.names();
    assert_eq!(blob.len(), 1);
    assert!(blob[0].ends_with(&format!("/stick-a/{id}")), "{blob:?}");
    assert_eq!(s.blobs.get(&blob[0]).expect("stored"), data);

    let viewer = cookie(&s.app, "viewer@example.org").await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/recordings")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (status, list, _) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list[0]["file"], "screen-1.mkv");
    assert_eq!(list[0]["complete"], true);
    assert_eq!(list[0]["chunks_total"], 3);
    assert_eq!(list[0]["size"], data.len());
}

#[tokio::test]
async fn an_interrupted_upload_resumes_where_it_stopped() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(2 * CHUNK_BYTES + 1000);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "cut.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let parts: Vec<&[u8]> = data.chunks(CHUNK_BYTES).collect();
    chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, parts[0]).await;

    // The stick lost its connection and starts again: the same file is the same upload.
    let (_, again) = start(&s.app, "stick-a", "token-of-stick-a", "cut.mkv", &data).await;
    assert_eq!(again["id"], id.as_str());
    assert_eq!(again["next_chunk"], 1);
    let (_, status) = status_of(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(status["next_chunk"], 1);

    // A repeated chunk is accepted and changes nothing; one too far ahead is refused with the
    // place to continue from.
    let (code, repeat) = chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, parts[0]).await;
    assert_eq!(
        (code, repeat["next_chunk"].as_u64()),
        (StatusCode::OK, Some(1))
    );
    let (code, ahead) = chunk(&s.app, "stick-a", "token-of-stick-a", &id, 2, parts[2]).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(ahead["next_chunk"], 1);
    // Completing with a chunk missing says where to go on.
    let (code, early) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(early["next_chunk"], 1);

    chunk(&s.app, "stick-a", "token-of-stick-a", &id, 1, parts[1]).await;
    chunk(&s.app, "stick-a", "token-of-stick-a", &id, 2, parts[2]).await;
    let (code, done) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!((code, &done["complete"]), (StatusCode::OK, &json!(true)));
    let name = &s.blobs.names()[0];
    assert_eq!(s.blobs.get(name).expect("stored"), data);
    // Completing again changes nothing.
    let (code, _) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::OK);
}

#[tokio::test]
async fn a_bad_signature_a_bad_hash_or_a_wrong_size_is_refused() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 10);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "x.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();

    // Stick B's secret does not sign for stick A, and a made-up secret signs for nobody.
    let (code, _) = chunk(
        &s.app,
        "stick-a",
        "token-of-stick-b",
        &id,
        0,
        &data[..CHUNK_BYTES],
    )
    .await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let (code, _) = start(&s.app, "stick-a", "wrong", "y.mkv", &data).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);

    // A chunk that is not what its hash says.
    let digest = sha(&data[..CHUNK_BYTES]);
    let signed = format!("ck-recording-chunk\n{id}\n0\n{digest}");
    let request = Request::put(format!("/api/v1/recordings/{id}/chunks/0"))
        .header(STICK_HEADER, "stick-a")
        .header(
            SIGNATURE_HEADER,
            sign("token-of-stick-a", signed.as_bytes()),
        )
        .header("x-ck-chunk-sha256", digest)
        .body(Body::from(vec![0_u8; CHUNK_BYTES]))
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::BAD_REQUEST);

    // A signature for another chunk number does not carry over.
    let digest = sha(&data[..CHUNK_BYTES]);
    let signed = format!("ck-recording-chunk\n{id}\n1\n{digest}");
    let request = Request::put(format!("/api/v1/recordings/{id}/chunks/0"))
        .header(STICK_HEADER, "stick-a")
        .header(
            SIGNATURE_HEADER,
            sign("token-of-stick-a", signed.as_bytes()),
        )
        .header("x-ck-chunk-sha256", digest)
        .body(Body::from(data[..CHUNK_BYTES].to_vec()))
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::UNAUTHORIZED);

    // A short chunk where a full one is needed.
    let (code, _) = chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, &data[..1000]).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(s.blobs.names(), Vec::<String>::new());
}

#[tokio::test]
async fn a_chunk_over_the_limit_is_refused_before_it_is_read() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 10);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "big.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let (code, _) = chunk(
        &s.app,
        "stick-a",
        "token-of-stick-a",
        &id,
        0,
        &bytes_of(CHUNK_BYTES + 2),
    )
    .await;
    assert_eq!(code, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_stick_cannot_touch_another_sticks_recording() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(100);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "mine.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let (code, _) = status_of(&s.app, "stick-b", "token-of-stick-b", &id).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _) = chunk(&s.app, "stick-b", "token-of-stick-b", &id, 0, &data).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _) = complete(&s.app, "stick-b", "token-of-stick-b", &id).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_file_name_size_and_open_upload_limits_hold() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(100);
    for bad in ["../etc/passwd", ".hidden", "", "a b.mkv"] {
        let (code, _) = start(&s.app, "stick-a", "token-of-stick-a", bad, &data).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{bad}");
    }
    // The same name with other content is a conflict, not a second upload.
    start(&s.app, "stick-a", "token-of-stick-a", "same.mkv", &data).await;
    let (code, _) = start(
        &s.app,
        "stick-a",
        "token-of-stick-a",
        "same.mkv",
        &bytes_of(101),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    // Three open uploads at most.
    start(&s.app, "stick-a", "token-of-stick-a", "two.mkv", &data).await;
    start(&s.app, "stick-a", "token-of-stick-a", "three.mkv", &data).await;
    let (code, _) = start(&s.app, "stick-a", "token-of-stick-a", "four.mkv", &data).await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
    // A file past the limit.
    let body =
        json!({"file": "huge.mkv", "kind": "video", "size": 3_u64 << 30, "sha256": "a".repeat(64)})
            .to_string();
    let request = Request::post("/api/v1/recordings")
        .header(STICK_HEADER, "stick-b")
        .header(SIGNATURE_HEADER, sign("token-of-stick-b", body.as_bytes()))
        .body(Body::from(body))
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn upload_calls_have_a_budget_of_their_own_that_resets_each_minute() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(100);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "busy.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    for _ in 0..MAX_CHUNKS_PER_MINUTE {
        let (code, _) = status_of(&s.app, "stick-a", "token-of-stick-a", &id).await;
        if code == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
    }
    let (code, _) = status_of(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
    // The next minute starts the count again.
    *s.now.lock().expect("clock") += Duration::seconds(61);
    let (code, _) = status_of(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::OK);
}

/// The whole answer of a request: status, headers and bytes.
async fn fetch(
    app: &Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.expect("body").to_bytes();
    (parts.status, parts.headers, bytes.to_vec())
}

#[cfg(feature = "cosmos-emulator")]
fn encrypted_setup() -> Option<Setup> {
    use base64::Engine;
    setup_configured(
        true,
        |blobs| blobs,
        |hub, store| {
            let legacy = store
                .create_organization("existing", "Existing")
                .expect("legacy organization")
                .expect("new slug");
            assert!(
                store
                    .organization_data_key(&legacy.id)
                    .expect("look up legacy key")
                    .is_none()
            );
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).expect("test KEK");
            let key = base64::engine::general_purpose::STANDARD.encode(bytes);
            hub.with_emulator_session_key(ck_hub::SecretBox::from_base64(&key).expect("key"))
        },
    )
}

#[cfg(feature = "cosmos-emulator")]
fn recipient_request(slug: &str, cookie: &str) -> Request<Body> {
    Request::get(format!("/api/v1/orgs/{slug}/data-recipient"))
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request")
}

#[cfg(feature = "cosmos-emulator")]
#[tokio::test]
async fn concurrent_first_recipient_requests_share_the_key_of_an_existing_organization() {
    let Some(s) = encrypted_setup() else { return };
    s.hub
        .add_member("existing", "owner@example.org", Role::Owner)
        .expect("owner of existing organization");
    let owner = cookie(&s.app, "owner@example.org").await;
    let (first, second) = tokio::join!(
        call(&s.app, recipient_request("existing", &owner)),
        call(&s.app, recipient_request("existing", &owner)),
    );
    assert_eq!(first.0, StatusCode::OK);
    assert!(
        first.1["data_recipient"]
            .as_str()
            .expect("recipient")
            .starts_with("age1")
    );
    assert_eq!(second, first);
    assert_eq!(
        call(&s.app, recipient_request("existing", &owner)).await,
        first
    );
}

#[cfg(feature = "cosmos-emulator")]
#[tokio::test]
async fn encrypted_snapshots_stay_ciphertext_until_an_organization_member_views_them() {
    let Some(s) = encrypted_setup() else { return };
    s.hub
        .create_user("other@example.org", PASSWORD)
        .expect("other owner");
    s.hub
        .create_organization("other", "Other", "other@example.org")
        .expect("other organization");
    let owner = cookie(&s.app, "owner@example.org").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let other = cookie(&s.app, "other@example.org").await;
    let (status, found, _) = call(&s.app, recipient_request("default", &owner)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        found,
        call(&s.app, recipient_request("default", &owner)).await.1
    );
    assert_eq!(found.as_object().expect("public fields").len(), 1);
    assert_eq!(
        call(&s.app, recipient_request("default", &viewer)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, foreign, _) = call(&s.app, recipient_request("other", &other)).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(found, foreign);
    #[allow(deprecated)] // The settings contract returns a classic X25519 age recipient.
    let recipient: age::x25519::Recipient = found["data_recipient"]
        .as_str()
        .expect("recipient")
        .parse()
        .expect("age key");
    let plaintext = b"\xFF\xD8\xFF\xE0 private screenshot pixels";
    let ciphertext = age::encrypt(&recipient, plaintext).expect("encrypt");
    let stick = "stick-a";
    let token = "token-of-stick-a";
    let start = json!({
        "file": "private.jpg", "kind": "snapshot", "size": ciphertext.len(), "sha256": sha(&ciphertext),
    }).to_string();
    let request = Request::post("/api/v1/recordings")
        .header(STICK_HEADER, stick)
        .header(SIGNATURE_HEADER, sign(token, start.as_bytes()))
        .body(Body::from(start))
        .expect("request");
    let (status, recording, _) = call(&s.app, request).await;
    assert_eq!(status, StatusCode::OK);
    let id = recording["id"].as_str().expect("recording id");
    assert_eq!(
        chunk(&s.app, stick, token, id, 0, &ciphertext).await.0,
        StatusCode::OK
    );
    assert_eq!(complete(&s.app, stick, token, id).await.0, StatusCode::OK);
    let names = s.blobs.names();
    assert_eq!(names.len(), 1);
    assert_eq!(s.blobs.get(&names[0]).expect("stored bytes"), ciphertext);

    let view = |slug: &str, cookie: &str| {
        Request::get(format!("/api/v1/orgs/{slug}/recordings/{id}/view"))
            .header("cookie", cookie)
            .body(Body::empty())
            .expect("request")
    };
    assert_eq!(
        call(&s.app, view("other", &other)).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, headers, body) = fetch(&s.app, view("default", &viewer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/jpeg");
    assert_eq!(body, plaintext);
    let archive = Request::get("/api/v1/orgs/default/sticks/stick-a/recordings/archive")
        .header("cookie", viewer)
        .body(Body::empty())
        .expect("request");
    let (status, _, body) = fetch(&s.app, archive).await;
    assert_eq!(status, StatusCode::OK);
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("archive");
    let mut file = zip.by_index(0).expect("snapshot");
    assert!(file.name().expect("name").ends_with("private.jpg"));
    let mut clear = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut clear).expect("archive bytes");
    assert_eq!(clear, plaintext);
}

#[tokio::test]
async fn organizers_watch_through_the_hub_and_only_their_own() {
    let Some(s) = setup(true) else { return };
    let (id, data) = upload_whole(&s, "watch.mkv").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;

    let request = Request::get(format!("/api/v1/orgs/default/recordings/{id}/view"))
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (code, headers, body) = fetch(&s.app, request).await;
    assert_eq!(code, StatusCode::OK);
    // The bytes come from the Hub itself: no redirect, no storage address anywhere.
    assert!(headers.get("location").is_none());
    assert_eq!(body, data);
    assert_eq!(headers["content-type"], "video/x-matroska");
    assert!(
        headers["content-disposition"]
            .to_str()
            .expect("text")
            .starts_with("inline")
    );
    assert!(
        headers["content-security-policy"]
            .to_str()
            .expect("text")
            .contains("sandbox")
    );

    let request = Request::get(format!(
        "/api/v1/orgs/default/recordings/{id}/view?download=1"
    ))
    .header("cookie", &viewer)
    .body(Body::empty())
    .expect("request");
    let (_, headers, _) = fetch(&s.app, request).await;
    assert!(
        headers["content-disposition"]
            .to_str()
            .expect("text")
            .starts_with("attachment")
    );

    // No login, no file; and an unknown or incomplete recording has none.
    let request = Request::get(format!("/api/v1/orgs/default/recordings/{id}/view"))
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::UNAUTHORIZED);
    let request = Request::get("/api/v1/orgs/default/recordings/nothing/view")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::NOT_FOUND);
    let data = bytes_of(100);
    let (_, open) = start(&s.app, "stick-a", "token-of-stick-a", "open.mkv", &data).await;
    let request = Request::get(format!(
        "/api/v1/orgs/default/recordings/{}/view",
        open["id"].as_str().expect("id")
    ))
    .header("cookie", &viewer)
    .body(Body::empty())
    .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::NOT_FOUND);

    // Who watched is in the log, once for the two opens of the same file, and a miss is not.
    let owner = cookie(&s.app, "owner@example.org").await;
    let request = Request::get("/api/v1/orgs/default/activity")
        .header("cookie", &owner)
        .body(Body::empty())
        .expect("request");
    let log = call(&s.app, request).await.1;
    let opened: Vec<_> = log
        .as_array()
        .expect("list")
        .iter()
        .filter(|entry| entry["what"] == format!("opened recording {id}"))
        .collect();
    assert_eq!(opened.len(), 1, "{log}");
    assert_eq!(opened[0]["actor"], "viewer@example.org");
}

#[tokio::test]
async fn expired_recordings_and_abandoned_uploads_are_removed_with_their_bytes() {
    let Some(s) = setup(true) else { return };
    let (_, _) = upload_whole(&s, "old.mkv").await;
    let data = bytes_of(100);
    let (_, abandoned) = start(&s.app, "stick-a", "token-of-stick-a", "lost.mkv", &data).await;
    let lost = abandoned["id"].as_str().expect("id").to_owned();
    chunk(&s.app, "stick-a", "token-of-stick-a", &lost, 0, &data).await;
    assert_eq!(s.hub.purge_recordings().expect("purge"), 0);

    // Past the abandoned-upload age the unfinished one goes; the complete one stays 30 days.
    *s.now.lock().expect("clock") += Duration::days(4);
    assert_eq!(s.hub.purge_recordings().expect("purge"), 1);
    assert_eq!(s.blobs.names().len(), 1);
    *s.now.lock().expect("clock") += Duration::days(27);
    assert_eq!(s.hub.purge_recordings().expect("purge"), 1);
    assert_eq!(s.blobs.names(), Vec::<String>::new());
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/recordings")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (_, after, _) = call(&s.app, request).await;
    assert_eq!(after, json!([]));
}

#[tokio::test]
async fn without_storage_the_routes_do_not_exist() {
    let Some(s) = setup(false) else { return };
    let (code, _) = start(
        &s.app,
        "stick-a",
        "token-of-stick-a",
        "x.mkv",
        &bytes_of(10),
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_an_archived_stick_removes_its_recording_files_from_storage() {
    let Some(s) = setup(true) else { return };
    upload_whole(&s, "one.mkv").await;
    upload_whole(&s, "two.mkv").await;
    assert_eq!(s.blobs.names().len(), 2);
    let owner = cookie(&s.app, "owner@example.org").await;
    let send = |method: &'static str, path: &'static str, body: Body| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", &owner)
            .header("content-type", "application/json")
            .body(body)
            .expect("request");
        call(&s.app, request)
    };

    // A stick that is not archived cannot be deleted, and its files stay.
    let stick = "/api/v1/orgs/default/sticks/stick-a";
    assert_eq!(
        send("DELETE", stick, Body::empty()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(s.blobs.names().len(), 2);

    let archive = "/api/v1/orgs/default/sticks/stick-a/archive";
    let days = Body::from(json!({ "days": 7 }).to_string());
    assert_eq!(send("POST", archive, days).await.0, StatusCode::NO_CONTENT);
    // An archived stick uploads nothing more, and keeps what it has until it is deleted.
    let (status, _) = start(
        &s.app,
        "stick-a",
        "token-of-stick-a",
        "three.mkv",
        &bytes_of(100),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(s.blobs.names().len(), 2);

    assert_eq!(
        send("DELETE", stick, Body::empty()).await.0,
        StatusCode::NO_CONTENT
    );
    assert!(s.blobs.names().is_empty(), "{:?}", s.blobs.names());
}

#[tokio::test]
async fn an_unsigned_chunk_is_refused_before_its_body_is_read() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 10);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "big.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let big = bytes_of(CHUNK_BYTES + 2);
    let digest = sha(&big);
    let request = Request::put(format!("/api/v1/recordings/{id}/chunks/0"))
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, "00")
        .header("x-ck-chunk-sha256", digest)
        .body(Body::from(big))
        .expect("request");
    let (code, _, _) = call(&s.app, request).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_duration_the_database_cannot_keep_is_a_bad_request() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(10);
    let body = json!({
        "file": "a.mkv", "kind": "video", "size": data.len(), "sha256": sha(&data),
        "duration_s": u64::MAX
    })
    .to_string();
    let request = Request::post("/api/v1/recordings")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign("token-of-stick-a", body.as_bytes()))
        .body(Body::from(body))
        .expect("request");
    let (code, _, _) = call(&s.app, request).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
}

/// A body whose bytes never arrive.
struct Stalled;

impl http_body::Body for Stalled {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Pending
    }
}

#[tokio::test(start_paused = true)]
async fn a_chunk_body_that_never_arrives_times_out_and_frees_its_slot() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 10);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "slow.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let digest = sha(&data[..CHUNK_BYTES]);
    let signed = format!("ck-recording-chunk\n{id}\n0\n{digest}");
    // More stalled uploads than there are slots: a slot that was not given back would block the
    // later ones for good.
    for _ in 0..12 {
        let request = Request::put(format!("/api/v1/recordings/{id}/chunks/0"))
            .header(STICK_HEADER, "stick-a")
            .header(
                SIGNATURE_HEADER,
                sign("token-of-stick-a", signed.as_bytes()),
            )
            .header("x-ck-chunk-sha256", digest.clone())
            .body(Body::new(Stalled))
            .expect("request");
        let (code, _, _) = call(&s.app, request).await;
        assert_eq!(code, StatusCode::REQUEST_TIMEOUT);
    }
    // The slot is free again: a real chunk goes through.
    let (code, _) = chunk(
        &s.app,
        "stick-a",
        "token-of-stick-a",
        &id,
        0,
        &data[..CHUNK_BYTES],
    )
    .await;
    assert_eq!(code, StatusCode::OK);
}

#[tokio::test]
async fn a_stick_s_recordings_come_as_one_zip_for_members_only() {
    let Some(s) = setup(true) else { return };
    let (_, data) = upload_whole(&s, "one.mkv").await;
    upload_whole(&s, "two.mkv").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let path = "/api/v1/orgs/default/sticks/stick-a/recordings/archive";

    let request = Request::get(path)
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (code, headers, body) = fetch(&s.app, request).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/zip");
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("a zip");
    assert_eq!(zip.len(), 2);
    let mut names: Vec<String> = zip
        .file_names()
        .map(|name| name.expect("a name").into_owned())
        .collect();
    names.sort();
    assert!(
        names[0].ends_with("one.mkv") && names[1].ends_with("two.mkv"),
        "{names:?}"
    );
    let mut inside = Vec::new();
    std::io::Read::read_to_end(&mut zip.by_name(&names[0]).expect("file"), &mut inside)
        .expect("read");
    assert_eq!(inside, data);

    let request = Request::get(path).body(Body::empty()).expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::UNAUTHORIZED);
    let request = Request::get("/api/v1/orgs/default/sticks/stick-b/recordings/archive")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    assert_eq!(call(&s.app, request).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_unreadable_recording_is_noted_in_the_zip_instead_of_ending_it() {
    let Some(s) = setup(true) else { return };
    // It claims to be age ciphertext but is not: opening it fails for every viewer.
    let bad = [b"age-encryption.org/v1\n".as_slice(), b"not a header"].concat();
    let (status, started) = start(&s.app, "stick-a", "token-of-stick-a", "bad.mkv", &bad).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let id = started["id"].as_str().expect("id").to_owned();
    let (status, answer) = chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, &bad).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        complete(&s.app, "stick-a", "token-of-stick-a", &id).await.0,
        StatusCode::OK
    );
    let (_, data) = upload_whole(&s, "good.mkv").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let request = Request::get("/api/v1/orgs/default/sticks/stick-a/recordings/archive")
        .header("cookie", &viewer)
        .body(Body::empty())
        .expect("request");
    let (code, _, body) = fetch(&s.app, request).await;
    assert_eq!(code, StatusCode::OK);
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("a zip");
    let names: Vec<String> = zip
        .file_names()
        .map(|name| name.expect("a name").into_owned())
        .collect();
    assert!(
        names.iter().any(|n| n.ends_with("bad.mkv.unreadable.txt")),
        "{names:?}"
    );
    let good = names
        .iter()
        .find(|n| n.ends_with("good.mkv"))
        .expect("good file");
    let mut inside = Vec::new();
    std::io::Read::read_to_end(&mut zip.by_name(good).expect("file"), &mut inside).expect("read");
    assert_eq!(inside, data);
}

/// Body that signals when first polled (meaning `check_chunk_sender` and `CHUNKS` slot acquisition
/// already succeeded) and then waits until `release` fires before failing the stream.
struct ControlledBody {
    started: Option<tokio::sync::oneshot::Sender<()>>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl http_body::Body for ControlledBody {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        if let Some(tx) = self.started.take() {
            let _ = tx.send(());
        }
        match Future::poll(std::pin::Pin::new(&mut self.release), cx) {
            std::task::Poll::Ready(_) => {
                std::task::Poll::Ready(Some(Err(std::io::Error::other("released"))))
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

fn stalled_chunk_request(
    stick: &str,
    token: &str,
    id: &str,
    index: u32,
    digest: &str,
) -> Request<Body> {
    let signed = format!("ck-recording-chunk\n{id}\n{index}\n{digest}");
    Request::put(format!("/api/v1/recordings/{id}/chunks/{index}"))
        .header(STICK_HEADER, stick)
        .header(SIGNATURE_HEADER, sign(token, signed.as_bytes()))
        .header("x-ck-chunk-sha256", digest)
        .body(Body::new(Stalled))
        .expect("request")
}

async fn spawn_in_flight_chunk(
    app: &Router,
    id: &str,
    digest: &str,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<StatusCode>,
) {
    let signed = format!("ck-recording-chunk\n{id}\n0\n{digest}");
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let request = Request::put(format!("/api/v1/recordings/{id}/chunks/0"))
        .header(STICK_HEADER, "stick-a")
        .header(
            SIGNATURE_HEADER,
            sign("token-of-stick-a", signed.as_bytes()),
        )
        .header("x-ck-chunk-sha256", digest)
        .body(Body::new(ControlledBody {
            started: Some(started_tx),
            release: release_rx,
        }))
        .expect("request");
    let app = app.clone();
    let handle = tokio::spawn(async move { app.oneshot(request).await.expect("res").status() });
    started_rx.await.expect("in flight");
    (release_tx, handle)
}

#[tokio::test]
async fn chunk_sender_checks_bounds_completion_and_per_stick_inflight_limit_before_slot() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 10);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "bounds.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let digest = sha(&data[..CHUNK_BYTES]);

    // Unknown upload id and out-of-range chunk index are rejected immediately without reading body.
    assert_eq!(
        call(
            &s.app,
            stalled_chunk_request("stick-a", "token-of-stick-a", "unknown-id", 0, &digest)
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &s.app,
            stalled_chunk_request("stick-a", "token-of-stick-a", &id, 2, &digest)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // Hold 2 in-flight chunk uploads for stick-a; a 3rd for stick-a is refused with 429 before
    // acquiring CHUNKS, while stick-b can still upload freely.
    let (release_first, handle_first) = spawn_in_flight_chunk(&s.app, &id, &digest).await;
    let (release_second, handle_second) = spawn_in_flight_chunk(&s.app, &id, &digest).await;
    assert_eq!(
        call(
            &s.app,
            stalled_chunk_request("stick-a", "token-of-stick-a", &id, 0, &digest)
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );

    let b_data = bytes_of(100);
    let (_, b_started) = start(&s.app, "stick-b", "token-of-stick-b", "b.mkv", &b_data).await;
    let b_id = b_started["id"].as_str().expect("id").to_owned();
    assert_eq!(
        chunk(&s.app, "stick-b", "token-of-stick-b", &b_id, 0, &b_data)
            .await
            .0,
        StatusCode::OK
    );

    let _ = release_first.send(());
    let _ = release_second.send(());
    let _ = handle_first.await;
    let _ = handle_second.await;

    // Once released, stick-a can finish and complete the upload; a further chunk is refused.
    assert_eq!(
        chunk(
            &s.app,
            "stick-a",
            "token-of-stick-a",
            &id,
            0,
            &data[..CHUNK_BYTES]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        chunk(
            &s.app,
            "stick-a",
            "token-of-stick-a",
            &id,
            1,
            &data[CHUNK_BYTES..]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        complete(&s.app, "stick-a", "token-of-stick-a", &id).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &s.app,
            stalled_chunk_request("stick-a", "token-of-stick-a", &id, 0, &digest)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn complete_upload_refuses_missing_or_mismatched_staged_blocks() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 100);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "check.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();

    assert_eq!(
        chunk(
            &s.app,
            "stick-a",
            "token-of-stick-a",
            &id,
            0,
            &data[..CHUNK_BYTES]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        chunk(
            &s.app,
            "stick-a",
            "token-of-stick-a",
            &id,
            1,
            &data[CHUNK_BYTES..]
        )
        .await
        .0,
        StatusCode::OK
    );

    // Overwrite block 1 in staged storage with wrong size and verify complete_upload refuses it.
    let (token, _) = s.hub.login("owner@example.org", PASSWORD).expect("login");
    let org_id = s
        .hub
        .access(&token, "default", Role::Owner)
        .expect("access")
        .organization
        .id;
    let blob = format!("{org_id}/stick-a/{id}");
    ck_hub::Blobs::put_block(s.blobs.as_ref(), &blob, &ck_hub::block_id(1), &[0_u8; 5])
        .expect("tamper staged block");
    let (code, body) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");

    // Delete all staged blocks and verify complete_upload catches missing chunks despite next_chunk.
    ck_hub::Blobs::delete(s.blobs.as_ref(), &blob).expect("delete staged blocks");
    let (code, body) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["next_chunk"], 0);
}

#[tokio::test]
async fn complete_upload_finishes_when_the_blob_was_committed_but_the_record_was_not() {
    let Some(s) = setup(true) else { return };
    let data = bytes_of(CHUNK_BYTES + 100);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "retry.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    for (index, part) in [&data[..CHUNK_BYTES], &data[CHUNK_BYTES..]]
        .into_iter()
        .enumerate()
    {
        let index = u32::try_from(index).expect("small");
        assert_eq!(
            chunk(&s.app, "stick-a", "token-of-stick-a", &id, index, part)
                .await
                .0,
            StatusCode::OK
        );
    }
    // The first completion committed the blob and then lost the record update: nothing is staged any more.
    let (token, _) = s.hub.login("owner@example.org", PASSWORD).expect("login");
    let org_id = s
        .hub
        .access(&token, "default", Role::Owner)
        .expect("access")
        .organization
        .id;
    let blob = format!("{org_id}/stick-a/{id}");
    let ids = [ck_hub::block_id(0), ck_hub::block_id(1)];
    ck_hub::Blobs::commit(s.blobs.as_ref(), &blob, &ids, "video/x-matroska").expect("commit");
    let (code, body) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["complete"], true, "{body}");
}

/// Opens the gate when the test ends, also by a failed assertion, so no blocked write keeps the runtime from stopping.
struct OpenOnDrop(Arc<GatedBlobs>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        *self.0.open.lock().expect("gate") = true;
        self.0.opened.notify_all();
    }
}

/// Holds every block write until the gate opens, and counts how many have started.
struct GatedBlobs {
    inner: Arc<MemoryBlobs>,
    open: Mutex<bool>,
    opened: std::sync::Condvar,
    started: std::sync::atomic::AtomicUsize,
}

impl ck_hub::Blobs for GatedBlobs {
    fn upload_storage_available(&self) -> bool {
        self.inner.upload_storage_available()
    }

    fn put_block(&self, blob: &str, block_id: &str, bytes: &[u8]) -> Result<(), ck_hub::BlobError> {
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut open = self.open.lock().expect("gate");
        while !*open {
            open = self.opened.wait(open).expect("gate");
        }
        drop(open);
        self.inner.put_block(blob, block_id, bytes)
    }
    fn commit(
        &self,
        blob: &str,
        ids: &[String],
        content_type: &str,
    ) -> Result<(), ck_hub::BlobError> {
        self.inner.commit(blob, ids, content_type)
    }
    fn delete(&self, blob: &str) -> Result<(), ck_hub::BlobError> {
        self.inner.delete(blob)
    }
    fn open(&self, blob: &str) -> Result<Box<dyn std::io::Read + Send>, ck_hub::BlobError> {
        self.inner.open(blob)
    }
    fn staged_blocks(
        &self,
        blob: &str,
    ) -> Result<std::collections::HashMap<String, u64>, ck_hub::BlobError> {
        self.inner.staged_blocks(blob)
    }
    fn committed_size(&self, blob: &str) -> Result<Option<u64>, ck_hub::BlobError> {
        self.inner.committed_size(blob)
    }
}

#[tokio::test]
async fn a_dropped_request_keeps_its_stick_slot_until_the_write_returns() {
    let gate = Arc::new(std::sync::OnceLock::new());
    let Some(s) = setup_with(true, {
        let gate = Arc::clone(&gate);
        move |inner| {
            let blobs = Arc::new(GatedBlobs {
                inner,
                open: Mutex::new(false),
                opened: std::sync::Condvar::new(),
                started: std::sync::atomic::AtomicUsize::new(0),
            });
            gate.set(Arc::clone(&blobs)).ok();
            blobs
        }
    }) else {
        return;
    };
    let gate = gate.get().expect("gate").clone();
    let _open_at_end = OpenOnDrop(Arc::clone(&gate));
    let data = bytes_of(CHUNK_BYTES + 10);
    let (_, started) = start(&s.app, "stick-a", "token-of-stick-a", "drop.mkv", &data).await;
    let id = started["id"].as_str().expect("id").to_owned();
    let part = data[..CHUNK_BYTES].to_vec();

    let mut writes = Vec::new();
    for _ in 0..2 {
        let (app, id, part) = (s.app.clone(), id.clone(), part.clone());
        writes.push(tokio::spawn(async move {
            chunk(&app, "stick-a", "token-of-stick-a", &id, 0, &part).await
        }));
    }
    while gate.started.load(std::sync::atomic::Ordering::SeqCst) < 2 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The clients go away; the writes cannot be aborted and still run.
    for write in &writes {
        write.abort();
    }
    for write in writes {
        let _ = write.await;
    }
    assert_eq!(
        chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, &part)
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS,
        "a dropped request freed the slot of a write that is still running"
    );
    *gate.open.lock().expect("gate") = true;
    gate.opened.notify_all();
    for _ in 0..100 {
        if chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, &part)
            .await
            .0
            == StatusCode::OK
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the slots were never released");
}

async fn start_of(
    app: &Router,
    kind: &str,
    file: &str,
    size: usize,
    sha256: &str,
) -> (StatusCode, Value) {
    let body = json!({ "file": file, "kind": kind, "size": size, "sha256": sha256 }).to_string();
    let request = Request::post("/api/v1/recordings")
        .header(STICK_HEADER, "stick-a")
        .header(SIGNATURE_HEADER, sign("token-of-stick-a", body.as_bytes()))
        .body(Body::from(body))
        .expect("request");
    let (status, json, _) = call(app, request).await;
    (status, json)
}

#[tokio::test]
async fn an_evidence_log_is_accepted_but_not_an_unknown_kind_or_an_oversize_one() {
    let Some(s) = setup(true) else { return };
    let data = b"line\n";
    let (status, started) = start_of(&s.app, "log", "boot-1.log", data.len(), &sha(data)).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let id = started["id"].as_str().expect("id");
    let (status, _) = chunk(&s.app, "stick-a", "token-of-stick-a", id, 0, data).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = complete(&s.app, "stick-a", "token-of-stick-a", id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        start_of(&s.app, "audio", "a.wav", 5, &sha(data)).await.0,
        StatusCode::BAD_REQUEST
    );
    let big = usize::try_from(ck_hub::MAX_LOG_BYTES).expect("fits") + 1;
    assert_eq!(
        start_of(&s.app, "log", "boot-2.log", big, &sha(data))
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[cfg(feature = "cosmos-emulator")]
mod evidence_view {
    use super::*;
    use base64::Engine;

    async fn upload(s: &Setup, kind: &str, file: &str, data: &[u8]) -> String {
        let (status, started) = start_of(&s.app, kind, file, data.len(), &sha(data)).await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = started["id"].as_str().expect("id").to_owned();
        let (status, _) = chunk(&s.app, "stick-a", "token-of-stick-a", &id, 0, data).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = complete(&s.app, "stick-a", "token-of-stick-a", &id).await;
        assert_eq!(status, StatusCode::OK);
        id
    }

    /// The lines as the stick writes them: base64 of an age blob, each naming the hash of the line before.
    #[allow(deprecated)] // The settings contract uses the classic age X25519 recipient.
    fn lines(recipient: &age::x25519::Recipient, items: &[(&str, Value)]) -> Vec<String> {
        let mut prev = String::new();
        let mut out = Vec::new();
        for (kind, item) in items {
            let plain = json!({ "prev_sha256": prev, "at": "2026-12-10T10:00:00Z", "kind": kind, "item": item });
            let blob = age::encrypt(recipient, plain.to_string().as_bytes()).expect("encrypt");
            let line = base64::engine::general_purpose::STANDARD.encode(blob);
            prev = sha(line.as_bytes());
            out.push(line);
        }
        out
    }

    fn file_of(lines: &[String]) -> Vec<u8> {
        (lines.join("\n") + "\n").into_bytes()
    }

    #[allow(deprecated)] // The settings contract uses the classic age X25519 recipient.
    async fn recipient_of(s: &Setup, owner: &str) -> age::x25519::Recipient {
        let (_, found, _) = call(&s.app, recipient_request("default", owner)).await;
        found["data_recipient"]
            .as_str()
            .expect("recipient")
            .parse()
            .expect("age key")
    }

    async fn evidence(s: &Setup, slug: &str, cookie: &str) -> (StatusCode, Value) {
        let request = Request::get(format!("/api/v1/orgs/{slug}/sticks/stick-a/evidence"))
            .header("cookie", cookie)
            .body(Body::empty())
            .expect("request");
        let (status, json, _) = call(&s.app, request).await;
        (status, json)
    }

    #[tokio::test]
    async fn the_log_opens_for_admins_with_the_chain_checked_and_each_look_recorded() {
        let Some(s) = encrypted_setup() else { return };
        s.hub
            .create_user("other@example.org", PASSWORD)
            .expect("other owner");
        s.hub
            .create_organization("other", "Other", "other@example.org")
            .expect("other organization");
        let owner = cookie(&s.app, "owner@example.org").await;
        let viewer = cookie(&s.app, "viewer@example.org").await;
        let other = cookie(&s.app, "other@example.org").await;
        let recipient = recipient_of(&s, &owner).await;
        let picture = age::encrypt(&recipient, b"\xFF\xD8\xFF\xE0 pixels").expect("encrypt");
        let picture_id = upload(&s, "snapshot", "shot-1.jpg", &picture).await;
        let log = file_of(&lines(
            &recipient,
            &[
                ("note", json!({ "text": "hello" })),
                (
                    "screenshot",
                    json!({ "file": "shot-1.jpg", "sha256": sha(&picture) }),
                ),
                ("alert", json!({ "what": "blocked" })),
            ],
        ));
        upload(&s, "log", "boot-1.log", &log).await;
        assert!(
            !s.blobs.names().iter().any(|n| {
                s.blobs
                    .get(n)
                    .is_some_and(|bytes| bytes.windows(5).any(|w| w == b"hello"))
            }),
            "no plaintext in storage"
        );

        let (status, found) = evidence(&s, "default", &owner).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found[0]["chain_ok"], true, "{found}");
        assert_eq!(found[0]["items"][0]["item"]["text"], "hello");
        assert_eq!(found[0]["items"][1]["picture"], picture_id);
        assert_eq!(found[0]["items"].as_array().expect("items").len(), 3);
        // A viewer, the other organization's owner and another organization's slug see nothing.
        assert_eq!(
            evidence(&s, "default", &viewer).await.0,
            StatusCode::FORBIDDEN
        );
        assert_ne!(evidence(&s, "default", &other).await.0, StatusCode::OK);
        assert_eq!(evidence(&s, "other", &other).await.0, StatusCode::NOT_FOUND);
        let request = Request::get("/api/v1/orgs/default/sticks/stick-a/recordings")
            .header("cookie", &viewer)
            .body(Body::empty())
            .expect("request");
        let (_, listed, _) = call(&s.app, request).await;
        assert!(!listed.to_string().contains("boot-1.log"), "{listed}");
        let request = Request::get("/api/v1/orgs/default/activity")
            .header("cookie", &owner)
            .body(Body::empty())
            .expect("request");
        let (_, activity, _) = call(&s.app, request).await;
        assert_eq!(
            activity
                .to_string()
                .matches("viewed the evidence of")
                .count(),
            1,
            "{activity}"
        );
    }

    #[tokio::test]
    async fn a_dropped_line_and_a_line_for_another_key_are_reported() {
        let Some(s) = encrypted_setup() else { return };
        let owner = cookie(&s.app, "owner@example.org").await;
        let recipient = recipient_of(&s, &owner).await;
        #[allow(deprecated)] // The settings contract uses the classic age X25519 recipient.
        let stranger = age::x25519::Identity::generate().to_public();
        let items = [
            ("note", json!({ "text": "one" })),
            ("note", json!({ "text": "two" })),
            ("note", json!({ "text": "three" })),
        ];
        let mut dropped = lines(&recipient, &items);
        dropped.remove(1);
        upload(&s, "log", "dropped.log", &file_of(&dropped)).await;
        let mut foreign = lines(&recipient, &items);
        foreign[1] = lines(&stranger, &items)[1].clone();
        upload(&s, "log", "foreign.log", &file_of(&foreign)).await;
        let (status, found) = evidence(&s, "default", &owner).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        let by_file = |name: &str| {
            found
                .as_array()
                .expect("logs")
                .iter()
                .find(|l| l["file"] == name)
                .expect("log")
                .clone()
        };
        let dropped = by_file("dropped.log");
        assert_eq!(dropped["chain_ok"], false);
        assert!(
            dropped["problem"]
                .as_str()
                .expect("problem")
                .contains("line 2")
        );
        let foreign = by_file("foreign.log");
        assert_eq!(foreign["chain_ok"], false);
        assert_eq!(foreign["items"].as_array().expect("items").len(), 2);
        assert!(!foreign.to_string().contains("two"));
    }

    async fn put_evidence(
        s: &Setup,
        cookie: Option<&str>,
        org: &str,
        stick: &str,
        file: &str,
        sha_header: &str,
        data: &[u8],
    ) -> StatusCode {
        let mut request =
            Request::put(format!("/api/v1/orgs/{org}/sticks/{stick}/evidence/{file}"))
                .header("content-type", "application/octet-stream")
                .header("x-ck-file-sha256", sha_header);
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let request = request.body(Body::from(data.to_vec())).expect("request");
        call(&s.app, request).await.0
    }

    struct Evidence {
        s: Setup,
        owner: String,
        viewer: String,
        other: String,
        picture: Vec<u8>,
        log: Vec<u8>,
    }

    async fn evidence_setup() -> Option<Evidence> {
        let s = encrypted_setup()?;
        s.hub
            .create_user("other@example.org", PASSWORD)
            .expect("other owner");
        s.hub
            .create_organization("other", "Other", "other@example.org")
            .expect("other organization");
        let owner = cookie(&s.app, "owner@example.org").await;
        let viewer = cookie(&s.app, "viewer@example.org").await;
        let other = cookie(&s.app, "other@example.org").await;
        let recipient = recipient_of(&s, &owner).await;
        let picture = age::encrypt(&recipient, b"\xFF\xD8\xFF\xE0 pixels").expect("encrypt");
        let log = file_of(&lines(
            &recipient,
            &[
                ("note", json!({ "text": "hello" })),
                (
                    "screenshot",
                    json!({ "file": "boot-9-shot.jpg", "sha256": sha(&picture) }),
                ),
            ],
        ));
        Some(Evidence {
            s,
            owner,
            viewer,
            other,
            picture,
            log,
        })
    }

    #[tokio::test]
    async fn evidence_uploaded_by_the_wrong_person_or_with_the_wrong_content_is_refused() {
        let Some(Evidence {
            s,
            owner,
            viewer,
            other,
            log,
            ..
        }) = evidence_setup().await
        else {
            return;
        };
        // Nobody, a viewer, and a person who is not a member write nothing.
        let hash = sha(&log);
        for (who, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(viewer.as_str()), StatusCode::FORBIDDEN),
            (Some(other.as_str()), StatusCode::NOT_FOUND),
        ] {
            let status =
                put_evidence(&s, who, "default", "stick-a", "boot-9.log", &hash, &log).await;
            assert_eq!(status, expected);
        }
        let plain: &[u8] = b"\xFF\xD8\xFF\xE0 plain";
        let wrong_hash = sha(b"x");
        let log = log.as_slice();
        let empty = sha(b"");
        // (who, organization, stick, file, hash, bytes, expected)
        let cases = [
            // Another organization's own admin may not reach a stick that is not theirs; nor an unknown stick.
            (
                other.as_str(),
                "other",
                "stick-a",
                "boot-9.log",
                &hash,
                log,
                StatusCode::NOT_FOUND,
            ),
            (
                owner.as_str(),
                "default",
                "stick-z",
                "boot-9.log",
                &hash,
                log,
                StatusCode::NOT_FOUND,
            ),
            // Bad content: a wrong hash, a wrong kind of file, a plain picture, an empty file, a bad name.
            (
                owner.as_str(),
                "default",
                "stick-a",
                "boot-9.log",
                &wrong_hash,
                log,
                StatusCode::BAD_REQUEST,
            ),
            (
                owner.as_str(),
                "default",
                "stick-a",
                "boot-9.mkv",
                &hash,
                log,
                StatusCode::BAD_REQUEST,
            ),
            (
                owner.as_str(),
                "default",
                "stick-a",
                "p.jpg",
                &sha(plain),
                plain,
                StatusCode::BAD_REQUEST,
            ),
            (
                owner.as_str(),
                "default",
                "stick-a",
                "e.log",
                &empty,
                &[],
                StatusCode::BAD_REQUEST,
            ),
        ];
        for (who, org, stick, file, hash, data, expected) in cases {
            let status = put_evidence(&s, Some(who), org, stick, file, hash, data).await;
            assert_eq!(status, expected, "{file} in {org}");
        }
        assert_eq!(
            put_evidence(
                &s,
                Some(&owner),
                "default",
                "stick-a",
                ".hidden.log",
                &hash,
                log
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        let (_, nothing) = evidence(&s, "default", &owner).await;
        assert_eq!(nothing.as_array().expect("list").len(), 0, "{nothing}");
    }

    #[tokio::test]
    async fn an_admin_uploads_a_log_and_a_picture_read_off_a_stick_once() {
        let Some(Evidence {
            s,
            owner,
            picture,
            log,
            ..
        }) = evidence_setup().await
        else {
            return;
        };
        let hash = sha(&log);
        let recipient = recipient_of(&s, &owner).await;
        // The right call is kept, and the same call again changes nothing.
        let shot = "boot-9-shot.jpg";
        for _ in 0..2 {
            assert_eq!(
                put_evidence(
                    &s,
                    Some(&owner),
                    "default",
                    "stick-a",
                    shot,
                    &sha(&picture),
                    &picture
                )
                .await,
                StatusCode::OK
            );
            assert_eq!(
                put_evidence(
                    &s,
                    Some(&owner),
                    "default",
                    "stick-a",
                    "boot-9.log",
                    &hash,
                    &log
                )
                .await,
                StatusCode::OK
            );
        }
        // The same name with other content is a conflict.
        let changed = file_of(&lines(&recipient, &[("note", json!({ "text": "other" }))]));
        assert_eq!(
            put_evidence(
                &s,
                Some(&owner),
                "default",
                "stick-a",
                "boot-9.log",
                &sha(&changed),
                &changed
            )
            .await,
            StatusCode::CONFLICT
        );
        // Too big a log is refused before anything is kept.
        let big = vec![b'a'; usize::try_from(ck_hub::MAX_LOG_BYTES).expect("fits") + 1];
        assert_eq!(
            put_evidence(
                &s,
                Some(&owner),
                "default",
                "stick-a",
                "big.log",
                &sha(&big),
                &big
            )
            .await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let (status, found) = evidence(&s, "default", &owner).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found.as_array().expect("logs").len(), 1, "{found}");
        assert_eq!(found[0]["chain_ok"], true, "{found}");
        assert_eq!(found[0]["items"].as_array().expect("items").len(), 2);
        assert!(found[0]["items"][1]["picture"].is_string(), "{found}");
        // Each upload is in the activity log with the file name and who sent it.
        let request = Request::get("/api/v1/orgs/default/activity")
            .header("cookie", &owner)
            .body(Body::empty())
            .expect("request");
        let log = call(&s.app, request).await.1.to_string();
        assert!(
            log.contains("uploaded the evidence file boot-9.log"),
            "{log}"
        );
        assert!(log.contains("owner@example.org"), "{log}");
    }

    #[tokio::test]
    async fn a_log_over_one_chunk_and_one_the_stick_left_half_started_are_both_kept() {
        let Some(Evidence { s, owner, .. }) = evidence_setup().await else {
            return;
        };
        // More than one chunk: the blocks must come back in order, byte for byte.
        let big = bytes_of(CHUNK_BYTES + 12_345);
        let hash = sha(&big);
        for _ in 0..2 {
            let status = put_evidence(
                &s,
                Some(&owner),
                "default",
                "stick-a",
                "big.log",
                &hash,
                &big,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        assert!(
            s.blobs
                .names()
                .iter()
                .any(|n| s.blobs.get(n).is_some_and(|bytes| bytes == big)),
            "the stored file is the file that was sent"
        );
        // The stick started this upload before it lost the network and sent no chunk: the hash proves the
        // content, so the admin's upload finishes it instead of being refused.
        let half = b"half\n";
        let (status, started) = start_of(&s.app, "log", "half.log", half.len(), &sha(half)).await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let status = put_evidence(
            &s,
            Some(&owner),
            "default",
            "stick-a",
            "half.log",
            &sha(half),
            half,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, found) = evidence(&s, "default", &owner).await;
        let files: Vec<_> = found
            .as_array()
            .expect("logs")
            .iter()
            .map(|l| l["file"].as_str().expect("file"))
            .collect();
        assert!(
            files.contains(&"big.log") && files.contains(&"half.log"),
            "{found}"
        );
    }

    #[tokio::test]
    async fn hostile_log_content_is_reported_and_the_readable_lines_are_kept() {
        let Some(s) = encrypted_setup() else { return };
        let owner = cookie(&s.app, "owner@example.org").await;
        let recipient = recipient_of(&s, &owner).await;
        let good = lines(&recipient, &[("note", json!({ "text": "kept" }))]);
        // Not base64, an age blob holding no JSON, and valid JSON of the wrong shape.
        let blob = |plain: &[u8]| {
            base64::engine::general_purpose::STANDARD
                .encode(age::encrypt(&recipient, plain).expect("encrypt"))
        };
        let mut mixed = good.clone();
        mixed.push("!!! not base64 !!!".to_owned());
        mixed.push(blob(b"\xff\xfe not json"));
        mixed.push(blob(br#"{"unexpected": true}"#));
        upload(&s, "log", "hostile.log", &file_of(&mixed)).await;
        // Bytes that are not UTF-8 at all.
        upload(&s, "log", "binary.log", &[0xff, 0xfe, 0x00, 0x80, b'\n']).await;
        let (status, found) = evidence(&s, "default", &owner).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        let by_file = |name: &str| {
            found
                .as_array()
                .expect("logs")
                .iter()
                .find(|l| l["file"] == name)
                .expect("log")
                .clone()
        };
        let hostile = by_file("hostile.log");
        assert_eq!(hostile["chain_ok"], false);
        assert_eq!(hostile["items"].as_array().expect("items").len(), 1);
        assert!(hostile.to_string().contains("kept"));
        assert!(
            hostile["problem"]
                .as_str()
                .expect("problem")
                .contains("Line 2")
        );
        let binary = by_file("binary.log");
        assert_eq!(binary["chain_ok"], false);
        assert_eq!(binary["problem"], "The file is not text.");
    }

    #[tokio::test]
    #[allow(deprecated)] // The settings contract uses the classic age X25519 recipient.
    #[allow(clippy::too_many_lines)] // One scenario: accept, extend, then each refusal.
    async fn a_newer_valid_evidence_log_replaces_the_old_one_and_invalid_ones_are_rejected() {
        let Some(s) = encrypted_setup() else { return };
        let owner = cookie(&s.app, "owner@example.org").await;
        let recipient = recipient_of(&s, &owner).await;

        // First line of boot-live.log.
        let one = lines(&recipient, &[("note", json!({ "text": "first" }))]);
        let one_bytes = file_of(&one);
        upload(&s, "log", "boot-live.log", &one_bytes).await;

        // Append a validly chained second line.
        let prev = sha(one[0].as_bytes());
        let plain2 = json!({
            "prev_sha256": prev,
            "at": "2026-12-10T10:15:00Z",
            "kind": "note",
            "item": { "text": "second" }
        });
        let line2 = base64::engine::general_purpose::STANDARD
            .encode(age::encrypt(&recipient, plain2.to_string().as_bytes()).expect("encrypt"));
        let two_bytes = file_of(&[one[0].clone(), line2.clone()]);

        // Stick chunked upload accepts the strictly longer valid extension.
        let (status, started) = start_of(
            &s.app,
            "log",
            "boot-live.log",
            two_bytes.len(),
            &sha(&two_bytes),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let id = started["id"].as_str().expect("id");
        let (status, _) = chunk(&s.app, "stick-a", "token-of-stick-a", id, 0, &two_bytes).await;
        assert_eq!(status, StatusCode::OK);
        let (status, done) = complete(&s.app, "stick-a", "token-of-stick-a", id).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["complete"], true);

        let (_, found) = evidence(&s, "default", &owner).await;
        let logs = found.as_array().expect("logs");
        assert_eq!(logs.len(), 1, "{found}");
        assert_eq!(logs[0]["chain_ok"], true);
        assert_eq!(logs[0]["items"].as_array().expect("items").len(), 2);

        // Shorter/older snapshot is refused with 409 Conflict.
        let (status, _) = start_of(
            &s.app,
            "log",
            "boot-live.log",
            one_bytes.len(),
            &sha(&one_bytes),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Equal size with different hash is refused with 409 Conflict.
        let mut flipped = two_bytes.clone();
        flipped[0] ^= 0x01;
        let (status, _) = start_of(
            &s.app,
            "log",
            "boot-live.log",
            flipped.len(),
            &sha(&flipped),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Longer snapshot that is NOT a prefix of the accepted log is refused on complete.
        let other = file_of(&lines(
            &recipient,
            &[
                ("note", json!({ "text": "rewritten-1" })),
                ("note", json!({ "text": "rewritten-2" })),
                ("note", json!({ "text": "rewritten-3" })),
            ],
        ));
        assert!(other.len() > two_bytes.len());
        let (status, started) =
            start_of(&s.app, "log", "boot-live.log", other.len(), &sha(&other)).await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let bad_id = started["id"].as_str().expect("id");
        let (status, _) = chunk(&s.app, "stick-a", "token-of-stick-a", bad_id, 0, &other).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = complete(&s.app, "stick-a", "token-of-stick-a", bad_id).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Longer snapshot with a broken hash chain is refused on complete.
        let bad_chain_plain = json!({
            "prev_sha256": "0000",
            "at": "2026-12-10T10:30:00Z",
            "kind": "note",
            "item": { "text": "broken" }
        });
        let bad_line = base64::engine::general_purpose::STANDARD.encode(
            age::encrypt(&recipient, bad_chain_plain.to_string().as_bytes()).expect("encrypt"),
        );
        let broken_bytes = file_of(&[one[0].clone(), line2.clone(), bad_line]);
        let (status, started) = start_of(
            &s.app,
            "log",
            "boot-live.log",
            broken_bytes.len(),
            &sha(&broken_bytes),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let bad_id = started["id"].as_str().expect("id");
        let (status, _) = chunk(
            &s.app,
            "stick-a",
            "token-of-stick-a",
            bad_id,
            0,
            &broken_bytes,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = complete(&s.app, "stick-a", "token-of-stick-a", bad_id).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Admin PUT upload accepts a valid third line and rejects shorter/invalid ones.
        let prev2 = sha(line2.as_bytes());
        let plain3 = json!({
            "prev_sha256": prev2,
            "at": "2026-12-10T10:30:00Z",
            "kind": "note",
            "item": { "text": "third" }
        });
        let line3 = base64::engine::general_purpose::STANDARD
            .encode(age::encrypt(&recipient, plain3.to_string().as_bytes()).expect("encrypt"));
        let three_bytes = file_of(&[one[0].clone(), line2, line3]);
        assert_eq!(
            put_evidence(
                &s,
                Some(&owner),
                "default",
                "stick-a",
                "boot-live.log",
                &sha(&one_bytes),
                &one_bytes,
            )
            .await,
            StatusCode::CONFLICT
        );
        assert_eq!(
            put_evidence(
                &s,
                Some(&owner),
                "default",
                "stick-a",
                "boot-live.log",
                &sha(&three_bytes),
                &three_bytes,
            )
            .await,
            StatusCode::OK
        );

        let (_, found) = evidence(&s, "default", &owner).await;
        assert_eq!(found.as_array().expect("logs").len(), 1);
        assert_eq!(found[0]["chain_ok"], true);
        assert_eq!(found[0]["items"].as_array().expect("items").len(), 3);
    }

    #[tokio::test]
    async fn evidence_timeline_is_admin_only_and_returns_chronological_events() {
        let Some(s) = encrypted_setup() else { return };
        let owner = cookie(&s.app, "owner@example.org").await;
        let viewer = cookie(&s.app, "viewer@example.org").await;

        let req = Request::get("/api/v1/orgs/default/sticks/stick-a/evidence/timeline")
            .header("cookie", &viewer)
            .body(Body::empty())
            .expect("req");
        assert_eq!(call(&s.app, req).await.0, StatusCode::FORBIDDEN);

        // Add an organiser note so the timeline is non-empty even without a log.
        let req = Request::post("/api/v1/orgs/default/sticks/stick-a/notes")
            .header("content-type", "application/json")
            .header("cookie", &owner)
            .body(Body::from(
                json!({ "text": "checked seat", "send_to_stick": false }).to_string(),
            ))
            .expect("req");
        let (status, body, _) = call(&s.app, req).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");

        let req = Request::get("/api/v1/orgs/default/sticks/stick-a/evidence/timeline")
            .header("cookie", &owner)
            .body(Body::empty())
            .expect("req");
        let (status, body, _) = call(&s.app, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body.as_array().expect("timeline");
        assert!(
            items
                .iter()
                .any(|i| i["kind"] == "note" && i["summary"] == "checked seat"),
            "{body}"
        );
    }

    #[test]
    fn evidence_ui_assets_expose_timeline_and_log_status() {
        let js = include_str!("../../src/page/app.js");
        let css = include_str!("../../src/page/app.css");
        assert!(js.contains("/evidence/timeline"));
        assert!(js.contains("\"evidence.log_complete\""));
        assert!(js.contains("\"evidence.log_not_received\""));
        assert!(js.contains("\"evidence.no_key_title\""));
        assert!(js.contains("\"firewall.default_profile\""));
        assert!(css.contains(".ev-cell"));
        assert!(css.contains(".ev-pic"));
    }
}

/// The DPA promises every access to recordings is on record, so a download writes its entry first
/// and, when the entry cannot be kept, hands out nothing.
#[tokio::test]
async fn every_download_of_recordings_is_logged_first_and_refused_without_its_entry() {
    use std::sync::atomic::Ordering;
    let Some(s) = setup(true) else { return };
    let (id, _) = upload_whole(&s, "audited.mkv").await;
    let viewer = cookie(&s.app, "viewer@example.org").await;
    let owner = cookie(&s.app, "owner@example.org").await;
    let paths = [
        "/api/v1/orgs/default/sticks/stick-a/recordings/archive".to_owned(),
        format!("/api/v1/orgs/default/recordings/{id}/view?download=1"),
    ];
    let get = |path: &str| {
        Request::get(path)
            .header("cookie", &viewer)
            .body(Body::empty())
            .expect("request")
    };

    s.store.hooks.fail_activity.store(true, Ordering::SeqCst);
    for path in &paths {
        let (status, _, body) = fetch(&s.app, get(path)).await;
        assert!(status.is_server_error(), "{path}: {status}");
        assert!(body.is_empty() || body.len() < 200, "{path} sent content");
    }
    s.store.hooks.fail_activity.store(false, Ordering::SeqCst);

    for path in &paths {
        // Twice: a download is never folded into the earlier one like a view.
        for _ in 0..2 {
            assert_eq!(fetch(&s.app, get(path)).await.0, StatusCode::OK, "{path}");
        }
    }
    let request = Request::get("/api/v1/orgs/default/activity")
        .header("cookie", &owner)
        .body(Body::empty())
        .expect("request");
    let log = call(&s.app, request).await.1;
    for what in [
        "downloaded all recordings of a stick".to_owned(),
        format!("downloaded recording {id}"),
    ] {
        let entries: Vec<_> = log
            .as_array()
            .expect("list")
            .iter()
            .filter(|entry| entry["what"] == what)
            .collect();
        assert_eq!(entries.len(), 2, "{what}: {log}");
        assert_eq!(entries[0]["actor"], "viewer@example.org");
        assert_eq!(entries[0]["stick_id"], "stick-a");
    }
}
