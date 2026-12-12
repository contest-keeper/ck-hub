//! The proxy in front of the Hub, with a stand-in Hub and a stand-in queue on this machine.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cosmos_fixture::TestCosmos;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use ck_hub::{Hub, Inbox, Ingress, Registry, ingress_router, router};
use http_body_util::BodyExt;
use tower::ServiceExt;

/// More than the proxy could once pass on.
const BIG: usize = 65 * 1024 * 1024;

#[derive(Default)]
struct Seen {
    /// What reached the stand-in Hub: path, headers and body size.
    hub: Vec<(String, HeaderMap, usize)>,
    /// What reached the queue.
    queue: Vec<(HeaderMap, Bytes)>,
    queue_refuses: bool,
}

type Shared = Arc<Mutex<Seen>>;

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address: SocketAddr = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    format!("http://{address}")
}

async fn hub(seen: Shared) -> String {
    serve(
        Router::new()
            .fallback(
                move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                    let path = uri.path().to_owned();
                    seen.lock()
                        .expect("seen")
                        .hub
                        .push((path.clone(), headers, body.len()));
                    let cut_off =
                        seen.lock()
                            .expect("seen")
                            .hub
                            .last()
                            .is_some_and(|(_, sent, _)| {
                                sent.get("x-ck-stick").is_some_and(|id| id == "stick-cut")
                            });
                    // What Azure answers for a Hub that is stopped.
                    let stopped =
                        seen.lock()
                            .expect("seen")
                            .hub
                            .last()
                            .is_some_and(|(_, headers, _)| {
                                headers
                                    .get("x-ck-stick")
                                    .is_some_and(|id| id == "stick-stopped")
                            });
                    if stopped {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    match path.as_str() {
                        "/slow" | "/api/v1/heartbeat" => {
                            tokio::time::sleep(Duration::from_secs(4)).await;
                            "late".into_response()
                        }
                        "/big" => vec![7_u8; BIG].into_response(),
                        // Says it accepted, and the connection ends before the answer does.
                        "/api/v1/events" if cut_off => {
                            // The headers and a part reach the proxy before the connection ends.
                            let (pieces, rest) = tokio::sync::mpsc::channel(1);
                            tokio::spawn(async move {
                                let part = Bytes::from_static(b"part");
                                let _ = pieces.send(Ok(part)).await;
                                tokio::time::sleep(Duration::from_millis(200)).await;
                                let _ = pieces.send(Err(std::io::Error::other("cut"))).await;
                            });
                            Response::builder()
                                .header(header::CONTENT_LENGTH, "100")
                                .body(Body::from_stream(
                                    tokio_stream::wrappers::ReceiverStream::new(rest),
                                ))
                                .expect("answer")
                        }
                        "/limited" => StatusCode::TOO_MANY_REQUESTS.into_response(),
                        "/cookies" => Response::builder()
                            .status(StatusCode::FOUND)
                            .header(header::LOCATION, "https://elsewhere.invalid/file")
                            .header(header::SET_COOKIE, "a=1")
                            .header(header::SET_COOKIE, "b=2")
                            .body(Body::empty())
                            .expect("answer"),
                        _ => format!("{method}").into_response(),
                    }
                },
            )
            // The real Hub takes a recording chunk.
            .layer(axum::extract::DefaultBodyLimit::disable()),
    )
    .await
}

async fn queue(seen: Shared) -> String {
    serve(Router::new().fallback(
        move |uri: Uri, headers: HeaderMap, body: Bytes| async move {
            if uri.path() == "/token" {
                return r#"{"access_token":"t"}"#.into_response();
            }
            let mut seen = seen.lock().expect("seen");
            if seen.queue_refuses {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            seen.queue.push((headers, body));
            StatusCode::CREATED.into_response()
        },
    ))
    .await
}

async fn proxy(hub: &str, queue: &str) -> Router {
    proxy_with_status(hub, queue, None).await
}

async fn proxy_with_status(hub: &str, queue: &str, status: Option<String>) -> Router {
    let inbox = Inbox::new(
        &format!("{queue}/hub"),
        format!("{queue}/token"),
        "header".to_owned(),
        None,
    );
    let hub = hub.to_owned();
    let ingress = tokio::task::spawn_blocking(move || {
        Ingress::start(&hub, inbox, "shared-secret".to_owned(), status)
    })
    .await
    .expect("start");
    ingress_router(ingress)
}

fn report(path: &str) -> Request<Body> {
    Request::post(path)
        .header("x-ck-stick", "stick-a")
        .header("x-ck-signature", "ab12")
        .body(Body::from(r#"{"seq":1}"#))
        .expect("request")
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Bytes) {
    let answer = app.clone().oneshot(request).await.expect("answer");
    let (parts, body) = answer.into_parts();
    let body = body.collect().await.expect("body").to_bytes();
    (parts.status, parts.headers, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn public_status_keeps_the_legacy_shape_when_the_hub_is_down() {
    let queue = queue(Shared::default()).await;
    let app = proxy("http://127.0.0.1:9", &queue).await;
    let request = Request::get("/status.json")
        .body(Body::empty())
        .expect("request");
    let (status, headers, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    let answer: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let hours = answer["hours"].as_array().expect("legacy hours");
    assert_eq!(hours.len(), 168);
    let oldest_was_queued = hours[166]["state"] == "delayed";
    // Fixture of the previous JSON response with the request's current UTC hour.
    let legacy = serde_json::json!({
        "hub": "down",
        "hours": [
            {"hour": hours[166]["hour"], "state": if oldest_was_queued { "delayed" } else { "idle" }},
            {"hour": hours[167]["hour"], "state": if oldest_was_queued { "idle" } else { "delayed" }}
        ],
    });
    assert_eq!(
        serde_json::json!({"hub": answer["hub"], "hours": &hours[166..]}),
        legacy
    );
    assert_eq!(
        answer["components"].as_object().expect("components").len(),
        6
    );
    assert_eq!(answer["days"].as_array().expect("days").len(), 90);
    assert_eq!(answer["incidents"], serde_json::json!([]));
    assert!(body.len() < 1024 * 1024);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_legacy_probe_waits_for_a_slow_hub_and_reuses_the_answer() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let upstream = serve(Router::new().route(
        "/",
        axum::routing::get({
            let calls = Arc::clone(&calls);
            move || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(2200)).await;
                    StatusCode::OK
                }
            }
        }),
    ))
    .await;
    let queue = queue(Shared::default()).await;
    let app = proxy(&upstream, &queue).await;
    for _ in 0..2 {
        let request = Request::get("/status.json")
            .body(Body::empty())
            .expect("request");
        let (status, _, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::OK);
        let data: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(data["hub"], "up");
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn only_authorized_incidents_are_persisted_and_public_html_escapes_their_text() {
    let hub = serve(Router::new().fallback(|headers: HeaderMap| async move {
        if headers
            .get("cookie")
            .is_some_and(|cookie| cookie == "session=admin")
        {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::FORBIDDEN
        }
    }))
    .await;
    let kept = Arc::new(Mutex::new(None::<Bytes>));
    let blob = serve(Router::new().fallback({
        let kept = Arc::clone(&kept);
        move |method: Method, uri: Uri, body: Bytes| {
            let kept = Arc::clone(&kept);
            async move {
                match (method, uri.path()) {
                    (Method::GET, "/token") => r#"{"access_token":"t"}"#.into_response(),
                    (Method::GET, "/incidents.json") => {
                        kept.lock().expect("blob").clone().map_or_else(
                            || StatusCode::NOT_FOUND.into_response(),
                            IntoResponse::into_response,
                        )
                    }
                    (Method::PUT, "/incidents.json") => {
                        *kept.lock().expect("blob") = Some(body);
                        StatusCode::CREATED.into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }
    }))
    .await;
    let proxy = proxy_with_status(&hub, &blob, Some(format!("{blob}/hours.json"))).await;
    let current = ck_crypto::sha256_hex(b"[]");
    let edit = |cookie, body: String| {
        Request::put("/api/v1/orgs/default/status/incidents")
            .header("content-type", "application/json")
            .header("x-ck-incidents-revision", current.as_str())
            .header("cookie", cookie)
            .body(Body::from(body))
            .expect("request")
    };
    let mut incidents = serde_json::json!([{
        "title": "<script>Outage</script>",
        "start": "2026-12-01T10:00:00Z",
        "end": null,
        "text": "Short description.",
        "components": ["downloads"],
    }]);
    assert_eq!(
        send(&proxy, edit("session=viewer", incidents.to_string()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    incidents[0]["organization"] = "private".into();
    assert_eq!(
        send(&proxy, edit("session=admin", incidents.to_string()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert!(kept.lock().expect("blob").is_none());
    incidents[0]
        .as_object_mut()
        .expect("incident")
        .remove("organization");
    assert_eq!(
        send(&proxy, edit("session=admin", incidents.to_string()))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(kept.lock().expect("blob").is_some());

    // Load the public incident blob at a new ingress while the Hub is unavailable.
    let restarted = proxy_with_status(
        "http://127.0.0.1:9",
        &blob,
        Some(format!("{blob}/hours.json")),
    )
    .await;
    let (status, headers, body) = send(
        &restarted,
        Request::get("/status")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("CSP")
            .contains("default-src 'none'")
    );
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    let html = std::str::from_utf8(&body).expect("html");
    assert!(html.contains("&lt;script&gt;Outage&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("Major outage"));
    assert_eq!(html.matches("<li class=").count(), 6 * 90);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_is_queued_only_when_the_hub_cannot_take_it() {
    let seen = Shared::default();
    let queue = queue(Arc::clone(&seen)).await;
    // Nothing listens on port 9 of this machine.
    let down = proxy("http://127.0.0.1:9", &queue).await;

    let (status, _, body) = send(&down, report("/api/v1/events")).await;
    assert_eq!((status, &body[..]), (StatusCode::ACCEPTED, &b"{}"[..]));
    {
        let seen = seen.lock().expect("seen");
        let (headers, body) = &seen.queue[0];
        assert_eq!(headers["ck-path"], "\"/api/v1/events\"");
        assert_eq!(headers["x-ck-stick"], "\"stick-a\"");
        assert_eq!(headers["x-ck-signature"], "\"ab12\"");
        assert!(
            headers["ck-received-at"]
                .to_str()
                .expect("text")
                .starts_with('"')
        );
        assert_eq!(&body[..], br#"{"seq":1}"#);
    }

    // Nothing but a stick's report goes in the queue.
    for request in [
        Request::post("/api/v1/login").body(Body::empty()),
        Request::post("/api/v1/events").body(Body::from("junk")),
    ] {
        let (status, _, _) = send(&down, request.expect("request")).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }
    assert_eq!(seen.lock().expect("seen").queue.len(), 1);

    // With no queue either, the stick must keep its copy.
    seen.lock().expect("seen").queue_refuses = true;
    let (status, _, _) = send(&down, report("/api/v1/events")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let (status, _, body) = send(
        &down,
        Request::get("/status")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("Major outage"));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_devices_reports_can_exceed_the_original_report_limit() {
    let seen = Shared::default();
    let queue = queue(Arc::clone(&seen)).await;
    let down = proxy("http://127.0.0.1:9", &queue).await;
    let send_report = |path, body: Vec<u8>| {
        let request = Request::post(path)
            .header("x-ck-stick", "stick-a")
            .header("x-ck-signature", "ab12")
            .body(Body::from(body))
            .expect("request");
        send(&down, request)
    };

    let wide = serde_json::to_vec(&crate::bodies::wide_devices_event(2)).expect("event");
    assert!(wide.len() > 64 * 1024);
    assert_eq!(
        send_report("/api/v1/events", wide.clone()).await.0,
        StatusCode::ACCEPTED
    );
    assert_eq!(&seen.lock().expect("queue").queue[0].1[..], wide);
    for (path, body) in [
        ("/api/v1/heartbeat", vec![b' '; 64 * 1024 + 1]),
        ("/api/v1/events", crate::bodies::oversized_login_event()),
        ("/api/v1/events", vec![b' '; 160 * 1024 + 1]),
    ] {
        assert_eq!(
            send_report(path, body).await.0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
    assert_eq!(seen.lock().expect("queue").queue.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_else_passes_through_as_it_is() {
    let seen = Shared::default();
    let queue = queue(Arc::clone(&seen)).await;
    let up = proxy(&hub(Arc::clone(&seen)).await, &queue).await;

    let request = Request::get("/cookies?x=1")
        .header(header::HOST, "hub.example.org")
        .header("x-forwarded-for", "6.6.6.6, 1.2.3.4")
        .header("x-ck-ingress-secret", "made up")
        .header("x-ck-client-ip", "6.6.6.6")
        .body(Body::empty())
        .expect("request");
    let (status, headers, _) = send(&up, request).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers[header::LOCATION], "https://elsewhere.invalid/file");
    assert_eq!(headers.get_all(header::SET_COOKIE).iter().count(), 2);
    {
        let seen = seen.lock().expect("seen");
        let sent = &seen.hub[0].1;
        assert_eq!(sent["x-ck-ingress-secret"], "shared-secret");
        assert_eq!(sent["x-ck-client-ip"], "1.2.3.4");
        assert_eq!(sent["x-ck-forwarded-host"], "hub.example.org");
    }

    // A chunk of a recording, and an answer slower than a stick's report may be.
    let chunk = Request::put("/api/v1/recordings/1/chunks/0")
        .body(Body::from(vec![7; 4 * 1024 * 1024]))
        .expect("request");
    assert_eq!(send(&up, chunk).await.0, StatusCode::OK);
    assert_eq!(seen.lock().expect("seen").hub[1].2, 4 * 1024 * 1024);
    let slow = Request::post("/slow").body(Body::empty()).expect("request");
    assert_eq!(&send(&up, slow).await.2[..], b"late");
    let big = Request::get("/big").body(Body::empty()).expect("request");
    let (status, headers, body) = send(&up, big).await;
    assert_eq!((status, body.len()), (StatusCode::OK, BIG));
    assert_eq!(headers[header::CONTENT_LENGTH], BIG.to_string());
    let limited = send(&up, report("/limited")).await;
    assert_eq!(limited.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(seen.lock().expect("seen").queue.len(), 0);

    let stopped = Request::post("/api/v1/events")
        .header("x-ck-stick", "stick-stopped")
        .header("x-ck-signature", "ab12")
        .body(Body::from("{}"))
        .expect("request");
    assert_eq!(send(&up, stopped).await.0, StatusCode::ACCEPTED);
    let cut = Request::post("/api/v1/events")
        .header("x-ck-stick", "stick-cut")
        .header("x-ck-signature", "ab12")
        .body(Body::from("{}"))
        .expect("request");
    assert_eq!(send(&up, cut).await.0, StatusCode::ACCEPTED);
    seen.lock().expect("seen").queue.clear();

    // The Hub takes longer than a stick waits: the report is queued with its masked source.
    let mut heartbeat = report("/api/v1/heartbeat");
    heartbeat.headers_mut().insert(
        "x-forwarded-for",
        "2001:db8:2:ace::9".parse().expect("address"),
    );
    heartbeat
        .headers_mut()
        .insert("ck-source-network", "fake".parse().expect("header"));
    assert_eq!(send(&up, heartbeat).await.0, StatusCode::ACCEPTED);
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.queue.len(), 1);
    assert_eq!(seen.queue[0].0["ck-source-network"], "\"2001:db8:2::\"");
}

#[tokio::test]
async fn a_browser_signs_in_through_the_proxy() {
    let Some(store) = TestCosmos::new().map(Arc::new) else {
        return;
    };
    let hub = Hub::new(
        Registry::empty(),
        store,
        None,
        Box::new(time::OffsetDateTime::now_utc),
    )
    .with_ingress_secret("shared-secret".to_owned());
    let hub = router(Arc::new(hub));
    let login = |secret: &str| {
        Request::post("/api/v1/login")
            // The host the proxy reaches the Hub at, and the one the browser opened.
            .header(header::HOST, "hub.internal.example")
            .header(header::ORIGIN, "https://hub.example.org")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-ck-forwarded-host", "hub.example.org")
            .header("x-ck-ingress-secret", secret)
            .body(Body::from(
                r#"{"email":"a@example.org","password":"wrong"}"#,
            ))
            .expect("request")
    };
    // Past the cross-origin guard: refused only for the password.
    assert_eq!(
        send(&hub, login("shared-secret")).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(send(&hub, login("a guess")).await.0, StatusCode::FORBIDDEN);
}

/// A body that never arrives.
struct Stalled;

impl http_body::Body for Stalled {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        std::task::Poll::Pending
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_sends_nothing_does_not_keep_its_room() {
    let seen = Shared::default();
    let proxy = proxy("http://127.0.0.1:9", &queue(seen).await).await;
    let request = Request::post("/api/v1/events")
        .body(Body::new(Stalled))
        .expect("request");
    assert_eq!(send(&proxy, request).await.0, StatusCode::REQUEST_TIMEOUT);
    // Room was given back: the next report is taken.
    assert_eq!(
        send(&proxy, report("/api/v1/events")).await.0,
        StatusCode::ACCEPTED
    );
}
