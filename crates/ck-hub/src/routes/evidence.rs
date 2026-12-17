//! The evidence of a stick, decrypted for an admin. Every call is written to the activity log.

use super::recordings::{BODY_TIMEOUT, CHUNKS, upload_answer};
use super::{
    Arc, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode, denied, json,
    require_in, unavailable,
};
use crate::recordings::MAX_LOG_BYTES;

/// Header that carries the SHA-256 of the whole file.
const FILE_SHA_HEADER: &str = "x-ck-file-sha256";

/// Chunk slots one evidence upload holds while its body (up to 16 MiB) is in memory.
const SLOTS: u32 = 4;

/// An evidence file that Keeper Forge read off a stick's disk, from an admin's session. The body is
/// not read before the person is known to be an admin, and only a few such bodies are held at once.
pub(super) async fn upload_evidence(
    State(hub): State<Arc<Hub>>,
    Path((slug, id, file)): Path<(String, String, String)>,
    request: axum::extract::Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let access = match require_in(&hub, &parts.headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let sha = parts
        .headers
        .get(FILE_SHA_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let Ok(slots) = CHUNKS.acquire_many(SLOTS).await else {
        return unavailable();
    };
    let limit = usize::try_from(MAX_LOG_BYTES).unwrap_or(usize::MAX) + 1;
    let body = match tokio::time::timeout(BODY_TIMEOUT, axum::body::to_bytes(body, limit)).await {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let result = tokio::task::spawn_blocking(move || {
        // The permits go with the buffer: a dropped request must not free them while the write still holds the body.
        let _slots = slots;
        hub.upload_evidence_file(
            &access.organization.id,
            &access.account.email,
            &id,
            &file,
            &sha,
            &body,
        )
    })
    .await;
    upload_answer(result)
}

pub(super) async fn evidence_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || {
        hub.evidence_of(&access.organization.id, &access.account, &id)
    })
    .await
    {
        Ok(Ok(Some(list))) => {
            ([("cache-control", "private, no-store")], Json(list)).into_response()
        }
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The stick was not found." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn evidence_timeline(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || {
        hub.evidence_timeline_of(&access.organization.id, &id)
    })
    .await
    {
        Ok(Ok(Some(list))) => {
            ([("cache-control", "private, no-store")], Json(list)).into_response()
        }
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The stick was not found." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
