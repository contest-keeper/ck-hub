use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use ck_hub::{Blobs, Download, Hub, MemoryBlobs, PasswordCost, Registry, router};
use ck_protocol::MAX_DOCS_ARCHIVE_BYTES;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;

const LIBRARY: &str = "/api/v1/orgs/left/docs";
const PICKS: &str = "/api/v1/orgs/left/contests/Round/docs";
const RIGHT_PICKS: &str = "/api/v1/orgs/right/contests/Round/docs";

struct Setup {
    hub: Arc<Hub>,
    app: Router,
    clock: Arc<AtomicI64>,
}

impl Setup {
    fn new() -> Option<Self> {
        let store = TestCosmos::new()?;
        let clock = Arc::new(AtomicI64::new(OffsetDateTime::now_utc().unix_timestamp()));
        let hub_clock = Arc::clone(&clock);
        let curated = Arc::new(MemoryBlobs::default());
        let manifest = json!({ "packages": [{
            "id": "cppreference-2026.1",
            "name": "cppreference",
            "version": "2026.1",
            "filename": "cppreference-2026.1.tar.zst",
            "blob": "docs/cppreference-2026.1.tar.zst",
            "size": 21,
            "sha256": ck_crypto::sha256_hex(b"fixture"),
            "languages": ["c", "cpp"],
            "license": "CC-BY-SA-3.0",
            "attribution": "cppreference contributors"
        }] })
        .to_string();
        curated
            .put_block("docs/docs.json", "block", manifest.as_bytes())
            .expect("stage catalog");
        curated
            .commit("docs/docs.json", &["block".into()], "application/json")
            .expect("publish catalog");
        let hub = Hub::new(
            Registry::empty(),
            Arc::new(store),
            None,
            Box::new(move || {
                OffsetDateTime::from_unix_timestamp(hub_clock.load(Ordering::Relaxed))
                    .expect("fixture time")
            }),
        )
        .with_curated_docs(curated)
        .with_download(
            Download::new("ckdlabc12", "downloads", "a2V5LWZvci10ZXN0cw==").expect("test link"),
        )
        .with_recordings(Arc::new(MemoryBlobs::default()), 30)
        .with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        });
        for slug in ["left", "right"] {
            let email = format!("{slug}@example.org");
            hub.create_user(&email, &format!("fixture password for {slug}"))
                .expect("account");
            let org = hub.create_organization(slug, slug, &email).expect("org");
            hub.put_contest(&org.id, "Round", None, vec![], None, None, None)
                .expect("contest");
        }
        let hub = Arc::new(hub);
        Some(Self {
            app: router(Arc::clone(&hub)),
            hub,
            clock,
        })
    }

    fn login(&self, slug: &str) -> String {
        self.hub
            .login(
                &format!("{slug}@example.org"),
                &format!("fixture password for {slug}"),
            )
            .expect("session")
            .0
    }

    async fn call(&self, method: &str, path: &str, token: &str, body: impl Into<Body>) -> Response {
        let content_type = if method == "PUT" && path.contains("/chunks/") {
            "application/octet-stream"
        } else {
            "application/json"
        };
        self.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", content_type)
                    .body(body.into())
                    .expect("request"),
            )
            .await
            .expect("response")
    }

    async fn start(&self, token: &str, name: &str, data: &[u8]) -> String {
        let response = self.call("POST", LIBRARY, token, input(name, data)).await;
        json_answer(response, StatusCode::CREATED).await["id"]
            .as_str()
            .expect("id")
            .to_owned()
    }
}

fn input(name: &str, data: &[u8]) -> String {
    json!({ "filename": name, "size": data.len(), "blocks": [ck_crypto::sha256_hex(data)] })
        .to_string()
}

async fn json_answer(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    serde_json::from_slice(
        &to_bytes(response.into_body(), 16 * 1024)
            .await
            .expect("body"),
    )
    .expect("JSON")
}

#[tokio::test]
async fn docs_validate_type_and_hide_partial_uploads() {
    let Some(s) = Setup::new() else { return };
    let token = s.login("left");
    let data = "%PDF-1.7\n";
    let id = s.start(&token, "other.html", data.as_bytes()).await;
    let complete = format!("{LIBRARY}/{id}/complete");
    let chunk = format!("{LIBRARY}/{id}/chunks/0");
    assert_eq!(
        s.call("POST", &complete, &token, Body::empty())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        s.call("PUT", &chunk, &token, "invalid block")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.call("PUT", &chunk, &token, data).await.status(),
        StatusCode::NO_CONTENT
    );
    let list = json_answer(
        s.call("GET", LIBRARY, &token, Body::empty()).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["packages"].as_array().expect("packages").len(), 1);
    assert_eq!(
        s.call("POST", &complete, &token, Body::empty())
            .await
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        s.call("POST", &complete, &token, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn docs_quota_refuses_oversized_uploads_and_reclaims_expired_reservations() {
    let Some(s) = Setup::new() else { return };
    let token = s.login("left");
    let over = json!({ "filename": "full.txt", "size": MAX_DOCS_ARCHIVE_BYTES + 1, "blocks": [] });
    assert_eq!(
        s.call("POST", LIBRARY, &token, over.to_string())
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let full = json!({
        "filename": "abandoned.txt", "size": MAX_DOCS_ARCHIVE_BYTES,
        "blocks": vec![ck_crypto::sha256_hex(b"fixture block"); 128]
    });
    let _ = json_answer(
        s.call("POST", LIBRARY, &token, full.to_string()).await,
        StatusCode::CREATED,
    )
    .await;
    let file = input("handout.txt", b"fixture");
    assert_eq!(
        s.call("POST", LIBRARY, &token, file.clone()).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    s.clock.fetch_add(26 * 60 * 60, Ordering::Relaxed);
    let fresh = s.login("left");
    assert_eq!(
        s.call("POST", LIBRARY, &fresh, file).await.status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn docs_scope_forge_picks_and_downloads_to_the_contest_organization() {
    let Some(s) = Setup::new() else { return };
    let left = s.login("left");
    let right = s.login("right");
    let html = "<!doctype html><html><p>Generated handout</p></html>";
    let id = s.start(&left, "handout.html", html.as_bytes()).await;
    assert_eq!(
        s.call("PUT", &format!("{LIBRARY}/{id}/chunks/0"), &left, html)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let complete = format!("{LIBRARY}/{id}/complete");
    let (a, b) = tokio::join!(
        s.call("POST", &complete, &left, Body::empty()),
        s.call("POST", &complete, &left, Body::empty())
    );
    let file = json_answer(a, StatusCode::OK).await;
    assert_eq!(file, json_answer(b, StatusCode::OK).await);
    assert_eq!(file["sha256"], ck_crypto::sha256_hex(html.as_bytes()));
    let list = json_answer(
        s.call("GET", LIBRARY, &left, Body::empty()).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["packages"][0]["id"], "cppreference-2026.1");
    assert!(list["packages"][0].get("blob").is_none());

    let choices = json!({ "ids": [id, "cppreference-2026.1"] }).to_string();
    assert_eq!(
        s.call("GET", &format!("{PICKS}/{id}"), &left, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.call("PUT", RIGHT_PICKS, &right, choices.clone())
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.call("PUT", PICKS, &left, choices).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.call(
            "PUT",
            "/api/v1/orgs/left/contests/Round",
            &left,
            json!({ "rounds": [] }).to_string()
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );

    let selected = json_answer(
        s.call("GET", PICKS, &left, Body::empty()).await,
        StatusCode::OK,
    )
    .await;
    let url = selected["packages"][0]["url"]
        .as_str()
        .expect("uploaded URL");
    assert_eq!(
        s.call("GET", url, &right, Body::empty()).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.call("GET", &format!("{RIGHT_PICKS}/{id}"), &right, Body::empty())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let response = s.call("GET", url, &left, Body::empty()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename*=UTF-8''handout.html"
    );
    assert_eq!(
        to_bytes(response.into_body(), 4096).await.expect("body"),
        html
    );

    preview_stays_in_the_organization_and_sandboxed(&s, &id, &left, &right).await;

    let curated = selected["packages"][1]["url"]
        .as_str()
        .expect("curated URL");
    let response = s.call("GET", curated, &left, Body::empty()).await;
    assert_eq!(response.status(), StatusCode::FOUND);
    assert!(response.headers()["location"].to_str().expect("URL")
        .starts_with("https://ckdlabc12.blob.core.windows.net/downloads/docs/cppreference-2026.1.tar.zst?"));
}

async fn preview_stays_in_the_organization_and_sandboxed(
    s: &Setup,
    id: &str,
    left: &str,
    right: &str,
) {
    let preview = format!("{LIBRARY}/{id}/preview");
    let response = s.call("GET", &preview, left, Body::empty()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-disposition"], "inline");
    assert!(
        response.headers()["content-security-policy"]
            .to_str()
            .expect("policy")
            .starts_with("sandbox;")
    );
    assert_eq!(
        s.call("GET", &preview, right, Body::empty()).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[test]
fn docs_quota_is_atomic_and_a_stale_reservation_cannot_remove_a_completed_file() {
    use ck_hub::{DocFile, DocKind, DocUpload, Store};
    use ck_protocol::MAX_DOCS_ARCHIVE_BYTES;

    let Some(store) = TestCosmos::new() else {
        return;
    };
    let pending = |id: &str| DocUpload {
        file: DocFile {
            id: id.into(),
            name: format!("{id}.txt"),
            filename: format!("{id}.txt"),
            kind: DocKind::Text,
            size: MAX_DOCS_ARCHIVE_BYTES - 1,
            sha256: String::new(),
            languages: Vec::new(),
            version: None,
            license: None,
            attribution: None,
            description: None,
        },
        blocks: Vec::new(),
        started: 100,
    };
    let first = pending(&"1".repeat(64));
    let second = pending(&"2".repeat(64));
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| store.reserve_doc("org", &first).expect("first reservation"));
        let b = scope.spawn(|| {
            store
                .reserve_doc("org", &second)
                .expect("second reservation")
        });
        (
            a.join().expect("first writer"),
            b.join().expect("second writer"),
        )
    });
    let (reserved, refused) = match (a, b) {
        (Some(taken), None) => (taken, second),
        (None, Some(taken)) => (taken, first),
        _ => panic!("exactly one concurrent upload fits"),
    };
    assert!(
        store
            .reserve_doc("other", &refused)
            .expect("other org")
            .is_some()
    );
    let mut last_byte = refused.clone();
    last_byte.file.size = 1;
    assert!(
        store
            .reserve_doc("org", &last_byte)
            .expect("precise limit")
            .is_some()
    );
    assert!(
        store
            .forget_doc("org", &last_byte)
            .expect("expired reservation removed")
    );
    assert!(
        store
            .reserve_doc("org", &refused)
            .expect("quota still counts the first")
            .is_none()
    );
    let sha = ck_crypto::sha256_hex(b"fixture");
    let ready = store
        .publish_doc("org", &reserved, &sha)
        .expect("publish")
        .expect("present");
    assert!(ready.ready());
    assert!(
        !store
            .forget_doc("org", &reserved)
            .expect("stale upload removal")
    );
    let upload = store
        .reserve_doc("org", &reserved)
        .expect("retry")
        .expect("present");
    assert_eq!(upload.file.sha256, sha);
}

fn file_body(name: &str, data: &[u8]) -> String {
    use base64::Engine as _;
    json!({ "filename": name, "title": "Notes", "languages": ["cpp"],
        "data_base64": base64::engine::general_purpose::STANDARD.encode(data) })
    .to_string()
}

#[tokio::test]
async fn a_file_from_the_admin_computer_joins_the_library_and_markdown_is_rendered_safely() {
    let Some(s) = Setup::new() else { return };
    let (left, right) = (s.login("left"), s.login("right"));
    let url = format!("{LIBRARY}/file");
    let md = b"# Hello\n\n<script>alert(1)</script>\n\n[x](javascript:alert(2))";
    let added = json_answer(
        s.call("POST", &url, &left, file_body("notes.md", md)).await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(added["name"], "Notes");
    assert_eq!(added["filename"], "notes.tar.zst");
    assert_eq!(added["languages"], json!(["cpp"]));
    let list = json_answer(
        s.call("GET", LIBRARY, &left, Body::empty()).await,
        StatusCode::OK,
    )
    .await;
    assert!(
        list["packages"]
            .as_array()
            .expect("packages")
            .iter()
            .any(|p| p["id"] == added["id"])
    );
    let id = added["id"].as_str().expect("id");
    let preview = s
        .call(
            "GET",
            &format!("{LIBRARY}/{id}/preview"),
            &left,
            Body::empty(),
        )
        .await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert!(
        preview.headers()["content-security-policy"]
            .to_str()
            .expect("policy")
            .starts_with("sandbox;")
    );
    let page = String::from_utf8(
        to_bytes(preview.into_body(), 64 * 1024)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    assert!(page.contains("<h1>Hello</h1>") && page.contains("&lt;script&gt;"));
    assert!(!page.contains("<script") && !page.contains("javascript:"));
    // Another organization's admin cannot reach it, and cannot add to this library.
    assert_eq!(
        s.call("POST", &url, &right, file_body("a.md", md))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.call(
            "GET",
            &format!("{LIBRARY}/{id}/preview"),
            &right,
            Body::empty()
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_file_upload_refuses_hostile_names_wrong_types_and_oversize_files() {
    let Some(s) = Setup::new() else { return };
    let left = s.login("left");
    let url = format!("{LIBRARY}/file");
    for name in [
        "../a.md",
        "a/b.md",
        "a\\b.md",
        "CON.md",
        ".md",
        "a.md.",
        "a\u{202e}dm.exe",
    ] {
        assert_eq!(
            s.call("POST", &url, &left, file_body(name, b"x"))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
            "{name}"
        );
    }
    for (name, data) in [
        ("a.exe", &b"x"[..]),
        ("a.png", b"not a picture"),
        ("a.tar.zst", b"x"),
    ] {
        assert_eq!(
            s.call("POST", &url, &left, file_body(name, data))
                .await
                .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{name}"
        );
    }
    let big = vec![b'a'; 8 * 1024 * 1024 + 1];
    assert_eq!(
        s.call("POST", &url, &left, file_body("big.md", &big))
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}
