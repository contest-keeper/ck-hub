//! The evidence of a stick, decrypted for an admin. Every call is written to the activity log.

use super::{
    Arc, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode, denied, json,
    require_in, unavailable,
};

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
