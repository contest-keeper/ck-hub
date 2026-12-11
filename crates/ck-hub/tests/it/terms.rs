//! The acceptance of the terms and DPA: only the current versions are taken, entries are kept
//! with who and when, and nothing but an owner can add one.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{DPA_VERSION, Hub, PasswordCost, Registry, Store, TERMS_VERSION, router};
use time::OffsetDateTime;
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";

fn setup() -> Option<(Arc<Hub>, String)> {
    let store = Arc::new(TestCosmos::new()?);
    let tick = AtomicI64::new(0);
    let hub = Hub::new(
        Registry::empty(),
        store as Arc<dyn Store>,
        None,
        // Each reading is a second later, so "newest first" is not a tie.
        Box::new(move || {
            OffsetDateTime::from_unix_timestamp(1_800_000_000 + tick.fetch_add(1, Ordering::SeqCst))
                .expect("time")
        }),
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
    Some((Arc::new(hub), org.id))
}

async fn post(hub: &Arc<Hub>, cookie: Option<&str>, tos: &str, language: &str) -> StatusCode {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs/rcpc/terms")
        .header("content-type", "application/json");
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let body = serde_json::json!({
        "tos_version": tos, "dpa_version": DPA_VERSION, "language": language
    });
    router(Arc::clone(hub))
        .oneshot(request.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("response")
        .status()
}

#[tokio::test]
async fn an_owner_accepts_the_current_terms_and_it_is_kept_with_who_and_when() {
    let Some((hub, org)) = setup() else { return };
    let cookie = format!(
        "ck_session={}",
        hub.login("owner@example.org", PASSWORD).expect("login").0
    );
    assert_eq!(
        post(&hub, Some(&cookie), "0.1", "en").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(&hub, Some(&cookie), TERMS_VERSION, "fr").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(&hub, None, TERMS_VERSION, "en").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(&hub, Some(&cookie), TERMS_VERSION, "ro").await,
        StatusCode::CREATED
    );
    assert_eq!(
        post(&hub, Some(&cookie), TERMS_VERSION, "en").await,
        StatusCode::CREATED
    );
    let list = hub.terms_acceptances(&org).expect("list");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].language, "en", "newest first");
    assert_eq!(list[0].email, "owner@example.org");
    assert_eq!(list[0].tos_version, TERMS_VERSION);
    assert!(list[0].at > list[1].at);
}
