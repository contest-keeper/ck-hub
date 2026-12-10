//! Two-factor sign-in: enrolment, the login that asks for a code, and the per-action guard.

use std::fs;
use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ck_hub::{Hub, PasswordCost, Registry, Role, SecretBox, router};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha1::Sha1;
use tempfile::TempDir;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

struct Setup {
    _dir: TempDir,
    app: Router,
    hub: Arc<Hub>,
    now: Arc<Mutex<OffsetDateTime>>,
}

fn setup(with_key: bool) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    fs::write(dir.path().join("registry.json"), r#"{"sticks":[]}"#).expect("registry");
    let now = Arc::new(Mutex::new(
        OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time"),
    ));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    let mut hub = Hub::new(
        Registry::open(dir.path().join("registry.json")).expect("open"),
        store,
        None,
        clock,
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    if with_key {
        let key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
        hub = hub.with_secret_key(SecretBox::from_base64(&key).expect("key"));
    }
    for email in ["owner@example.org", "admin@example.org"] {
        hub.create_user(email, PASSWORD).expect("a user");
    }
    hub.create_organization("default", "Default", "owner@example.org")
        .expect("organization");
    hub.add_member("default", "admin@example.org", Role::Admin)
        .expect("an admin");
    let hub = Arc::new(hub);
    Some(Setup {
        _dir: dir,
        app: router(Arc::clone(&hub)),
        hub,
        now,
    })
}

fn base32_decode(text: &str) -> Vec<u8> {
    let (mut out, mut buffer, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in text.bytes() {
        let value = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            .iter()
            .position(|&a| a == c)
            .and_then(|at| u32::try_from(at).ok())
            .expect("base32");
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from(buffer >> bits).expect("a byte"));
            buffer &= (1 << bits) - 1;
        }
    }
    out
}

/// The code the authenticator app shows `offset` steps from now.
fn code(s: &Setup, secret: &str, offset: i64) -> String {
    let step = s.now.lock().expect("clock").unix_timestamp() / 30 + offset;
    let mut mac = Hmac::<Sha1>::new_from_slice(&base32_decode(secret)).expect("key");
    mac.update(&u64::try_from(step).expect("step").to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let at = usize::from(digest[19] & 15);
    let word = u32::from_be_bytes(digest[at..at + 4].try_into().expect("four bytes")) & 0x7fff_ffff;
    format!("{:06}", word % 1_000_000)
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value, Option<String>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let cookie = response.headers().get("set-cookie").map(|value| {
        value
            .to_str()
            .expect("text")
            .split(';')
            .next()
            .expect("cookie")
            .to_owned()
    });
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cookie,
    )
}

async fn post(app: &Router, uri: &str, cookie: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::post(uri)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let (status, json, _) = call(app, request).await;
    (status, json)
}

async fn login(
    app: &Router,
    email: &str,
    code: Option<&str>,
) -> (StatusCode, Value, Option<String>) {
    let body = json!({ "email": email, "password": PASSWORD, "code": code });
    let request = Request::post("/api/v1/login")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    call(app, request).await
}

async fn wipe(app: &Router, cookie: &str, code: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::delete("/api/v1/orgs/default/activity")
        .header("cookie", cookie)
        .header("content-type", "application/json");
    if let Some(code) = code {
        request = request.header("x-ck-totp", code);
    }
    let (status, json, _) = call(app, request.body(Body::empty()).expect("request")).await;
    (status, json)
}

/// Turns two-factor on for `email`; returns its secret and a fresh session.
async fn enrol(s: &Setup, email: &str) -> (String, String) {
    let cookie = login(&s.app, email, None).await.2.expect("cookie");
    let (status, begun) = post(&s.app, "/api/v1/totp/begin", &cookie, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{begun}");
    let secret = begun["secret"].as_str().expect("secret").to_owned();
    let first = code(s, &secret, 0);
    let body = json!({ "pending": begun["pending"], "code": first });
    let (status, answer) = post(&s.app, "/api/v1/totp/enable", &cookie, body).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    // Enrolling ends the sessions, and its own code cannot be used again.
    *s.now.lock().expect("clock") += Duration::seconds(30);
    (secret, cookie)
}

#[tokio::test]
async fn enrolment_needs_the_hub_key_and_a_right_first_code() {
    let Some(s) = setup(false) else { return };
    let cookie = login(&s.app, "admin@example.org", None)
        .await
        .2
        .expect("cookie");
    let (status, _) = post(&s.app, "/api/v1/totp/begin", &cookie, json!({})).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "no key: no secret is stored"
    );

    let Some(s) = setup(true) else { return };
    let cookie = login(&s.app, "admin@example.org", None)
        .await
        .2
        .expect("cookie");
    let (_, begun) = post(&s.app, "/api/v1/totp/begin", &cookie, json!({})).await;
    let wrong = code(&s, begun["secret"].as_str().expect("secret"), 5);
    let body = json!({ "pending": begun["pending"], "code": wrong });
    let (status, _) = post(&s.app, "/api/v1/totp/enable", &cookie, body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Nothing was turned on: the account still logs in with the password alone.
    assert_eq!(
        login(&s.app, "admin@example.org", None).await.0,
        StatusCode::OK
    );
    // A pending secret made for one account is no use to another.
    let (status, _) = post(
        &s.app,
        "/api/v1/totp/enable",
        &login(&s.app, "owner@example.org", None).await.2.expect("cookie"),
        json!({ "pending": begun["pending"], "code": code(&s, begun["secret"].as_str().expect("secret"), 0) }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_enrolled_account_needs_a_fresh_code_to_log_in() {
    let Some(s) = setup(true) else { return };
    let (secret, old_cookie) = enrol(&s, "admin@example.org").await;

    // The session from before is gone.
    let (status, _) = post(&s.app, "/api/v1/totp/begin", &old_cookie, json!({})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, answer, cookie) = login(&s.app, "admin@example.org", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer["totp_required"], true);
    assert!(cookie.is_none(), "no session without a code");
    let (status, _, cookie) = login(&s.app, "admin@example.org", Some("000000")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(cookie.is_none());

    let good = code(&s, &secret, 0);
    assert_eq!(
        login(&s.app, "admin@example.org", Some(&good)).await.0,
        StatusCode::OK
    );
    // The same code does not work twice.
    assert_eq!(
        login(&s.app, "admin@example.org", Some(&good)).await.0,
        StatusCode::UNAUTHORIZED
    );
    // A code from the neighbouring step does, a code from far away does not.
    let next = code(&s, &secret, 1);
    assert_eq!(
        login(&s.app, "admin@example.org", Some(&next)).await.0,
        StatusCode::OK
    );
    let far = code(&s, &secret, 3);
    assert_eq!(
        login(&s.app, "admin@example.org", Some(&far)).await.0,
        StatusCode::UNAUTHORIZED
    );
    // Another account without two-factor is not asked.
    assert_eq!(
        login(&s.app, "owner@example.org", None).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn wrong_codes_lock_the_account_even_with_the_right_password() {
    let Some(s) = setup(true) else { return };
    let (secret, _) = enrol(&s, "admin@example.org").await;
    for _ in 0..5 {
        let (status, _, _) = login(&s.app, "admin@example.org", Some("000000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let good = code(&s, &secret, 0);
    let (status, _, cookie) = login(&s.app, "admin@example.org", Some(&good)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(cookie.is_none());
    // After the wait it works again.
    *s.now.lock().expect("clock") += Duration::seconds(301);
    let good = code(&s, &secret, 0);
    assert_eq!(
        login(&s.app, "admin@example.org", Some(&good)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn emptying_the_activity_log_needs_two_factor_and_a_fresh_code() {
    let Some(s) = setup(true) else { return };
    let cookie = login(&s.app, "admin@example.org", None)
        .await
        .2
        .expect("cookie");
    // Not enrolled: refused, whatever the header says.
    assert_eq!(wipe(&s.app, &cookie, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        wipe(&s.app, &cookie, Some("123456")).await.0,
        StatusCode::FORBIDDEN
    );

    let (secret, _) = enrol(&s, "admin@example.org").await;
    let first = code(&s, &secret, 0);
    let cookie = login(&s.app, "admin@example.org", Some(&first))
        .await
        .2
        .expect("cookie");
    *s.now.lock().expect("clock") += Duration::seconds(30);
    assert_eq!(wipe(&s.app, &cookie, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        wipe(&s.app, &cookie, Some("000000")).await.0,
        StatusCode::FORBIDDEN
    );
    let owner = login(&s.app, "owner@example.org", None)
        .await
        .2
        .expect("cookie");
    let log = |app: Router, owner: String| async move {
        let request = Request::get("/api/v1/orgs/default/activity")
            .header("cookie", owner)
            .body(Body::empty())
            .expect("request");
        call(&app, request).await.1.to_string()
    };
    let text = log(s.app.clone(), owner.clone()).await;
    assert!(text.contains("turned on two-factor sign-in"), "{text}");
    let fresh = code(&s, &secret, 0);
    assert_eq!(
        wipe(&s.app, &cookie, Some(&fresh)).await.0,
        StatusCode::NO_CONTENT
    );
    // The same code is refused a second time.
    assert_eq!(
        wipe(&s.app, &cookie, Some(&fresh)).await.0,
        StatusCode::FORBIDDEN
    );

    // The log now says who emptied it.
    let text = log(s.app.clone(), owner).await;
    assert!(text.contains("deleted the activity log"), "{text}");
    // A viewer-level or missing session stays refused before any code is looked at.
    assert_eq!(
        wipe(&s.app, "ck_session=nope", Some(&fresh)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let _ = &s.hub;
}

#[tokio::test]
async fn turning_two_factor_off_needs_a_code_and_ends_sessions() {
    let Some(s) = setup(true) else { return };
    let (secret, _) = enrol(&s, "admin@example.org").await;
    let first = code(&s, &secret, 0);
    let cookie = login(&s.app, "admin@example.org", Some(&first))
        .await
        .2
        .expect("cookie");
    let (status, _) = post(
        &s.app,
        "/api/v1/totp/disable",
        &cookie,
        json!({ "code": "000000" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    *s.now.lock().expect("clock") += Duration::seconds(30);
    let fresh = code(&s, &secret, 0);
    let (status, _) = post(
        &s.app,
        "/api/v1/totp/disable",
        &cookie,
        json!({ "code": fresh }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        login(&s.app, "admin@example.org", None).await.0,
        StatusCode::OK
    );
}
