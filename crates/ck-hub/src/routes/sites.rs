//! The extra allowed sites of contests and sticks.

use super::{
    Arc, Bytes, Deserialize, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State,
    StatusCode, denied, json, require_in, unavailable,
};
use crate::sites::{SiteChangeError, SiteScope};

/// A full list of the longest entries, added and removed at once.
pub(super) const MAX_SITES_BODY_BYTES: usize = 128 * 1024;

pub(super) async fn allowed_sites_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.allowed_sites(&access.organization.id)).await {
        Ok(Ok(lists)) => Json(lists).into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// `{"contest": name}` or `{"stick": id}`, with what to add and remove.
#[derive(Deserialize)]
struct Change {
    #[serde(flatten)]
    scope: SiteScope,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

pub(super) async fn change_sites_in(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let refuse =
        |status: StatusCode, why: String| (status, Json(json!({ "error": why }))).into_response();
    let change: Change = match serde_json::from_slice(&body) {
        Ok(change) => change,
        Err(error) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("The change could not be read: {error}"),
            );
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.change_allowed_sites(
            &access.organization.id,
            &access.account.email,
            &change.scope,
            &change.add,
            &change.remove,
        )
    })
    .await;
    match result {
        Ok(Ok(sites)) => Json(json!({ "sites": sites })).into_response(),
        Ok(Err(error @ SiteChangeError::NotFound(_))) => {
            refuse(StatusCode::NOT_FOUND, error.to_string())
        }
        Ok(Err(SiteChangeError::BadRequest(why))) => refuse(StatusCode::BAD_REQUEST, why),
        Ok(Err(SiteChangeError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
