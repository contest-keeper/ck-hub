use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ck_hub::{Hub, PasswordCost, Registry, Role, Store, router};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest of a picture";
/// A whole 1x1 lossless WEBP picture.
const WEBP: &[u8] =
    b"RIFF\x1a\0\0\0WEBPVP8L\x0e\0\0\0\x2f\0\0\0\0\x07\x10\x11\xfd\x0f\x44\x44\xff\x03";
/// The same picture in the extended format, after an odd-sized colour profile and an empty
/// unknown chunk.
const WEBP_EXTENDED: &[u8] =
    b"RIFF\x3e\0\0\0WEBPVP8X\x0a\0\0\0 \0\0\0\0\0\0\0\0\0ICCP\x01\0\0\0x\0cust\0\0\0\0VP8L\x0e\0\0\0\x2f\0\0\0\0\x07\x10\x11\xfd\x0fDD\xff\x03";
/// A 1x1 animation of two frames.
const WEBP_ANIMATED: &[u8] =
    b"RIFF\x84\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0ANIM\x06\0\0\0\0\0\0\0\0\0ANMF\x26\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x02VP8L\x0e\0\0\0\x2f\0\0\0\0\x07\x10\x11\xfd\x0fDD\xff\x03ANMF\x2a\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0VP8L\x11\0\0\0\x2f\0\0\0\0\x07\xd0\xff\xfe\xf7\xbf\xff\x81\x88\xe8\x7f\0\0";

struct Setup {
    app: Router,
    hub: Arc<Hub>,
    store: Arc<TestCosmos>,
    org_one: String,
    ana: String,
    bob: String,
    vera: String,
}

async fn setup() -> Option<Setup> {
    setup_with(None).await
}

async fn setup_with(key: Option<&str>) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let mut hub = Hub::new(
        Registry::empty(),
        Arc::clone(&store) as _,
        None,
        Box::new(time::OffsetDateTime::now_utc),
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    if let Some(key) = key {
        hub = hub.with_secret_key(ck_hub::SecretBox::from_base64(key).expect("key"));
    }
    for who in ["ana", "bob", "vera"] {
        hub.create_user(&format!("{who}@example.org"), PASSWORD)
            .expect("user");
    }
    let org_one = hub
        .create_organization("one", "One", "ana@example.org")
        .expect("one")
        .id;
    hub.create_organization("two", "Two", "bob@example.org")
        .expect("two");
    hub.add_member("one", "vera@example.org", Role::Viewer)
        .expect("vera");
    let hub = Arc::new(hub);
    let app = router(Arc::clone(&hub));
    Some(Setup {
        ana: cookie_for(&app, "ana").await,
        bob: cookie_for(&app, "bob").await,
        vera: cookie_for(&app, "vera").await,
        app,
        hub,
        store,
        org_one,
    })
}

async fn cookie_for(app: &Router, who: &str) -> String {
    let request = Request::post("/api/v1/login")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "email": format!("{who}@example.org"), "password": PASSWORD }).to_string(),
        ))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    response.headers()["set-cookie"]
        .to_str()
        .expect("text")
        .split(';')
        .next()
        .expect("cookie")
        .to_owned()
}

struct Answer {
    cache_control: Option<String>,
    status: StatusCode,
    content_type: Option<String>,
    bytes: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let response = app
        .clone()
        .oneshot(request.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let cache_control = response
        .headers()
        .get("cache-control")
        .map(|v| v.to_str().expect("text").to_owned());
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().expect("text").to_owned());
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    Answer {
        cache_control,
        status,
        content_type,
        bytes,
    }
}

fn picture(name: &str, bytes: &[u8]) -> Value {
    json!({ "name": name, "data_base64": STANDARD.encode(bytes) })
}

fn profile(name: &str, wallpaper: Value) -> Value {
    let mut body = json!({ "name": name, "settings": { "contest": name, "fps": 30 } });
    body["wallpaper"] = wallpaper;
    body
}

async fn put(s: &Setup, cookie: &str, id: &str, body: Value) -> Answer {
    send(
        &s.app,
        "PUT",
        &format!("/api/v1/profiles/{id}"),
        Some(cookie),
        Some(body),
    )
    .await
}

#[tokio::test]
async fn a_profile_is_saved_listed_read_and_its_wallpaper_served() {
    let Some(s) = setup().await else { return };
    let saved = put(
        &s,
        &s.ana,
        "p-1",
        profile("Finals", picture("wall.png", PNG)),
    )
    .await;
    assert_eq!(saved.status, StatusCode::NO_CONTENT);

    let list = send(&s.app, "GET", "/api/v1/profiles", Some(&s.ana), None).await;
    assert_eq!(list.status, StatusCode::OK);
    let list = list.json();
    assert_eq!(list.as_array().expect("array").len(), 1);
    assert_eq!(list[0]["id"], "p-1");
    assert_eq!(list[0]["name"], "Finals");
    assert!(list[0]["updated_at"].is_string());
    assert_eq!(list[0]["default_for"], json!([]));

    let one = send(&s.app, "GET", "/api/v1/profiles/p-1", Some(&s.ana), None).await;
    let one = one.json();
    assert_eq!(one["settings"], json!({ "contest": "Finals", "fps": 30 }));
    assert_eq!(one["wallpaper"], json!({ "name": "wall.png" }));
    assert!(one["updated_at"].is_string());

    let wall = send(
        &s.app,
        "GET",
        "/api/v1/profiles/p-1/wallpaper",
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(wall.status, StatusCode::OK);
    assert_eq!(wall.content_type.as_deref(), Some("image/png"));
    assert_eq!(wall.bytes, PNG);
}

#[tokio::test]
async fn saving_again_replaces_the_profile_and_keeps_one_row() {
    let Some(s) = setup().await else { return };
    put(&s, &s.ana, "p-1", profile("Old", picture("wall.png", PNG))).await;
    let jpg = b"\xff\xd8\xff\xe0jpeg bytes";
    let again = put(&s, &s.ana, "p-1", profile("New", picture("photo.JPG", jpg))).await;
    assert_eq!(again.status, StatusCode::NO_CONTENT);

    let list = send(&s.app, "GET", "/api/v1/profiles", Some(&s.ana), None)
        .await
        .json();
    assert_eq!(list.as_array().expect("array").len(), 1);
    assert_eq!(list[0]["name"], "New");
    let wall = send(
        &s.app,
        "GET",
        "/api/v1/profiles/p-1/wallpaper",
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(wall.content_type.as_deref(), Some("image/jpeg"));
    assert_eq!(wall.bytes, jpg);

    put(&s, &s.ana, "p-1", profile("New", Value::Null)).await;
    let one = send(&s.app, "GET", "/api/v1/profiles/p-1", Some(&s.ana), None)
        .await
        .json();
    assert_eq!(one["wallpaper"], Value::Null);
    let wall = send(
        &s.app,
        "GET",
        "/api/v1/profiles/p-1/wallpaper",
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(wall.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn another_organization_cannot_see_change_or_delete_a_profile() {
    let Some(s) = setup().await else { return };
    put(&s, &s.ana, "p-1", profile("Ours", picture("wall.png", PNG))).await;

    let list = send(&s.app, "GET", "/api/v1/profiles", Some(&s.bob), None)
        .await
        .json();
    assert_eq!(list, json!([]));
    for path in ["/api/v1/profiles/p-1", "/api/v1/profiles/p-1/wallpaper"] {
        let answer = send(&s.app, "GET", path, Some(&s.bob), None).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
    }
    let deleted = send(&s.app, "DELETE", "/api/v1/profiles/p-1", Some(&s.bob), None).await;
    assert_eq!(deleted.status, StatusCode::NOT_FOUND);

    // The same id in another organization is a profile of its own and leaves ours alone.
    put(&s, &s.bob, "p-1", profile("Theirs", Value::Null)).await;
    let ours = send(&s.app, "GET", "/api/v1/profiles/p-1", Some(&s.ana), None)
        .await
        .json();
    assert_eq!(ours["name"], "Ours");
    assert_eq!(ours["wallpaper"], json!({ "name": "wall.png" }));
}

#[tokio::test]
async fn deleting_removes_the_profile() {
    let Some(s) = setup().await else { return };
    put(&s, &s.ana, "p-1", profile("Finals", Value::Null)).await;
    let deleted = send(&s.app, "DELETE", "/api/v1/profiles/p-1", Some(&s.ana), None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let gone = send(&s.app, "GET", "/api/v1/profiles/p-1", Some(&s.ana), None).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    let again = send(&s.app, "DELETE", "/api/v1/profiles/p-1", Some(&s.ana), None).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_profile_a_contest_starts_from_is_deleted_only_when_forced() {
    let Some(s) = setup_with(Some(&STANDARD.encode([9u8; 32]))).await else {
        return;
    };
    let mut body = wifi_profile("venue", Some("hunter2-hunter2"));
    body["wallpaper"] = picture("wall.png", PNG);
    put(&s, &s.ana, "p-1", body).await;
    let contest = ck_hub::Contest {
        name: "Spring".to_owned(),
        default_profile_id: Some("p-1".to_owned()),
        rounds: vec![],
        notice_language: None,
        starts_at: None,
        ends_at: None,
    };
    s.store.put_contest(&s.org_one, &contest).expect("contest");
    let path = "/api/v1/orgs/one/profiles/p-1";

    let refused = send(&s.app, "DELETE", path, Some(&s.ana), None).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.json()["contests"], json!(["Spring"]));
    let kept = send(&s.app, "GET", path, Some(&s.ana), None).await;
    assert_eq!(kept.status, StatusCode::OK);

    let forced = send(
        &s.app,
        "DELETE",
        &format!("{path}?force=true"),
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(forced.status, StatusCode::NO_CONTENT);
    let wall = send(
        &s.app,
        "GET",
        &format!("{path}/wallpaper"),
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(wall.status, StatusCode::NOT_FOUND);
    // The contest loses its default, or the Hub would refuse its next save for an unknown profile.
    let spring = s
        .store
        .contest(&s.org_one, "Spring")
        .expect("read")
        .expect("contest");
    assert_eq!(spring.default_profile_id, None);
    // A new profile with the same id and network must not find the old sealed password.
    put(&s, &s.ana, "p-1", wifi_profile("venue", None)).await;
    let password = send(
        &s.app,
        "GET",
        &format!("{path}/wifi-password"),
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(password.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn it_needs_a_session_and_the_admin_role() {
    let Some(s) = setup().await else { return };
    put(&s, &s.ana, "p-1", profile("Finals", Value::Null)).await;
    for (method, path) in [
        ("GET", "/api/v1/profiles"),
        ("GET", "/api/v1/profiles/p-1"),
        ("GET", "/api/v1/profiles/p-1/wallpaper"),
        ("PUT", "/api/v1/profiles/p-1"),
        ("DELETE", "/api/v1/profiles/p-1"),
    ] {
        let none = send(&s.app, method, path, None, Some(profile("x", Value::Null))).await;
        assert_eq!(none.status, StatusCode::UNAUTHORIZED, "{method} {path}");
        let viewer = send(
            &s.app,
            method,
            path,
            Some(&s.vera),
            Some(profile("x", Value::Null)),
        )
        .await;
        assert_eq!(viewer.status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

#[tokio::test]
async fn wallpaper_names_must_be_plain_picture_names() {
    let Some(s) = setup().await else { return };
    for name in [
        "../wall.png",
        "a/wall.png",
        "a\\wall.png",
        ".",
        "..",
        "",
        "wall.gif",
        "wall",
        "wall.svg",
        "wall.png\n",
        ".png.exe",
    ] {
        let answer = put(&s, &s.ana, "p-1", profile("x", picture(name, PNG))).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{name:?}");
    }
    for name in ["wall.png", "WALL.PNG", "a b.jpeg", "x.jpg", "x.webp"] {
        let bytes: &[u8] = if name.ends_with("png") || name.ends_with("PNG") {
            PNG
        } else if name.ends_with("webp") {
            WEBP
        } else {
            b"\xff\xd8\xffdata"
        };
        let answer = put(&s, &s.ana, "p-1", profile("x", picture(name, bytes))).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT, "{name:?}");
    }
    let list = send(&s.app, "GET", "/api/v1/profiles", Some(&s.ana), None)
        .await
        .json();
    assert_eq!(list.as_array().expect("array").len(), 1);
}

#[tokio::test]
async fn the_wallpaper_must_be_the_picture_its_name_says() {
    let Some(s) = setup().await else { return };
    let wrong = put(
        &s,
        &s.ana,
        "p-1",
        profile("x", picture("wall.png", b"<svg onload=x>")),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    // A RIFF file that is not a WEBP picture, such as a sound.
    let sound = put(
        &s,
        &s.ana,
        "p-1",
        profile("x", picture("wall.webp", b"RIFF\x04\0\0\0WAVEdata")),
    )
    .await;
    assert_eq!(sound.status, StatusCode::BAD_REQUEST);
    // A WEBP file that was cut short.
    let cut = put(
        &s,
        &s.ana,
        "p-1",
        profile("x", picture("wall.webp", b"RIFF\xff\0\0\0WEBPVP8Ldata")),
    )
    .await;
    assert_eq!(cut.status, StatusCode::BAD_REQUEST);
    for bytes in [WEBP_EXTENDED, WEBP_ANIMATED] {
        let whole = put(&s, &s.ana, "p-2", profile("x", picture("wall.webp", bytes))).await;
        assert_eq!(whole.status, StatusCode::NO_CONTENT, "{bytes:?}");
    }
    // No picture chunk, an empty one, or one that runs past the declared length.
    for bytes in [
        &b"RIFF\x10\0\0\0WEBPVP8Q\x04\0\0\0data"[..],
        b"RIFF\x0c\0\0\0WEBPVP8L\0\0\0\0",
        b"RIFF\x10\0\0\0WEBPVP8L\x05\0\0\0data",
        // A picture of odd length without its padding byte.
        b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0data!",
        // An extended header with no picture after it.
        b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0",
        // An animation frame with its 16-byte header and no picture.
        b"RIFF\x2e\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0ANMF\x10\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
    ] {
        let bad = put(&s, &s.ana, "p-1", profile("x", picture("wall.webp", bytes))).await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{bytes:?}");
    }
    let broken = put(
        &s,
        &s.ana,
        "p-1",
        profile("x", json!({ "name": "wall.png", "data_base64": "%%%" })),
    )
    .await;
    assert_eq!(broken.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sizes_are_limited() {
    let Some(s) = setup().await else { return };
    let mut big = PNG.to_vec();
    big.resize(5 * 1024 * 1024 + 1, 0);
    let too_big = put(&s, &s.ana, "p-1", profile("x", picture("wall.png", &big))).await;
    assert_eq!(too_big.status, StatusCode::PAYLOAD_TOO_LARGE);
    big.truncate(5 * 1024 * 1024);
    let fits = put(&s, &s.ana, "p-1", profile("x", picture("wall.png", &big))).await;
    assert_eq!(fits.status, StatusCode::NO_CONTENT);

    let settings = json!({ "text": "a".repeat(300 * 1024) });
    let heavy = put(
        &s,
        &s.ana,
        "p-2",
        json!({ "name": "x", "settings": settings, "wallpaper": null }),
    )
    .await;
    assert_eq!(heavy.status, StatusCode::PAYLOAD_TOO_LARGE);

    let huge = "a".repeat(20 * 1024 * 1024);
    let flood = put(
        &s,
        &s.ana,
        "p-3",
        json!({ "name": "x", "settings": { "t": huge }, "wallpaper": null }),
    )
    .await;
    assert_eq!(flood.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn ids_and_names_are_checked() {
    let Some(s) = setup().await else { return };
    for id in ["a.b", "a%20b", &"x".repeat(65)] {
        let answer = put(&s, &s.ana, id, profile("x", Value::Null)).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{id}");
    }
    let blank = put(&s, &s.ana, "p-1", profile("  ", Value::Null)).await;
    assert_eq!(blank.status, StatusCode::BAD_REQUEST);
    let long = put(&s, &s.ana, "p-1", profile(&"n".repeat(201), Value::Null)).await;
    assert_eq!(long.status, StatusCode::BAD_REQUEST);
    let not_a_profile = send(
        &s.app,
        "PUT",
        "/api/v1/profiles/p-1",
        Some(&s.ana),
        Some(json!({ "name": "x" })),
    )
    .await;
    assert_eq!(not_a_profile.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_stranger_is_refused_before_a_big_profile_is_read() {
    let Some(s) = setup().await else { return };
    let huge = "a".repeat(20 * 1024 * 1024);
    let body = json!({ "name": "x", "settings": { "t": huge }, "wallpaper": null });
    let answer = send(&s.app, "PUT", "/api/v1/profiles/p-9", None, Some(body)).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

fn wifi_profile(ssid: &str, password: Option<&str>) -> Value {
    let mut wifi = json!({ "ssid": ssid });
    if let Some(password) = password {
        wifi["password"] = json!(password);
    }
    json!({ "name": "W", "settings": { "wifi": wifi } })
}

async fn read_wifi(s: &Setup, cookie: &str) -> Value {
    let one = send(&s.app, "GET", "/api/v1/profiles/w", Some(cookie), None).await;
    assert_eq!(one.cache_control.as_deref(), Some("private, no-store"));
    assert!(!String::from_utf8_lossy(&one.bytes).contains("hunter2"));
    one.json()["settings"]["wifi"].clone()
}

fn stored_wifi_password(s: &Setup, id: &str) -> Option<String> {
    s.hub
        .profile(&s.org_one, id)
        .expect("read")?
        .settings
        .get("wifi")?
        .get("password")?
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn the_wifi_password_is_kept_encrypted_and_never_returned_over_http() {
    let Some(s) = setup_with(Some(&STANDARD.encode([9u8; 32]))).await else {
        return;
    };
    put(
        &s,
        &s.ana,
        "w",
        wifi_profile("venue", Some("hunter2-hunter2")),
    )
    .await;
    let wifi = read_wifi(&s, &s.ana).await;
    assert_eq!(wifi, json!({ "ssid": "venue" }));
    assert_eq!(
        stored_wifi_password(&s, "w").as_deref(),
        Some("hunter2-hunter2")
    );
    // A save from a client that does not hold the password keeps it encrypted for the same network.
    put(&s, &s.ana, "w", wifi_profile("venue", None)).await;
    assert_eq!(read_wifi(&s, &s.ana).await, json!({ "ssid": "venue" }));
    assert_eq!(
        stored_wifi_password(&s, "w").as_deref(),
        Some("hunter2-hunter2")
    );
    // A client cannot plant an encrypted value.
    let mut forged = wifi_profile("venue", None);
    forged["settings"]["wifi"]["password_enc"] = json!("AAAA");
    put(&s, &s.ana, "w", forged).await;
    assert_eq!(read_wifi(&s, &s.ana).await, json!({ "ssid": "venue" }));
    assert_eq!(
        stored_wifi_password(&s, "w").as_deref(),
        Some("hunter2-hunter2")
    );
    // Another network never gets the old password.
    put(&s, &s.ana, "w", wifi_profile("elsewhere", None)).await;
    assert_eq!(read_wifi(&s, &s.ana).await, json!({ "ssid": "elsewhere" }));
    assert_eq!(stored_wifi_password(&s, "w"), None);
}

#[tokio::test]
async fn the_page_learns_whether_a_wifi_password_is_saved_and_can_remove_it() {
    let Some(s) = setup_with(Some(&STANDARD.encode([9u8; 32]))).await else {
        return;
    };
    put(
        &s,
        &s.ana,
        "w",
        wifi_profile("venue", Some("hunter2-hunter2")),
    )
    .await;
    let path = "/api/v1/orgs/one/profiles/w";
    let shown = send(&s.app, "GET", path, Some(&s.ana), None).await;
    assert_eq!(shown.json()["wifi_password_saved"], json!(true));
    assert!(!String::from_utf8_lossy(&shown.bytes).contains("hunter2"));
    let edit = |remove: Value| {
        send(
            &s.app,
            "PUT",
            "/api/v1/orgs/one/profiles/w/settings",
            Some(&s.ana),
            Some(
                json!({ "name": "w", "settings": { "wifi": { "ssid": "venue" } }, "clear_wifi_password": remove }),
            ),
        )
    };
    // Without the flag the saved password stays; with it, it goes.
    assert_eq!(edit(json!(false)).await.status, StatusCode::NO_CONTENT);
    assert_eq!(
        stored_wifi_password(&s, "w").as_deref(),
        Some("hunter2-hunter2")
    );
    assert_eq!(edit(json!(true)).await.status, StatusCode::NO_CONTENT);
    assert_eq!(stored_wifi_password(&s, "w"), None);
    let shown = send(&s.app, "GET", path, Some(&s.ana), None).await;
    assert_eq!(shown.json()["wifi_password_saved"], json!(false));
}

#[derive(Clone, Default)]
struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn only_an_admin_of_the_organization_reads_the_wifi_password_and_it_is_not_logged() {
    let Some(s) = setup_with(Some(&STANDARD.encode([9u8; 32]))).await else {
        return;
    };
    // This thread only, where the handlers run: a global one would log every other test's traffic.
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    put(
        &s,
        &s.ana,
        "w",
        wifi_profile("venue", Some("hunter2-hunter2")),
    )
    .await;
    put(&s, &s.ana, "open", wifi_profile("cafe", None)).await;
    let path = "/api/v1/orgs/one/profiles/w/wifi-password";

    let admin = send(&s.app, "GET", path, Some(&s.ana), None).await;
    assert_eq!(admin.status, StatusCode::OK);
    assert_eq!(admin.json(), json!({ "password": "hunter2-hunter2" }));
    assert_eq!(admin.cache_control.as_deref(), Some("private, no-store"));
    let refused = [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&s.vera), StatusCode::FORBIDDEN),
        // Bob is an admin, but of another organization: it answers like one that does not exist.
        (Some(&s.bob), StatusCode::NOT_FOUND),
    ];
    for (cookie, status) in refused {
        let answer = send(&s.app, "GET", path, cookie.map(String::as_str), None).await;
        assert_eq!(answer.status, status);
        assert_eq!(answer.cache_control.as_deref(), Some("private, no-store"));
        assert!(!String::from_utf8_lossy(&answer.bytes).contains("hunter2"));
    }
    // %FF fails in the path extractor, before the handler runs.
    let missing = [
        ("open", StatusCode::NOT_FOUND),
        ("nobody", StatusCode::NOT_FOUND),
        ("%FF", StatusCode::BAD_REQUEST),
    ];
    for (missing, status) in missing {
        let path = format!("/api/v1/orgs/one/profiles/{missing}/wifi-password");
        let answer = send(&s.app, "GET", &path, Some(&s.ana), None).await;
        assert_eq!(answer.status, status, "{missing}");
        assert_eq!(answer.cache_control.as_deref(), Some("private, no-store"));
    }
    // The profile read keeps leaving it out.
    assert_eq!(read_wifi(&s, &s.ana).await, json!({ "ssid": "venue" }));
    let logged = String::from_utf8_lossy(&log.0.lock().expect("log")).into_owned();
    assert!(!logged.contains("hunter2"), "{logged}");
}

#[tokio::test]
async fn without_a_key_the_hub_keeps_no_wifi_password() {
    let Some(s) = setup().await else { return };
    put(
        &s,
        &s.ana,
        "w",
        wifi_profile("venue", Some("hunter2-hunter2")),
    )
    .await;
    let wifi = read_wifi(&s, &s.ana).await;
    assert_eq!(wifi["ssid"], "venue");
    assert!(wifi.get("password").is_none() && wifi.get("password_enc").is_none());
}

#[tokio::test]
async fn contests_are_kept_per_organization_and_only_admins_change_them() {
    let Some(s) = setup().await else { return };
    let rounds = json!([{ "judge": "codeforces", "round_id": 1234 }]);
    let url = "/api/v1/orgs/one/contests/RCPC%202026";
    let body = json!({ "default_profile_id": "p-1", "rounds": rounds });

    // A profile that does not exist is refused; so are a second round and an unknown judge.
    let put_as = |cookie: &str, body: Value| {
        let cookie = cookie.to_owned();
        let app = s.app.clone();
        async move { send(&app, "PUT", url, Some(&cookie), Some(body)).await }
    };
    assert_eq!(
        put_as(&s.ana, body.clone()).await.status,
        StatusCode::BAD_REQUEST
    );
    put(&s, &s.ana, "p-1", profile("RCPC", Value::Null)).await;
    let two = json!({ "default_profile_id": null,
        "rounds": [rounds[0], { "judge": "vjudge", "round_id": 9 }] });
    assert_eq!(put_as(&s.ana, two).await.status, StatusCode::BAD_REQUEST);
    let unknown =
        json!({ "default_profile_id": null, "rounds": [{ "judge": "atcoder", "round_id": 1 }] });
    assert_eq!(
        put_as(&s.ana, unknown).await.status,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(
        put_as(&s.vera, body.clone()).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        put_as(&s.bob, body.clone()).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(put_as(&s.ana, body).await.status, StatusCode::NO_CONTENT);

    // A viewer may read it; another organization does not see it.
    let listed = send(
        &s.app,
        "GET",
        "/api/v1/orgs/one/contests",
        Some(&s.vera),
        None,
    )
    .await;
    assert_eq!(listed.json()[0]["name"], "RCPC 2026");
    let forge = send(&s.app, "GET", "/api/v1/profiles", Some(&s.ana), None).await;
    assert_eq!(forge.json()[0]["default_for"], json!(["RCPC 2026"]));
    assert_eq!(listed.json()[0]["rounds"], rounds);
    assert!(listed.json()[0].get("admin_password").is_none(), "viewers");
    let mut passwords = Vec::new();
    for _ in 0..2 {
        let admins = send(
            &s.app,
            "GET",
            "/api/v1/orgs/one/contests",
            Some(&s.ana),
            None,
        )
        .await;
        passwords.push(admins.json()[0]["admin_password"].clone());
    }
    let password = passwords[0].as_str().expect("a password");
    assert_eq!(password.len(), 8);
    assert!(
        password
            .chars()
            .all(|c| "ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(c))
    );
    assert_eq!(passwords[0], passwords[1], "it stays");
    let other = send(
        &s.app,
        "GET",
        "/api/v1/orgs/two/contests",
        Some(&s.bob),
        None,
    )
    .await;
    assert_eq!(other.json(), json!([]));

    let gone = |cookie: &str| {
        let cookie = cookie.to_owned();
        let app = s.app.clone();
        async move { send(&app, "DELETE", url, Some(&cookie), None).await }
    };
    assert_eq!(gone(&s.vera).await.status, StatusCode::FORBIDDEN);
    assert_eq!(gone(&s.ana).await.status, StatusCode::NO_CONTENT);
    assert_eq!(gone(&s.ana).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_hub_edits_a_profile_without_losing_its_wallpaper_or_showing_the_wifi_password() {
    let Some(s) = setup_with(Some(&STANDARD.encode([9u8; 32]))).await else {
        return;
    };
    let mut body = profile("Finals", picture("wall.png", PNG));
    body["settings"]["wifi"] = json!({ "ssid": "venue", "password": "hunter2hunter2" });
    put(&s, &s.ana, "p-1", body).await;

    let shown = send(
        &s.app,
        "GET",
        "/api/v1/orgs/one/profiles/p-1",
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(shown.json()["settings"]["wifi"], json!({ "ssid": "venue" }));
    assert_eq!(shown.cache_control.as_deref(), Some("private, no-store"));
    assert!(!String::from_utf8_lossy(&shown.bytes).contains("hunter2"));

    let edit = |who: &str, id: &str, org: &str| {
        let (app, cookie, id, org) = (s.app.clone(), who.to_owned(), id.to_owned(), org.to_owned());
        async move {
            let path = format!("/api/v1/orgs/{org}/profiles/{id}/settings");
            let settings = json!({ "contest": "RCPC", "wifi": { "ssid": "venue" } });
            send(
                &app,
                "PUT",
                &path,
                Some(&cookie),
                Some(json!({ "name": "RCPC", "settings": settings })),
            )
            .await
        }
    };
    assert_eq!(
        edit(&s.vera, "p-1", "one").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        edit(&s.ana, "nope", "one").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        edit(&s.ana, "p-1", "one").await.status,
        StatusCode::NO_CONTENT
    );

    // Legacy Forge read still gets metadata and wallpaper name, never plaintext or sealed wifi password.
    let forge_answer = send(&s.app, "GET", "/api/v1/profiles/p-1", Some(&s.ana), None).await;
    assert!(!String::from_utf8_lossy(&forge_answer.bytes).contains("hunter2"));
    assert_eq!(
        forge_answer.cache_control.as_deref(),
        Some("private, no-store")
    );
    let forge = forge_answer.json();
    assert_eq!(forge["name"], "RCPC");
    assert_eq!(forge["wallpaper"], json!({ "name": "wall.png" }));
    assert_eq!(forge["settings"]["wifi"], json!({ "ssid": "venue" }));
}

/// The setup guide makes a profile with an id of its own through the route Keeper Forge uses, and the Hub's own
/// form edits it afterwards.
#[tokio::test]
async fn a_profile_made_by_the_setup_guide_is_read_back_and_edited() {
    let Some(s) = setup().await else { return };
    let settings = json!({
        "contest": { "name": "Finals", "platform": "codeforces", "contest_id": "1842" },
        "team": "", "site": "", "allowed_domains": ["codeforces.com"],
        "recording": { "mode": "low" }, "block_bluetooth": false, "identity_required": "name"
    });
    let made = put(
        &s,
        &s.ana,
        "p-9fk3x0a1b2c3",
        json!({ "name": "Finals", "settings": settings, "wallpaper": null }),
    )
    .await;
    assert_eq!(made.status, StatusCode::NO_CONTENT);
    // A client-made id outside A-Za-z0-9_- is refused.
    let bad = put(
        &s,
        &s.ana,
        "p%2F..",
        json!({ "name": "x", "settings": {}, "wallpaper": null }),
    )
    .await;
    assert_ne!(bad.status, StatusCode::NO_CONTENT);

    let shown = send(
        &s.app,
        "GET",
        "/api/v1/orgs/one/profiles/p-9fk3x0a1b2c3",
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(shown.json()["settings"], settings);
    let mut edited = settings.clone();
    edited["identity_required"] = json!("none");
    let edit = send(
        &s.app,
        "PUT",
        "/api/v1/orgs/one/profiles/p-9fk3x0a1b2c3/settings",
        Some(&s.ana),
        Some(json!({ "name": "Finals", "settings": edited })),
    )
    .await;
    assert_eq!(edit.status, StatusCode::NO_CONTENT);

    // The language and the offline docs bookmarks are kept; a bad language or address is refused.
    let mut with_docs = settings.clone();
    with_docs["language"] = json!("cpp");
    with_docs["branding"] = json!({ "bookmarks": [
        { "title": "cppreference", "url": "file:///opt/ck-docs/cppreference/index.html" }
    ] });
    let edit_with = async |settings: Value| {
        send(
            &s.app,
            "PUT",
            "/api/v1/orgs/one/profiles/p-9fk3x0a1b2c3/settings",
            Some(&s.ana),
            Some(json!({ "name": "Finals", "settings": settings })),
        )
        .await
        .status
    };
    assert_eq!(edit_with(with_docs.clone()).await, StatusCode::NO_CONTENT);
    let mut bad_language = with_docs.clone();
    bad_language["language"] = json!("C++");
    assert_ne!(edit_with(bad_language).await, StatusCode::NO_CONTENT);
    let mut bad_url = with_docs;
    bad_url["branding"]["bookmarks"][0]["url"] = json!("file:///opt/ck-docs/../etc/passwd");
    assert_ne!(edit_with(bad_url).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn an_account_in_several_organizations_saves_reads_and_deletes_in_the_one_it_names() {
    let Some(s) = setup().await else { return };
    s.hub
        .add_member("two", "ana@example.org", Role::Admin)
        .expect("ana joins two");
    let body = profile("Finals", picture("wall.png", PNG));

    // The routes without an organization still refuse an account that has several.
    let legacy = put(&s, &s.ana, "p-1", body.clone()).await;
    assert_eq!(legacy.status, StatusCode::CONFLICT);

    let one = "/api/v1/orgs/one/profiles/p-1";
    let two = "/api/v1/orgs/two/profiles/p-1";
    let saved = send(&s.app, "PUT", one, Some(&s.ana), Some(body)).await;
    assert_eq!(saved.status, StatusCode::NO_CONTENT);

    let read = send(&s.app, "GET", one, Some(&s.ana), None).await.json();
    assert_eq!(read["name"], "Finals");
    assert_eq!(read["wallpaper"], json!({ "name": "wall.png" }));
    let wall = send(
        &s.app,
        "GET",
        &format!("{one}/wallpaper"),
        Some(&s.ana),
        None,
    )
    .await;
    assert_eq!(wall.bytes, PNG);
    let list = send(
        &s.app,
        "GET",
        "/api/v1/orgs/one/profiles",
        Some(&s.ana),
        None,
    )
    .await
    .json();
    assert_eq!(list[0]["id"], "p-1");
    assert_eq!(list[0]["default_for"], json!([]));

    // The other organization of the same account has nothing, and deleting there removes nothing here.
    let other = send(&s.app, "GET", two, Some(&s.ana), None).await;
    assert_eq!(other.status, StatusCode::NOT_FOUND);
    let none = send(&s.app, "DELETE", two, Some(&s.ana), None).await;
    assert_eq!(none.status, StatusCode::NOT_FOUND);

    let gone = send(&s.app, "DELETE", one, Some(&s.ana), None).await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);
    let again = send(&s.app, "GET", one, Some(&s.ana), None).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_organization_routes_check_the_session_the_membership_and_the_role() {
    let Some(s) = setup().await else { return };
    put(&s, &s.ana, "p-1", profile("Ours", Value::Null)).await;
    for (method, tail) in [("PUT", "p-1"), ("DELETE", "p-1"), ("GET", "p-1/wallpaper")] {
        let path = format!("/api/v1/orgs/one/profiles/{tail}");
        let body = Some(profile("x", Value::Null));
        let none = send(&s.app, method, &path, None, body.clone()).await;
        assert_eq!(none.status, StatusCode::UNAUTHORIZED, "{method} {path}");
        let viewer = send(&s.app, method, &path, Some(&s.vera), body.clone()).await;
        assert_eq!(viewer.status, StatusCode::FORBIDDEN, "{method} {path}");
        // Bob is an admin, but of another organization: it answers like one that does not exist.
        let outsider = send(&s.app, method, &path, Some(&s.bob), body).await;
        assert_eq!(outsider.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    let ours = send(&s.app, "GET", "/api/v1/profiles/p-1", Some(&s.ana), None).await;
    assert_eq!(ours.json()["name"], "Ours");
}

#[tokio::test]
async fn a_hostile_organization_name_finds_nothing_and_writes_nothing() {
    let Some(s) = setup().await else { return };
    let long = "a".repeat(5000);
    for slug in [
        "nope",
        "..%2Fone",
        "one%2F..%2Ftwo",
        "one%00",
        "one'%20OR%20'1'='1",
        "%E2%80%AEone",
        long.as_str(),
    ] {
        for (method, tail) in [("PUT", ""), ("DELETE", ""), ("GET", "/wallpaper")] {
            let path = format!("/api/v1/orgs/{slug}/profiles/p-1{tail}");
            let body = Some(profile("x", Value::Null));
            let answer = send(&s.app, method, &path, Some(&s.ana), body).await;
            // A slug with a slash fails the store lookup (503 on every organization route today),
            // so only "no success" is asserted here, and that nothing was written below.
            assert!(
                !answer.status.is_success(),
                "{method} {slug}: {}",
                answer.status
            );
        }
    }
    let list = send(&s.app, "GET", "/api/v1/profiles", Some(&s.ana), None).await;
    assert_eq!(list.json(), json!([]));
}
