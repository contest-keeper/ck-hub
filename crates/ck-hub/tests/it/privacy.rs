//! The privacy notice of an organization (W7 7.4): saved by the owner, read by an admin, refused when
//! it is not an owner's, too long, too big or not plain text, and the defaults come back with it.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{Hub, PasswordCost, Registry, Role, Store, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";

struct Setup {
    hub: Arc<Hub>,
    app: Router,
    org: String,
}

fn setup() -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let hub = Hub::new(
        Registry::empty(),
        store as Arc<dyn Store>,
        None,
        Box::new(|| OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time")),
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    hub.create_user("owner@example.org", PASSWORD)
        .expect("owner");
    let org = hub
        .create_organization("rcpc", "RCPC", "owner@example.org")
        .expect("organization");
    let hub = Arc::new(hub);
    Some(Setup {
        app: router(Arc::clone(&hub)),
        org: org.id,
        hub,
    })
}

impl Setup {
    async fn call(&self, method: &str, cookie: Option<&str>, body: Body) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri("/api/v1/orgs/rcpc/privacy-notice")
            .header("content-type", "application/json");
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).expect("request"))
            .await
            .expect("response");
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

    async fn put(&self, cookie: Option<&str>, body: Value) -> StatusCode {
        self.call("PUT", cookie, Body::from(body.to_string()))
            .await
            .0
    }

    fn cookie(&self, email: &str) -> String {
        if self.hub.login(email, PASSWORD).is_err() {
            self.hub.create_user(email, PASSWORD).expect("user");
        }
        format!(
            "ck_session={}",
            self.hub.login(email, PASSWORD).expect("login").0
        )
    }

    fn saved(&self) -> Option<String> {
        self.hub.privacy_notice_of(&self.org).expect("read")
    }
}

#[tokio::test]
async fn the_owner_saves_a_notice_and_goes_back_to_the_defaults() {
    let Some(s) = setup() else { return };
    let owner = s.cookie("owner@example.org");
    let (status, body) = s.call("GET", Some(&owner), Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["text"], Value::Null);
    assert_eq!(body["max_chars"], 2000);
    for lang in ["en", "ro"] {
        assert!(
            body["defaults"][lang]
                .as_str()
                .is_some_and(|t| !t.is_empty()),
            "{lang}"
        );
    }
    assert!(body["defaults"]["ro"].as_str().expect("ro").contains('ș'));

    let text = "Ne uităm la ecran.\nÎntreabă organizatorii.";
    assert_eq!(
        s.put(Some(&owner), json!({ "text": text })).await,
        StatusCode::NO_CONTENT
    );
    let (_, body) = s.call("GET", Some(&owner), Body::empty()).await;
    assert_eq!(body["text"], text);

    assert_eq!(
        s.put(Some(&owner), json!({ "text": null })).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(s.saved(), None);
}

#[tokio::test]
async fn the_limit_is_two_thousand_characters_not_bytes() {
    let Some(s) = setup() else { return };
    let owner = s.cookie("owner@example.org");
    // 2 000 four-byte characters are 8 000 bytes: counted in characters, so they fit.
    let full = "😀".repeat(2000);
    assert_eq!(
        s.put(Some(&owner), json!({ "text": full })).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(s.saved().as_deref(), Some(full.as_str()));
    let too_long = "x".repeat(2001);
    assert_eq!(
        s.put(Some(&owner), json!({ "text": too_long })).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(s.saved().as_deref(), Some(full.as_str()));
    // A body past the byte limit is refused before it is read.
    let (status, _) = s
        .call(
            "PUT",
            Some(&owner),
            Body::from(format!("{{\"text\":\"{}\"}}", "x".repeat(20_000))),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(s.saved().as_deref(), Some(full.as_str()));
}

#[tokio::test]
async fn hostile_input_is_refused_and_the_saved_text_stays() {
    let Some(s) = setup() else { return };
    let owner = s.cookie("owner@example.org");
    assert_eq!(
        s.put(Some(&owner), json!({ "text": "kept" })).await,
        StatusCode::NO_CONTENT
    );
    for bad in [
        "a\rb",
        "a\u{1b}[2J",
        "a\u{7}b",
        "a\u{202e}b",
        "a\u{2066}b",
        "a\tb",
        "a\u{0}b",
        "",
    ] {
        let status = s.put(Some(&owner), json!({ "text": bad })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
    }
    for body in [
        json!({}),
        json!({ "text": "x", "extra": 1 }),
        json!({ "text": 5 }),
        json!([null]),
        json!([]),
        json!("x"),
        json!(null),
    ] {
        assert_eq!(s.put(Some(&owner), body).await, StatusCode::BAD_REQUEST);
    }
    let (status, _) = s.call("PUT", Some(&owner), Body::from("not json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(s.saved().as_deref(), Some("kept"));
}

#[tokio::test]
async fn only_an_owner_saves_and_only_an_admin_reads() {
    let Some(s) = setup() else { return };
    let owner = s.cookie("owner@example.org");
    for (email, role) in [
        ("admin@example.org", Role::Admin),
        ("viewer@example.org", Role::Viewer),
    ] {
        let cookie = s.cookie(email);
        s.hub.add_member("rcpc", email, role).expect("member");
        assert_eq!(
            s.put(Some(&cookie), json!({ "text": "x" })).await,
            StatusCode::FORBIDDEN,
            "{email}"
        );
    }
    let admin = s.cookie("admin@example.org");
    assert_eq!(
        s.call("GET", Some(&admin), Body::empty()).await.0,
        StatusCode::OK
    );
    let viewer = s.cookie("viewer@example.org");
    assert_eq!(
        s.call("GET", Some(&viewer), Body::empty()).await.0,
        StatusCode::FORBIDDEN
    );
    let stranger = s.cookie("stranger@example.org");
    for status in [
        s.call("GET", Some(&stranger), Body::empty()).await.0,
        s.put(Some(&stranger), json!({ "text": "x" })).await,
    ] {
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
            "{status}"
        );
    }
    assert_eq!(
        s.call("GET", None, Body::empty()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        s.put(None, json!({ "text": "x" })).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(s.saved(), None);
    // The owner still can.
    assert_eq!(
        s.put(Some(&owner), json!({ "text": "x" })).await,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn a_contest_is_refused_while_the_notice_has_a_placeholder() {
    let Some(s) = setup() else { return };
    let saved = |text: &str| s.hub.set_privacy_notice(&s.org, Some(text)).expect("saved");
    let contest = || {
        s.hub
            .put_contest(&s.org, "Final", None, Vec::new(), None, None, None)
    };

    // No saved notice: nothing to fill in.
    contest().expect("no notice");

    saved("Controller: [Organiser legal name, address, contact email]. Kept [30/60/90] days.");
    let Err(ck_hub::ContestError::Invalid(why)) = contest() else {
        panic!("a notice with placeholders must refuse the contest");
    };
    assert!(
        why.contains("[Organiser legal name, address, contact email]"),
        "{why}"
    );

    saved("Controller: Example School, Main Street, info@example.org. Kept 30 days.");
    contest().expect("a filled notice");
}
