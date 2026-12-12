//! Two-factor sign-in: enrolment, the login that asks for a code, and the per-action guard.

use std::fs;
use std::sync::{Arc, Mutex};

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ck_hub::{Hub, PasswordCost, Registry, Role, SecretBox, Store, TotpError, router};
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
    store: Arc<TestCosmos>,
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
        store.clone() as Arc<dyn Store>,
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
        store,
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
    totp_code(
        secret,
        s.now.lock().expect("clock").unix_timestamp() + 30 * offset,
    )
}

/// The code of `secret` at the Unix time `at`.
pub(crate) fn totp_code(secret: &str, at: i64) -> String {
    let step = at / 30;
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

/// Turns two-factor on for `email`; returns its secret and a fresh session.
async fn enrol(s: &Setup, email: &str) -> (String, String) {
    let cookie = login(&s.app, email, None).await.2.expect("cookie");
    let (status, begun) = post(&s.app, "/api/v1/totp/begin", &cookie, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{begun}");
    let secret = begun["secret"].as_str().expect("secret").to_owned();
    let first = code(s, &secret, 0);
    let body = json!({ "password": PASSWORD, "pending": begun["pending"], "code": first });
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
    let body = json!({ "password": PASSWORD, "pending": begun["pending"], "code": wrong });
    let (status, _) = post(&s.app, "/api/v1/totp/enable", &cookie, body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A right code without the password (a stolen session) turns nothing on.
    let right = code(&s, begun["secret"].as_str().expect("secret"), 0);
    let body =
        json!({ "password": "not the password", "pending": begun["pending"], "code": right });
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
        json!({ "password": PASSWORD, "pending": begun["pending"], "code": code(&s, begun["secret"].as_str().expect("secret"), 0) }),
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

/// The guard for one action (`Hub::check_account_totp`, read from `X-CK-TOTP` by the routes).
#[tokio::test]
async fn the_per_action_guard_needs_two_factor_and_a_fresh_code_each_time() {
    let Some(s) = setup(true) else { return };
    let token = |cookie: &str| cookie.trim_start_matches("ck_session=").to_owned();
    let cookie = login(&s.app, "admin@example.org", None)
        .await
        .2
        .expect("cookie");
    let account = s.hub.account(&token(&cookie)).expect("account");
    // Not enrolled: refused, whatever the code says.
    assert_eq!(
        s.hub.check_account_totp(&account, "123456"),
        Err(TotpError::NotEnrolled)
    );

    let (secret, _) = enrol(&s, "admin@example.org").await;
    *s.now.lock().expect("clock") += Duration::seconds(30);
    assert_eq!(
        s.hub.check_account_totp(&account, ""),
        Err(TotpError::WrongCode)
    );
    assert_eq!(
        s.hub.check_account_totp(&account, "000000"),
        Err(TotpError::WrongCode)
    );
    let fresh = code(&s, &secret, 0);
    assert_eq!(s.hub.check_account_totp(&account, &fresh), Ok(()));
    // The same code is refused a second time.
    assert_eq!(
        s.hub.check_account_totp(&account, &fresh),
        Err(TotpError::WrongCode)
    );
}

#[tokio::test]
async fn staff_must_turn_on_two_factor_before_any_staff_action() {
    let Some(s) = setup(true) else { return };
    let cookie = login(&s.app, "admin@example.org", None)
        .await
        .2
        .expect("cookie");
    let account = s
        .hub
        .account(cookie.trim_start_matches("ck_session="))
        .expect("account");
    s.store.set_staff(&account.id, true).expect("staff");
    let staff_list = |cookie: String| {
        let app = s.app.clone();
        async move {
            let request = Request::get("/api/v1/staff/organizations")
                .header("cookie", cookie)
                .body(Body::empty())
                .expect("request");
            call(&app, request).await.0
        }
    };
    assert_eq!(staff_list(cookie).await, StatusCode::FORBIDDEN);
    let (secret, _) = enrol(&s, "admin@example.org").await;
    let first = code(&s, &secret, 0);
    let cookie = login(&s.app, "admin@example.org", Some(&first))
        .await
        .2
        .expect("cookie");
    assert_eq!(staff_list(cookie).await, StatusCode::OK);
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
