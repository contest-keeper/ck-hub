//! The activity log. Admins and owners only: it names people.

use super::{
    Arc, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, denied, require_in,
    unavailable,
};

pub(super) async fn activity_in(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.activity(&access.organization.id)).await {
        Ok(Ok(entries)) => {
            ([("cache-control", "private, no-store")], Json(entries)).into_response()
        }
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
