//! What a stick sends: heartbeats and events, signed with its own secret.

use std::net::IpAddr;

use axum::extract::Extension;

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Rejection, Response, State, StatusCode,
    auth_headers, json, unavailable,
};

pub(super) async fn stick_session(
    State(hub): State<Arc<Hub>>,
    Extension(source): Extension<crate::source::Source>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (stick, signature) = auth_headers(&headers);
    let session = super::session_headers(&headers);
    let response = match tokio::task::spawn_blocking(move || {
        // Session requests have always used their tag. The header only selects a supported version.
        session.domain(ck_protocol::SESSION_SIGNATURE_DOMAIN)?;
        hub.rotate_session(stick.as_deref(), signature.as_deref(), &body, &source)
    })
    .await
    {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(rejection)) => accepted(Ok(Err(rejection))),
        Err(_) => unavailable(),
    };
    ([(axum::http::header::CACHE_CONTROL, "no-store")], response).into_response()
}

pub(super) async fn heartbeat(
    State(hub): State<Arc<Hub>>,
    Extension(network): Extension<Option<IpAddr>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (stick, signature) = auth_headers(&headers);
    let session = super::session_headers(&headers);
    // The store may talk to a database, which blocks. That belongs on a thread of its own, never
    // on the threads that serve requests.
    let result = tokio::task::spawn_blocking(move || {
        let (seq, commands) = hub.accept_heartbeat_with(
            stick.as_deref(),
            signature.as_deref(),
            &body,
            &session,
            network,
            |contest| {
                // A slow judge must never hold up a stick's heartbeat.
                let hub = Arc::clone(&hub);
                drop(tokio::task::spawn_blocking(move || {
                    hub.warm_rounds(&[contest]);
                }));
            },
        )?;
        let hub_time = ck_protocol::Timestamp::from((hub.clock)());
        Ok::<_, Rejection>((seq, commands, hub_time))
    })
    .await;
    match result {
        Ok(Ok((seq, commands, hub_time))) => {
            let mut answer = json!({ "accepted": seq, "hub_time": hub_time });
            if !commands.is_empty() {
                answer["commands"] = json!(commands);
            }
            Json(answer).into_response()
        }
        other => accepted(other.map(|answer| answer.map(|(seq, _, _)| seq))),
    }
}

pub(super) async fn event(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !super::event_body_fits(&body) {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let (stick, signature) = auth_headers(&headers);
    let session = super::session_headers(&headers);
    let result = tokio::task::spawn_blocking(move || {
        hub.accept_event_with(stick.as_deref(), signature.as_deref(), &body, &session)
    })
    .await;
    accepted(result)
}

/// The answer to a heartbeat or an event. A 409 means the Hub already has it, which a stick counts
/// as sent.
pub(super) fn accepted(result: Result<Result<u64, Rejection>, tokio::task::JoinError>) -> Response {
    match result {
        Ok(Ok(seq)) => Json(json!({ "accepted": seq })).into_response(),
        Ok(Err(Rejection::BadRequest(why))) => (StatusCode::BAD_REQUEST, why).into_response(),
        Ok(Err(Rejection::Unauthorized)) => {
            (StatusCode::UNAUTHORIZED, "unknown stick or bad signature").into_response()
        }
        Ok(Err(Rejection::Conflict(why))) => (StatusCode::CONFLICT, why).into_response(),
        Ok(Err(Rejection::TooManyRequests)) => {
            (StatusCode::TOO_MANY_REQUESTS, "too many messages").into_response()
        }
        Ok(Err(Rejection::Unavailable)) | Err(_) => unavailable(),
    }
}
