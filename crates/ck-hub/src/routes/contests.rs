//! Contests of an organization: name, default profile and judge rounds.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
};
use crate::contests::ContestError;
use crate::store::Round;

/// A contest is a name, a profile id and at most 50 rounds.
pub(super) const MAX_CONTEST_BODY_BYTES: usize = 16 * 1024;

#[derive(serde::Deserialize)]
struct ContestInput {
    default_profile_id: Option<String>,
    rounds: Vec<Round>,
}

pub(super) async fn contests_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.contests(&access.organization.id)).await {
        Ok(Ok(contests)) => {
            ([("cache-control", "private, no-store")], Json(contests)).into_response()
        }
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn save_contest(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Admin only: a round makes the Hub poll a judge.
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let input: ContestInput = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("the request is not a contest: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.put_contest(
            &access.organization.id,
            &name,
            input.default_profile_id,
            input.rounds,
        )?;
        let what = format!("saved the contest {name}");
        hub.note(&access.organization.id, &access.account.email, what, None);
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(ContestError::Invalid(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(ContestError::Unavailable)) | Err(_) => unavailable(),
    }
}

pub(super) async fn remove_contest(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let removed = tokio::task::spawn_blocking(move || {
        let deleted = hub.delete_contest(&access.organization.id, &name)?;
        if deleted {
            let what = format!("deleted the contest {name}");
            hub.note(&access.organization.id, &access.account.email, what, None);
        }
        Ok::<_, crate::store::StoreError>(deleted)
    })
    .await;
    match removed {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such contest" })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
