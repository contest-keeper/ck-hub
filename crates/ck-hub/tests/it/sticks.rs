use std::fs;
use std::sync::Arc;

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{Hub, PasswordCost, Registry, Role, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const TOKEN: &str = "a-secret-token-of-the-first-stick";

struct Setup {
    dir: TempDir,
    app: Router,
}

fn setup_with_registry(registry_json: &str) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    let registry = if registry_json.is_empty() {
        Registry::empty()
    } else {
        fs::write(dir.path().join("registry.json"), registry_json).expect("registry");
        Registry::open(dir.path().join("registry.json")).expect("open")
    };
    let hub = Hub::new(registry, store, None, Box::new(OffsetDateTime::now_utc))
        .with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        });
    hub.create_user("ana@example.org", PASSWORD).expect("ana");
    hub.create_user("vera@example.org", PASSWORD).expect("vera");
    hub.create_organization("default", "Default", "ana@example.org")
        .expect("organization");
    hub.add_member("default", "vera@example.org", Role::Viewer)
        .expect("vera is a viewer");
    Some(Setup {
        dir,
        app: router(Arc::new(hub)),
    })
}

fn setup() -> Option<Setup> {
    setup_with_registry("")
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

async fn cookie_for(app: &Router, name: &str) -> String {
    let request = Request::post("/api/v1/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "email": name, "password": PASSWORD }).to_string(),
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

async fn register(app: &Router, cookie: Option<&str>, body: &Value) -> (StatusCode, Value) {
    let mut request =
        Request::post("/api/v1/orgs/default/sticks").header("content-type", "application/json");
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let (status, text) = call(
        app,
        request.body(Body::from(body.to_string())).expect("request"),
    )
    .await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn stick(id: &str, token: &str) -> Value {
    json!({ "stick_id": id, "token": token, "team": "Alpha", "site": "Lab 1",
            "contest": "Spring", "machine_number": 3 })
}

#[tokio::test]
async fn an_expired_credential_cannot_report_or_be_extended_with_the_same_key() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let mut expired = stick("stick-1", TOKEN);
    expired["credential_scope"] = json!({
        "contest_id": "2042", "valid_from": "2000-01-01T00:00:00Z",
        "valid_until": "2000-01-02T00:00:00Z"
    });
    assert_eq!(
        register(&setup.app, Some(&admin), &expired).await.1["added"],
        1
    );
    assert_eq!(
        heartbeat_status(&setup.app, "stick-1", TOKEN).await,
        StatusCode::UNAUTHORIZED
    );

    expired["credential_scope"]["valid_until"] = json!("2099-01-01T00:00:00Z");
    let (_, changed) = register(&setup.app, Some(&admin), &expired).await;
    assert_eq!(changed["conflicts"], json!(["stick-1"]));
    assert_eq!(
        heartbeat_status(&setup.app, "stick-1", TOKEN).await,
        StatusCode::UNAUTHORIZED
    );
    let mut fresh = stick("stick-2", "a-different-secret-for-the-next-contest");
    fresh["credential_scope"] = json!({
        "contest_id": "2043", "valid_from": "2001-01-01T00:00:00Z",
        "valid_until": "2099-01-01T00:00:00Z"
    });
    assert_eq!(
        register(&setup.app, Some(&admin), &fresh).await.1["added"],
        1
    );
    assert_eq!(
        heartbeat_status(&setup.app, "stick-2", TOKEN).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        heartbeat_status(
            &setup.app,
            "stick-2",
            fresh["token"].as_str().expect("fixture token")
        )
        .await,
        StatusCode::OK
    );
}

fn heartbeat_body(id: &str) -> Value {
    json!({
        "stick_id": id, "boot_id": "b", "seq": 1, "sent_at": "2026-11-13T10:00:00Z", "uptime_s": 5,
        "hostname": "h", "image_version": "v", "config_sha256": "0".repeat(64), "team": "t",
        "site": "s", "recording": { "mode": "low", "state": "recording" }
    })
}

async fn heartbeat_status(app: &Router, id: &str, token: &str) -> StatusCode {
    signed_report(app, "/api/v1/heartbeat", id, token, &heartbeat_body(id)).await
}

async fn signed_report(
    app: &Router,
    path: &str,
    id: &str,
    token: &str,
    report: &Value,
) -> StatusCode {
    let body = serde_json::to_vec(report).expect("json");
    let signature = ck_crypto::sign(&ck_protocol::Token::new(token), &body);
    let request = Request::post(path)
        .header("X-CK-Stick", id)
        .header("X-CK-Signature", signature)
        .body(Body::from(body))
        .expect("request");
    call(app, request).await.0
}

#[tokio::test]
async fn a_scoped_registry_credential_refuses_signed_assertions_for_another_contest() {
    let id = "scoped-stick";
    let mut scoped = stick(id, TOKEN);
    scoped["credential_scope"] = json!({
        "contest_id": "2042", "valid_from": "2001-01-01T00:00:00Z",
        "valid_until": "2099-01-01T00:00:00Z"
    });
    let Some(setup) = setup_with_registry(&json!({"sticks": [scoped]}).to_string()) else {
        return;
    };
    let mut heartbeat = heartbeat_body(id);
    heartbeat["contest_id"] = json!(1337);
    assert_eq!(
        signed_report(&setup.app, "/api/v1/heartbeat", id, TOKEN, &heartbeat).await,
        StatusCode::UNAUTHORIZED
    );
    heartbeat["contest_id"] = json!(2042);
    assert_eq!(
        signed_report(&setup.app, "/api/v1/heartbeat", id, TOKEN, &heartbeat).await,
        StatusCode::OK
    );

    let mut event = json!({"stick_id": id, "boot_id": "b", "seq": 1,
        "prev_hash": "", "sent_at": "2026-11-13T10:00:00Z", "kind": "submission",
        "payload": {"platform": "codeforces", "contest_id": "1337"}});
    assert_eq!(
        signed_report(&setup.app, "/api/v1/events", id, TOKEN, &event).await,
        StatusCode::UNAUTHORIZED
    );
    event["payload"]["contest_id"] = json!("2042");
    assert_eq!(
        signed_report(&setup.app, "/api/v1/events", id, TOKEN, &event).await,
        StatusCode::OK
    );
}

async fn list(app: &Router) -> Vec<Value> {
    let cookie = cookie_for(app, "vera@example.org").await;
    let request = Request::get("/api/v1/orgs/default/sticks")
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request");
    let (status, text) = call(app, request).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_str(&text).expect("json")
}

#[tokio::test]
async fn only_an_admin_may_register_sticks() {
    let Some(setup) = setup() else { return };
    let body = stick("stick-1", TOKEN);
    assert_eq!(
        register(&setup.app, None, &body).await.0,
        StatusCode::UNAUTHORIZED
    );
    let viewer = cookie_for(&setup.app, "vera@example.org").await;
    assert_eq!(
        register(&setup.app, Some(&viewer), &body).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(list(&setup.app).await.len(), 0, "nothing was registered");

    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let (status, answer) = register(&setup.app, Some(&admin), &body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["added"], 1);
}

#[tokio::test]
async fn a_registered_stick_can_report_with_its_secret_and_shows_in_the_list() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    register(&setup.app, Some(&admin), &stick("stick-1", TOKEN)).await;

    assert_eq!(
        heartbeat_status(&setup.app, "stick-1", TOKEN).await,
        StatusCode::OK
    );
    assert_eq!(
        heartbeat_status(&setup.app, "stick-1", "some-other-secret-entirely").await,
        StatusCode::UNAUTHORIZED
    );
    let sticks = list(&setup.app).await;
    assert_eq!(sticks.len(), 1);
    assert_eq!(sticks[0]["team"], "Alpha");
    assert_eq!(sticks[0]["contest"], "Spring");
    assert_eq!(sticks[0]["machine_number"], 3);
    assert_eq!(sticks[0]["online"], true);
}

#[tokio::test]
async fn registering_twice_changes_nothing_and_a_different_secret_is_refused() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    register(&setup.app, Some(&admin), &stick("stick-1", TOKEN)).await;

    let (status, again) = register(&setup.app, Some(&admin), &stick("stick-1", TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (again["added"].clone(), again["already_known"].clone()),
        (json!(0), json!(1))
    );

    let other = "a-different-secret-for-the-same-id";
    let (status, answer) = register(&setup.app, Some(&admin), &stick("stick-1", other)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["conflicts"], json!(["stick-1"]));
    // The secret that was registered first still works, and the one offered later does not.
    assert_eq!(
        heartbeat_status(&setup.app, "stick-1", TOKEN).await,
        StatusCode::OK
    );
    assert_eq!(
        heartbeat_status(&setup.app, "stick-1", other).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_whole_registry_file_is_accepted_even_a_big_one() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    // The admin tool's registry has more fields than the Hub uses; they are ignored.
    let entries: Vec<Value> = (1..=400)
        .map(|n| {
            json!({ "stick_id": format!("sim-{n}"), "token": format!("secret-for-simulated-stick-{n}"),
                    "team": format!("Team {n}"), "site": "Lab", "contest": "Spring",
                    "image": format!("sim-{n}.img"), "created_at": "2026-11-13T09:00:00",
                    "machine_number": n })
        })
        .collect();
    let body = json!({ "sticks": entries });
    assert!(
        body.to_string().len() > 64 * 1024,
        "bigger than any other route allows"
    );
    let (status, answer) = register(&setup.app, Some(&admin), &body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["added"], 400);
    assert_eq!(list(&setup.app).await.len(), 400);
}

#[tokio::test]
async fn a_bad_request_registers_nothing_at_all() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    // The second stick of the batch is wrong, so the first is not registered either.
    let batch = json!({ "sticks": [stick("stick-1", TOKEN), stick("stick-2", "short")] });
    let (status, answer) = register(&setup.app, Some(&admin), &batch).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"].as_str().expect("text").contains("stick-2"));
    assert_eq!(list(&setup.app).await.len(), 0);

    let mut with_control = stick("stick-3", TOKEN);
    with_control["team"] = json!("bad\nname");
    assert_eq!(
        register(&setup.app, Some(&admin), &with_control).await.0,
        StatusCode::BAD_REQUEST
    );

    let mut huge_number = stick("stick-4", TOKEN);
    huge_number["machine_number"] = json!(3_000_000_000_u32);
    assert_eq!(
        register(&setup.app, Some(&admin), &huge_number).await.0,
        StatusCode::BAD_REQUEST
    );

    let with_space = stick("not a valid id", TOKEN);
    assert!(
        register(&setup.app, Some(&admin), &with_space)
            .await
            .0
            .is_client_error()
    );
    assert_eq!(list(&setup.app).await.len(), 0);
}

#[tokio::test]
async fn a_stick_in_the_registry_file_cannot_be_given_another_secret() {
    let file = r#"{"sticks":[{"stick_id":"file-1","token":"the-secret-from-the-file-1","team":"F","site":"S","contest":"C","machine_number":1}]}"#;
    let Some(setup) = setup_with_registry(file) else {
        return;
    };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let (status, answer) = register(&setup.app, Some(&admin), &stick("file-1", TOKEN)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(
        heartbeat_status(&setup.app, "file-1", "the-secret-from-the-file-1").await,
        StatusCode::OK
    );

    // The same secret as the file has is fine, and the sticks of both sources are listed together.
    let same = stick("file-1", "the-secret-from-the-file-1");
    assert_eq!(
        register(&setup.app, Some(&admin), &same).await.1["already_known"],
        1
    );
    register(&setup.app, Some(&admin), &stick("db-1", TOKEN)).await;
    assert_eq!(list(&setup.app).await.len(), 2);
    let _keep = &setup.dir;
}

#[tokio::test]
async fn the_answers_never_contain_a_secret() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let request = Request::post("/api/v1/orgs/default/sticks")
        .header("content-type", "application/json")
        .header("cookie", &admin)
        .body(Body::from(stick("stick-1", TOKEN).to_string()))
        .expect("request");
    let (_, text) = call(&setup.app, request).await;
    assert!(!text.contains(TOKEN));
    let sticks = list(&setup.app).await;
    assert!(
        !serde_json::to_string(&sticks)
            .expect("json")
            .contains(TOKEN)
    );
}

#[tokio::test]
async fn a_bad_registration_names_the_wrong_field() {
    let Some(setup) = setup() else { return };
    let admin = cookie_for(&setup.app, "ana@example.org").await;

    let (status, answer) =
        register(&setup.app, Some(&admin), &json!({ "stick_id": "stick-1" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        answer["error"].as_str().unwrap_or("").contains("token"),
        "{answer}"
    );

    let (status, answer) = register(
        &setup.app,
        Some(&admin),
        &json!({ "sticks": [{ "token": TOKEN }] }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        answer["error"].as_str().unwrap_or("").contains("stick_id"),
        "{answer}"
    );
}

/// Two organizations with an owner each: ana owns "default", bo owns "other".
fn two_organizations() -> Option<Router> {
    two_organizations_with(false).map(|(app, ..)| app)
}

/// The same, with the Hub kept to read it directly, and optionally with the view cache on.
fn two_organizations_with(cached: bool) -> Option<(Router, Arc<Hub>, [String; 2])> {
    let store = Arc::new(TestCosmos::new()?);
    // A cached view never expires by time here, so a view that changes was changed by a write.
    // A fixed time, 30 s after the `sent_at` of the reports below, so no run depends on the date.
    let frozen = OffsetDateTime::from_unix_timestamp(1_794_564_030).expect("a time");
    let clock: Box<dyn Fn() -> OffsetDateTime + Send + Sync> = if cached {
        Box::new(move || frozen)
    } else {
        Box::new(OffsetDateTime::now_utc)
    };
    let hub = Hub::new(Registry::empty(), store, None, clock).with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    for email in [
        "ana@example.org",
        "bo@example.org",
        "carla@example.org",
        "dan@example.org",
    ] {
        hub.create_user(email, PASSWORD).expect("an account");
    }
    let default = hub
        .create_organization("default", "Default", "ana@example.org")
        .expect("default");
    let other = hub
        .create_organization("other", "Other", "bo@example.org")
        .expect("other");
    for slug in ["default", "other"] {
        hub.add_member(slug, "carla@example.org", Role::Admin)
            .expect("carla can administer both");
    }
    hub.add_member("default", "dan@example.org", Role::Viewer)
        .expect("dan views the operator organization");
    let hub = Arc::new(if cached { hub.with_view_cache() } else { hub });
    Some((router(Arc::clone(&hub)), hub, [default.id, other.id]))
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    cookie: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("request");
    let (status, text) = call(app, request).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

#[tokio::test]
async fn retiring_a_file_key_is_idempotent_and_keeps_the_sticks_history() {
    let id = "legacy-stick";
    let registry = json!({ "sticks": [stick(id, TOKEN)] });
    let Some(setup) = setup_with_registry(&registry.to_string()) else {
        return;
    };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let viewer = cookie_for(&setup.app, "vera@example.org").await;
    let path = "/api/v1/orgs/default/sticks/legacy-stick/credential";
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::OK
    );
    let event = json!({"stick_id": id, "boot_id": "b", "seq": 1,
        "prev_hash": "", "sent_at": "2026-11-13T10:00:00Z", "kind": "submission",
        "payload": {"platform": "codeforces", "contest_id": "2042"}});
    assert_eq!(
        signed_report(&setup.app, "/api/v1/events", id, TOKEN, &event).await,
        StatusCode::OK
    );
    assert_eq!(
        send(&setup.app, "DELETE", path, &viewer, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (_, bearer) = admin.split_once('=').expect("session token");
    let forge_request = Request::delete(path)
        .header("authorization", format!("Bearer {bearer}"))
        .body(Body::empty())
        .expect("retirement request");
    assert_eq!(
        call(&setup.app, forge_request).await.0,
        StatusCode::NO_CONTENT
    );
    let first = list(&setup.app).await;
    assert_eq!(first[0]["team"], "Alpha");
    assert!(first[0]["retired_at"].is_string());
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        signed_report(&setup.app, "/api/v1/events", id, TOKEN, &event).await,
        StatusCode::UNAUTHORIZED
    );

    // The tombstone and previously received heartbeat survive removal of the original file entry.
    fs::write(setup.dir.path().join("registry.json"), r#"{"sticks":[]}"#).expect("update registry");
    let named_path = "/api/v1/orgs/default/sticks/legacy-stick/credential";
    assert_eq!(
        send(&setup.app, "DELETE", named_path, &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    let kept = list(&setup.app).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["stick_id"], id);
    assert_eq!(kept[0]["retired_at"], first[0]["retired_at"]);
    assert_eq!(kept[0]["online"], false);
    assert_eq!(kept[0]["last"]["seq"], 1);
    assert_eq!(kept[0]["last"]["heartbeats"], 1);
    assert_eq!(kept[0]["events"], 1);
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn sticks_and_heartbeats_of_one_organization_are_invisible_to_another() {
    let Some(app) = two_organizations() else {
        return;
    };
    let ana = cookie_for(&app, "ana@example.org").await;
    let bo = cookie_for(&app, "bo@example.org").await;
    let mine = "/api/v1/orgs/default/sticks";
    let theirs = "/api/v1/orgs/other/sticks";

    let (status, answer) = send(&app, "POST", mine, &ana, Some(&stick("stick-1", TOKEN))).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["added"], 1);

    // The other organization has none, and cannot take the same id, even with the same secret.
    assert_eq!(
        send(&app, "GET", theirs, &bo, None).await,
        (StatusCode::OK, json!([]))
    );
    let (status, answer) = send(&app, "POST", theirs, &bo, Some(&stick("stick-1", TOKEN))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["conflicts"], json!(["stick-1"]));
    let wrong_org = "/api/v1/orgs/other/sticks/stick-1/credential";
    assert_eq!(
        send(&app, "DELETE", wrong_org, &bo, None).await.0,
        StatusCode::NOT_FOUND
    );
    // The stick reports once, and what it reports shows in its own organization only.
    assert_eq!(
        heartbeat_status(&app, "stick-1", TOKEN).await,
        StatusCode::OK
    );
    let (_, list) = send(&app, "GET", mine, &ana, None).await;
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    assert_eq!(list[0]["online"], true);
    assert_eq!(
        send(&app, "GET", theirs, &bo, None).await,
        (StatusCode::OK, json!([]))
    );

    // A member of one organization is not a member of the other: there is nothing to find there.
    for (cookie, path) in [(&ana, theirs), (&bo, mine)] {
        assert_eq!(
            send(&app, "GET", path, cookie, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&app, "POST", path, cookie, Some(&stick("stick-2", TOKEN)))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        send(&app, "GET", "/api/v1/orgs/nowhere/sticks", &ana, None)
            .await
            .0,
        StatusCode::NOT_FOUND,
        "an unknown organization looks the same"
    );
}

#[tokio::test]
async fn an_archived_stick_is_refused_until_restored_and_deleting_it_removes_it_for_good() {
    let id = "legacy-stick";
    let registry = json!({ "sticks": [stick(id, TOKEN)] });
    let Some(setup) = setup_with_registry(&registry.to_string()) else {
        return;
    };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let viewer = cookie_for(&setup.app, "vera@example.org").await;
    let base = "/api/v1/orgs/default/sticks/legacy-stick";
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::OK
    );

    // Only an admin archives, and only for 7 or 30 days.
    let seven = json!({ "days": 7 });
    assert_eq!(
        send(
            &setup.app,
            "POST",
            &format!("{base}/archive"),
            &viewer,
            Some(&seven)
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    for days in [0, 1, 8, 31] {
        assert_eq!(
            send(
                &setup.app,
                "POST",
                &format!("{base}/archive"),
                &admin,
                Some(&json!({ "days": days }))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    // A stick that is not archived cannot be deleted.
    assert_eq!(
        send(&setup.app, "DELETE", base, &admin, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &setup.app,
            "POST",
            &format!("{base}/archive"),
            &admin,
            Some(&seven)
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let listed = list(&setup.app).await;
    assert!(listed[0]["archived_at"].is_string() && listed[0]["delete_after"].is_string());
    assert_eq!(listed[0]["online"], false);
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::UNAUTHORIZED
    );

    // Restoring brings it back.
    assert_eq!(
        send(&setup.app, "POST", &format!("{base}/restore"), &admin, None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(list(&setup.app).await[0].get("archived_at").is_none());
    // The same heartbeat again is a conflict, which means the credential is accepted.
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::CONFLICT
    );

    // Archive again and delete now: it is gone from the list, refused, and the file cannot bring
    // it back.
    send(
        &setup.app,
        "POST",
        &format!("{base}/archive"),
        &admin,
        Some(&json!({ "days": 30 })),
    )
    .await;
    assert_eq!(
        send(&setup.app, "DELETE", base, &viewer, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(&setup.app, "DELETE", base, &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(list(&setup.app).await, Vec::<Value>::new());
    assert_eq!(
        heartbeat_status(&setup.app, id, TOKEN).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&setup.app, "DELETE", base, &admin, None).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn archived_sticks_are_deleted_when_their_time_is_up() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let offset = Arc::new(AtomicI64::new(0));
    let clock = Arc::clone(&offset);
    let Some(store) = TestCosmos::new().map(Arc::new) else {
        return;
    };
    let hub = Hub::new(
        Registry::empty(),
        store,
        None,
        Box::new(move || {
            OffsetDateTime::now_utc() + time::Duration::seconds(clock.load(Ordering::SeqCst))
        }),
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    hub.create_user("ana@example.org", PASSWORD).expect("ana");
    hub.create_organization("default", "Default", "ana@example.org")
        .expect("organization");
    let hub = Arc::new(hub);
    let app = router(Arc::clone(&hub));
    let admin = cookie_for(&app, "ana@example.org").await;
    for id in ["stick-7", "stick-30", "stick-kept"] {
        let new = stick(id, "a-secret-token-of-a-stick-1");
        assert_eq!(register(&app, Some(&admin), &new).await.1["added"], 1);
    }
    for (id, days) in [("stick-7", 7), ("stick-30", 30)] {
        let path = format!("/api/v1/orgs/default/sticks/{id}/archive");
        let body = json!({ "days": days });
        assert_eq!(
            send(&app, "POST", &path, &admin, Some(&body)).await.0,
            StatusCode::NO_CONTENT
        );
    }
    let remaining = |app: Router| async move {
        // A session lasts 12 hours, so each look at the list logs in again.
        let admin = cookie_for(&app, "ana@example.org").await;
        let (_, sticks) = send(&app, "GET", "/api/v1/orgs/default/sticks", &admin, None).await;
        let mut ids: Vec<String> = sticks
            .as_array()
            .expect("list")
            .iter()
            .map(|s| s["stick_id"].as_str().expect("id").to_owned())
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(remaining(app.clone()).await.len(), 3);
    // After 8 days only the 7-day stick is gone; after 31 days the 30-day one goes too.
    offset.store(8 * 86_400, Ordering::SeqCst);
    assert_eq!(hub.purge_archived_sticks().expect("purge"), 1);
    assert_eq!(remaining(app.clone()).await, ["stick-30", "stick-kept"]);
    offset.store(31 * 86_400, Ordering::SeqCst);
    assert_eq!(hub.purge_archived_sticks().expect("purge"), 1);
    assert_eq!(remaining(app).await, ["stick-kept"]);
}

async fn heartbeat_with_config(app: &Router, seq: u64, config_sha256: &str) -> StatusCode {
    let mut body = heartbeat_body("legacy-stick");
    body["seq"] = json!(seq);
    body["config_sha256"] = json!(config_sha256);
    signed_report(app, "/api/v1/heartbeat", "legacy-stick", TOKEN, &body).await
}

fn settings_warning(sticks: &[Value]) -> Option<String> {
    sticks[0]["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .filter_map(|w| w.as_str())
        .find(|w| w.starts_with("Settings changed"))
        .map(str::to_owned)
}

#[tokio::test]
async fn a_stick_that_reports_other_settings_than_forge_wrote_is_flagged() {
    let registry = json!({ "sticks": [stick("legacy-stick", TOKEN)] });
    let Some(setup) = setup_with_registry(&registry.to_string()) else {
        return;
    };
    let admin = cookie_for(&setup.app, "ana@example.org").await;
    let viewer = cookie_for(&setup.app, "vera@example.org").await;
    let wrote = "ab".repeat(32);
    let note = |hash: &str| json!({ "stick_id": "legacy-stick", "sha256": hash });

    // Nothing was recorded for this stick, so nothing is checked.
    assert_eq!(
        heartbeat_with_config(&setup.app, 1, &wrote).await,
        StatusCode::OK
    );
    assert_eq!(settings_warning(&list(&setup.app).await), None);

    // Only an admin records it, and only a real hash.
    let path = "/api/v1/orgs/default/config-hashes";
    assert_eq!(
        send(&setup.app, "POST", path, &viewer, Some(&note(&wrote)))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    for bad in ["", "xyz", &"AB".repeat(32), &"ab".repeat(31)] {
        assert_eq!(
            send(&setup.app, "POST", path, &admin, Some(&note(bad)))
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    assert_eq!(
        send(
            &setup.app,
            "POST",
            path,
            &admin,
            Some(&json!({ "stick_id": "no spaces", "sha256": wrote }))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(&setup.app, "POST", path, &admin, Some(&note(&wrote)))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    // The same settings: no warning.
    assert_eq!(settings_warning(&list(&setup.app).await), None);

    // Other settings, and no settings at all, are told apart.
    assert_eq!(
        heartbeat_with_config(&setup.app, 2, &"cd".repeat(32)).await,
        StatusCode::OK
    );
    let other = settings_warning(&list(&setup.app).await).expect("a warning");
    assert!(other.contains("other than the ones Forge wrote"), "{other}");
    assert_eq!(
        heartbeat_with_config(&setup.app, 3, "").await,
        StatusCode::OK
    );
    let empty = settings_warning(&list(&setup.app).await).expect("a warning");
    assert!(empty.contains("no settings file"), "{empty}");

    // Forge writing the stick again records the new hash, and the warning goes.
    let again = "cd".repeat(32);
    assert_eq!(
        send(&setup.app, "POST", path, &admin, Some(&note(&again)))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        heartbeat_with_config(&setup.app, 4, &again).await,
        StatusCode::OK
    );
    assert_eq!(settings_warning(&list(&setup.app).await), None);
}

#[tokio::test]
async fn a_stick_that_refused_a_settings_file_is_flagged() {
    let registry = json!({ "sticks": [stick("legacy-stick", TOKEN)] });
    let Some(setup) = setup_with_registry(&registry.to_string()) else {
        return;
    };
    let report = |seq: u64, trust: Option<&str>| {
        let mut body = heartbeat_body("legacy-stick");
        body["seq"] = json!(seq);
        if let Some(trust) = trust {
            body["config_trust"] = json!(trust);
        }
        body
    };
    let flagged = |sticks: &[Value]| {
        sticks[0]["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .filter_map(|w| w.as_str())
            .any(|w| w.starts_with("Settings refused"))
    };
    // Verified, unchecked and a stick that predates the check say nothing.
    for (seq, trust) in [(1, None), (2, Some("verified")), (3, Some("unchecked"))] {
        let body = report(seq, trust);
        let status = signed_report(
            &setup.app,
            "/api/v1/heartbeat",
            "legacy-stick",
            TOKEN,
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!flagged(&list(&setup.app).await), "{trust:?}");
    }
    let body = report(4, Some("rejected"));
    let status = signed_report(
        &setup.app,
        "/api/v1/heartbeat",
        "legacy-stick",
        TOKEN,
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(flagged(&list(&setup.app).await));
    // A deleted settings file, and a check the Hub does not know, are said too.
    for (seq, trust, warning) in [
        (5, "missing", "Settings missing"),
        (6, "from-a-newer-stick", "Settings unchecked by the Hub"),
    ] {
        let body = report(seq, Some(trust));
        let status = signed_report(
            &setup.app,
            "/api/v1/heartbeat",
            "legacy-stick",
            TOKEN,
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let sticks = list(&setup.app).await;
        let found = sticks[0]["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .filter_map(|w| w.as_str())
            .any(|w| w.starts_with(warning));
        assert!(found, "{trust}");
    }
    // Once the stick verifies its settings again the warning goes.
    let body = report(7, Some("verified"));
    let status = signed_report(
        &setup.app,
        "/api/v1/heartbeat",
        "legacy-stick",
        TOKEN,
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sticks = list(&setup.app).await;
    assert!(!flagged(&sticks));
    let settings_warnings = sticks[0]["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .filter_map(|w| w.as_str())
        .filter(|w| w.starts_with("Settings"))
        .count();
    assert_eq!(settings_warnings, 0);
}

#[tokio::test]
async fn dashboard_health_requires_membership_and_keeps_sticks_and_judges_in_their_org() {
    let Some(app) = two_organizations() else {
        return;
    };
    let ana = cookie_for(&app, "ana@example.org").await;
    let bo = cookie_for(&app, "bo@example.org").await;
    let mine = "/api/v1/orgs/default/health";
    let theirs = "/api/v1/orgs/other/health";
    assert_eq!(
        send(&app, "GET", mine, "", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, "GET", theirs, &ana, None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/api/v1/orgs/default/sticks",
            &ana,
            Some(&stick("health-stick", TOKEN))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        heartbeat_status(&app, "health-stick", TOKEN).await,
        StatusCode::OK
    );
    let contest = json!({
        "default_profile_id": null,
        "rounds": [{"judge": "codeforces", "round_id": 42}]
    });
    let (status, data) = send(
        &app,
        "PUT",
        "/api/v1/orgs/default/contests/Health%20round",
        &ana,
        Some(&contest),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{data}");
    let (status, data) = send(&app, "GET", mine, &ana, None).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["sticks"][0]["stick_id"], "health-stick");
    assert!(data["sticks"][0]["last_heartbeat"].is_string());
    assert!(data["sticks"][0]["last_upload"].is_null());
    assert_eq!(data["judges"][0]["contest"], "Health round");
    assert!(data["judges"][0]["last_success"].is_null());
    assert_eq!(data["queueing"], false);
    assert!(data["queue_counts"].is_null());
    assert!(
        data["last_hour"].is_object(),
        "the operator admin sees Hub-wide counters"
    );
    // A Viewer of the operator organization still gets no Hub-wide counters, but keeps the tables.
    let dan = cookie_for(&app, "dan@example.org").await;
    let (status, data) = send(&app, "GET", mine, &dan, None).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    for field in [
        "version",
        "uptime_seconds",
        "queueing",
        "queue_counts",
        "last_hour",
    ] {
        assert!(data.get(field).is_none(), "{field}: {data}");
    }
    assert_eq!(data["sticks"][0]["stick_id"], "health-stick");
    let (status, data) = send(&app, "GET", theirs, &bo, None).await;
    // A customer organization's admin must not see Hub-wide counters of every tenant.
    assert!(
        data.get("last_hour").is_none() && data.get("version").is_none(),
        "{data}"
    );
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["sticks"], json!([]));
    assert_eq!(data["judges"], json!([]));
}

#[tokio::test]
async fn public_incidents_are_editable_only_by_an_operator_admin() {
    let Some(app) = two_organizations() else {
        return;
    };
    let ana = cookie_for(&app, "ana@example.org").await;
    let bo = cookie_for(&app, "bo@example.org").await;
    let edit = |slug: &str, cookie: &str| {
        Request::put(format!("/api/v1/orgs/{slug}/status/incidents"))
            .header("host", "hub.example.org")
            .header("origin", "https://hub.example.org")
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::empty())
            .expect("request")
    };
    // `other` is a customer: its owner may not write the platform-wide list.
    assert_eq!(
        call(&app, edit("other", &bo)).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, edit("default", &ana)).await.0,
        StatusCode::NO_CONTENT
    );
}

/// The cache serves a view for a few seconds per organization. A heartbeat or an event shows after
/// that, but a command, a setting or a registration shows at once, and never across organizations.
#[tokio::test]
#[allow(clippy::too_many_lines)] // One story, in order.
async fn the_stick_list_is_cached_per_organization_and_every_write_refreshes_it() {
    let Some((app, hub, [default_id, other_id])) = two_organizations_with(true) else {
        return;
    };
    let ana = cookie_for(&app, "ana@example.org").await;
    let bo = cookie_for(&app, "bo@example.org").await;
    let (mine, theirs) = ("/api/v1/orgs/default/sticks", "/api/v1/orgs/other/sticks");
    let (status, _) = send(&app, "POST", mine, &ana, Some(&stick("stick-1", TOKEN))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, "POST", theirs, &bo, Some(&stick("stick-2", TOKEN))).await;
    assert_eq!(status, StatusCode::OK);

    let first = hub.sticks_cached(&default_id).expect("sticks");
    assert!(Arc::ptr_eq(
        &first,
        &hub.sticks_cached(&default_id).expect("sticks")
    ));
    // A heartbeat only expires the view by time: it is not on the list yet.
    assert_eq!(
        heartbeat_status(&app, "stick-1", TOKEN).await,
        StatusCode::OK
    );
    let (_, list) = send(&app, "GET", mine, &ana, None).await;
    assert!(list[0]["last"].is_null(), "{list}");
    // One organization never sees the other's view, cached or not.
    let (_, other) = send(&app, "GET", theirs, &bo, None).await;
    assert_eq!(other.as_array().map(Vec::len), Some(1));
    assert_eq!(other[0]["stick_id"], "stick-2");
    assert!(!Arc::ptr_eq(
        &first,
        &hub.sticks_cached(&other_id).expect("sticks")
    ));

    // An event only expires the view by time too, so steady stick traffic does not defeat the cache.
    let before_event = hub.sticks_cached(&default_id).expect("sticks");
    let event = json!({"stick_id": "stick-1", "boot_id": "b", "seq": 1, "prev_hash": "",
        "sent_at": "2026-11-13T10:00:00Z", "kind": "submission",
        "payload": {"platform": "codeforces", "contest_id": "2042"}});
    assert_eq!(
        signed_report(&app, "/api/v1/events", "stick-1", TOKEN, &event).await,
        StatusCode::OK
    );
    assert!(Arc::ptr_eq(
        &before_event,
        &hub.sticks_cached(&default_id).expect("sticks")
    ));

    // A command, and a setting, each leave a view behind that the next read replaces.
    let held = hub.sticks_cached(&default_id).expect("sticks");
    let command = json!({"action": {"type": "message", "text": "hello"}});
    let path = "/api/v1/orgs/default/sticks/stick-1/commands";
    let (status, answer) = send(&app, "POST", path, &ana, Some(&command)).await;
    assert!(status.is_success(), "{answer}");
    let after_command = hub.sticks_cached(&default_id).expect("sticks");
    assert!(!Arc::ptr_eq(&held, &after_command));
    let contest = json!({"default_profile_id": null, "rounds": []});
    let (status, answer) = send(
        &app,
        "PUT",
        "/api/v1/orgs/default/contests/Spring",
        &ana,
        Some(&contest),
    )
    .await;
    assert!(status.is_success(), "{answer}");
    let sites = json!({"contest": "Spring", "add": ["b.example.org"]});
    let before_sites = hub.sticks_cached(&default_id).expect("sticks");
    // The contest write alone replaced the view: the allowed-sites write below must not get the credit.
    assert!(!Arc::ptr_eq(&after_command, &before_sites));
    let (status, answer) = send(
        &app,
        "POST",
        "/api/v1/orgs/default/allowed-sites",
        &ana,
        Some(&sites),
    )
    .await;
    assert!(status.is_success(), "{answer}");
    let after_sites = hub.sticks_cached(&default_id).expect("sticks");
    assert!(!Arc::ptr_eq(&before_sites, &after_sites));

    // A heartbeat that reports another list than the contest's makes the Hub queue its own command,
    // and that shows at once too.
    let mut beat = heartbeat_body("stick-1");
    beat["seq"] = json!(2);
    beat["allowed_sites_sha256"] = json!(ck_protocol::allowed_sites_sha256(&[]));
    assert_eq!(
        signed_report(&app, "/api/v1/heartbeat", "stick-1", TOKEN, &beat).await,
        StatusCode::OK
    );
    let queued = hub
        .commands_of_stick(&default_id, "stick-1")
        .expect("history")
        .expect("a stick");
    assert!(
        queued
            .iter()
            .any(|c| matches!(c.action, ck_protocol::Action::SetAllowedSites { .. })),
        "the Hub queued its own list command"
    );
    assert!(!Arc::ptr_eq(
        &after_sites,
        &hub.sticks_cached(&default_id).expect("sticks")
    ));
}
