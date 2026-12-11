//! Sticks: the list, retiring, archiving and deleting, registering, and what each stick reported.

use super::{
    Access, Arc, Bytes, Deserialize, HeaderMap, Hub, IntoResponse, Json, NewStick, Path,
    RegisterError, Response, Role, State, StatusCode, denied, json, require_in, unavailable,
};
use crate::JudgeKind;

/// A whole registry of a few hundred sticks. Only the admin-only registering route allows this much.
pub(super) const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;

pub(super) async fn sticks_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => list_sticks(hub, access).await,
        Err(reason) => denied(reason),
    }
}

pub(super) async fn list_sticks(hub: Arc<Hub>, access: Access) -> Response {
    match tokio::task::spawn_blocking(move || hub.sticks_cached_ahead(&access.organization.id))
        .await
    {
        Ok(Ok(sticks)) => Json(&*sticks).into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn retire_credential_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => retire_credential_of(hub, access, id).await,
        Err(reason) => denied(reason),
    }
}

pub(super) async fn retire_credential_of(hub: Arc<Hub>, access: Access, id: String) -> Response {
    let retired = tokio::task::spawn_blocking(move || {
        logged(&hub, &access, &id, "retired the key of", |org| {
            hub.retire_stick(org, &id)
        })
    })
    .await;
    match retired {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => denied((StatusCode::NOT_FOUND, "The stick was not found.")),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// How long an archived stick is kept before the Hub deletes it.
pub(super) const ARCHIVE_DAYS: [i64; 2] = [7, 30];

#[derive(Deserialize)]
pub(super) struct ArchiveRequest {
    days: i64,
}

pub(super) async fn archive_stick(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Some(days) = serde_json::from_slice::<ArchiveRequest>(&body)
        .ok()
        .map(|request| request.days)
        .filter(|days| ARCHIVE_DAYS.contains(days))
    else {
        return (
            StatusCode::BAD_REQUEST,
            "The number of days must be 7 or 30.",
        )
            .into_response();
    };
    stick_change(
        tokio::task::spawn_blocking(move || {
            logged(&hub, &access, &id, "archived", |org| {
                hub.archive_stick(org, &id, days)
            })
        })
        .await,
        "The stick was not found.",
    )
}

pub(super) async fn restore_stick(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => stick_change(
            tokio::task::spawn_blocking(move || {
                logged(&hub, &access, &id, "restored", |org| {
                    hub.restore_stick(org, &id)
                })
            })
            .await,
            "The archived stick was not found.",
        ),
        Err(reason) => denied(reason),
    }
}

/// Deletes an archived stick and everything kept about it now, without waiting for its time.
pub(super) async fn delete_stick(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => stick_change(
            tokio::task::spawn_blocking(move || {
                logged(&hub, &access, &id, "deleted", |org| {
                    hub.delete_stick(org, &id)
                })
            })
            .await,
            "The archived stick was not found.",
        ),
        Err(reason) => denied(reason),
    }
}

/// Makes a change to a stick and, when it changed something, logs who did. The name is read first,
/// because a deleted stick has none.
fn logged(
    hub: &Hub,
    access: &Access,
    id: &str,
    did: &str,
    change: impl FnOnce(&str) -> Result<bool, crate::store::StoreError>,
) -> Result<bool, crate::store::StoreError> {
    let organization = &access.organization.id;
    let name = hub.stick_name(organization, id);
    let changed = change(organization)?;
    if changed {
        let what = format!("{did} {name}");
        hub.note(organization, &access.account.email, what, Some(id));
    }
    Ok(changed)
}

pub(super) fn stick_change(
    result: Result<Result<bool, crate::store::StoreError>, tokio::task::JoinError>,
    missing: &'static str,
) -> Response {
    match result {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => denied((StatusCode::NOT_FOUND, missing)),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn devices_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.devices_of(&access.organization.id, &id)).await {
        Ok(Ok(Some(view))) => (
            [(axum::http::header::CACHE_CONTROL, "private, no-store")],
            Json(view),
        )
            .into_response(),
        Ok(Ok(None)) => (StatusCode::NOT_FOUND, "The stick was not found.").into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn network_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => show_network(hub, access, id).await,
        Err(reason) => denied(reason),
    }
}

pub(super) async fn show_network(hub: Arc<Hub>, access: Access, id: String) -> Response {
    match tokio::task::spawn_blocking(move || hub.network_of(&access.organization.id, &id)).await {
        Ok(Ok(Some(view))) => Json(view).into_response(),
        Ok(Ok(None)) => (StatusCode::NOT_FOUND, "The stick was not found.").into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn submissions_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => show_submissions(hub, access, id).await,
        Err(reason) => denied(reason),
    }
}

/// The judge round, optionally scoped to a named organizer contest.
#[derive(serde::Deserialize)]
pub(super) struct ContestQuery {
    judge: Option<String>,
    organizer_contest: Option<String>,
}

pub(super) async fn contest_submissions_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<ContestQuery>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => {
            // Read after the sign-in check, so a stranger gets 401 whatever the path says.
            let kind = query
                .judge
                .as_deref()
                .map_or(Some(JudgeKind::Codeforces), JudgeKind::from_key);
            let (Ok(contest), Some(kind)) = (contest.parse::<u64>(), kind) else {
                return (StatusCode::NOT_FOUND, "The contest was not found.").into_response();
            };
            match tokio::task::spawn_blocking(move || {
                hub.contest_submissions_for(
                    &access.organization.id,
                    kind,
                    contest,
                    query.organizer_contest.as_deref(),
                )
            })
            .await
            {
                Ok(Ok(view)) => ([("cache-control", "no-store")], Json(view)).into_response(),
                Ok(Err(error)) => {
                    tracing::error!("{error}");
                    unavailable()
                }
                Err(_) => unavailable(),
            }
        }
        Err(reason) => denied(reason),
    }
}

pub(super) async fn show_submissions(hub: Arc<Hub>, access: Access, id: String) -> Response {
    match tokio::task::spawn_blocking(move || hub.submissions_cached(&access.organization.id, &id))
        .await
    {
        Ok(Ok(view)) if view.is_some() => Json(&*view).into_response(),
        Ok(Ok(_)) => (StatusCode::NOT_FOUND, "The stick was not found.").into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// One stick, or a whole registry file of the admin tool (`{"sticks": [...]}`). It is read by hand
/// instead of by an untagged type, so a mistake is reported with the name of the wrong field.
pub(super) fn read_sticks(body: &[u8]) -> Result<Vec<NewStick>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("The request is not valid JSON: {e}"))?;
    let invalid =
        |e: serde_json::Error| format!("The request does not describe a stick or a registry: {e}");
    match value.get("sticks") {
        Some(list) => serde_json::from_value(list.clone()).map_err(invalid),
        None => serde_json::from_value(value)
            .map(|stick| vec![stick])
            .map_err(invalid),
    }
}

/// The first few names, so a whole registry does not make a huge entry.
fn shortened(names: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = names[..names.len().min(SHOWN)].join(", ");
    if names.len() > SHOWN {
        text = format!("{text} and {} more", names.len() - SHOWN);
    }
    text
}

pub(super) async fn register_in(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => register_into(hub, access, body).await,
        Err(reason) => denied(reason),
    }
}

pub(super) async fn register_into(hub: Arc<Hub>, access: Access, body: Bytes) -> Response {
    let sticks = match read_sticks(&body) {
        Ok(sticks) => sticks,
        Err(why) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response();
        }
    };
    let registered = tokio::task::spawn_blocking(move || {
        let names: Vec<String> = sticks
            .iter()
            .map(|stick| {
                if stick.team.is_empty() {
                    stick.stick_id.as_str().to_owned()
                } else {
                    stick.team.clone()
                }
            })
            .collect();
        let done = hub.register_sticks(&access.organization.id, sticks)?;
        if done.added > 0 {
            // The list is what was sent: some of it may have been known already.
            let what = format!("added {} stick(s) from: {}", done.added, shortened(&names));
            hub.note(&access.organization.id, &access.account.email, what, None);
        }
        Ok(done)
    })
    .await;
    match registered {
        Ok(Ok(done)) => {
            let answer = json!({
                "added": done.added,
                "already_known": done.already_known,
                "conflicts": done.conflicts,
            });
            // A different secret for a known stick is refused, but the rest was still registered.
            let status = if done.conflicts.is_empty() {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            (status, Json(answer)).into_response()
        }
        Ok(Err(RegisterError::Invalid(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(RegisterError::Unavailable)) | Err(_) => unavailable(),
    }
}
