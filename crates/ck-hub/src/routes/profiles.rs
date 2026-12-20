//! Keeper Forge contest profiles.

use super::{
    Access, Arc, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, Denied, HeaderMap, Hub,
    IntoResponse, Json, MAX_SETTINGS_BYTES, MAX_WALLPAPER_BYTES, Path, ProfileError, ProfileInput,
    Response, Role, State, StatusCode, content_type, denied, json, require, require_in, rfc3339,
    unavailable,
};
use crate::profiles::ProfileDeletion;
use axum::extract::Query;

/// A profile with a wallpaper at the limit: the picture in base64 (a third larger) and the settings.
pub(super) const MAX_PROFILE_BODY_BYTES: usize =
    MAX_WALLPAPER_BYTES.div_ceil(3) * 4 + MAX_SETTINGS_BYTES + 4096;

impl IntoResponse for ProfileError {
    fn into_response(self) -> Response {
        match self {
            Self::Invalid(why) => {
                (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
            }
            Self::TooLarge(why) => {
                (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({ "error": why }))).into_response()
            }
            Self::Unavailable => unavailable(),
        }
    }
}

pub(super) fn no_such_profile() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "The profile was not found." })),
    )
        .into_response()
}

/// The admin's access to the organization named in the address, or to their only one when the
/// route names none (the routes Forge used before it could choose an organization).
async fn admin_of(
    hub: &Arc<Hub>,
    headers: &HeaderMap,
    slug: Option<String>,
) -> Result<Access, Denied> {
    match slug {
        Some(slug) => require_in(hub, headers, slug, Role::Admin).await,
        None => require(hub, headers, Role::Admin).await,
    }
}

/// Runs a read or write of the profiles of the caller's organization. A profile of another
/// organization is not there for the caller, so it answers like one that does not exist.
async fn with_profiles<T: Send + 'static>(
    hub: Arc<Hub>,
    headers: &HeaderMap,
    slug: Option<String>,
    work: impl FnOnce(&Hub, &str) -> Result<T, crate::store::StoreError> + Send + 'static,
) -> Result<T, Box<Response>> {
    let access = admin_of(&hub, headers, slug)
        .await
        .map_err(|reason| Box::new(denied(reason)))?;
    match tokio::task::spawn_blocking(move || work(&hub, &access.organization.id)).await {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            Err(Box::new(unavailable()))
        }
        Err(_) => Err(Box::new(unavailable())),
    }
}

pub(super) async fn list_profiles(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Response {
    list(hub, headers, None).await
}

/// The list for Forge; `default_for` names the contests that start from the profile.
pub(super) async fn profiles_in(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    list(hub, headers, Some(slug)).await
}

async fn list(hub: Arc<Hub>, headers: HeaderMap, slug: Option<String>) -> Response {
    let listed = with_profiles(hub, &headers, slug, |hub, org| {
        Ok((hub.profiles(org)?, hub.contests(org)?))
    })
    .await;
    match listed {
        // `default_for` names the contests that start from the profile, so Forge can say so.
        Ok((profiles, contests)) => (
            [(CACHE_CONTROL, "private, no-store")],
            Json(
            profiles
                .into_iter()
                .map(|p| {
                    let default_for: Vec<&str> = contests
                        .iter()
                        .filter(|c| c.default_profile_id.as_deref() == Some(p.id.as_str()))
                        .map(|c| c.name.as_str())
                        .collect();
                    json!({ "id": p.id, "name": p.name, "updated_at": rfc3339(p.updated_at), "default_for": default_for })
                })
                .collect::<Vec<_>>(),
            ),
        )
            .into_response(),
        Err(response) => *response,
    }
}

pub(super) async fn read_profile(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    read(hub, headers, None, id).await
}

pub(super) async fn profile_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    read(hub, headers, Some(slug), id).await
}

async fn read(hub: Arc<Hub>, headers: HeaderMap, slug: Option<String>, id: String) -> Response {
    // Guard: profile_view strips both plaintext wifi.password and sealed password_enc.
    match with_profiles(hub, &headers, slug, move |hub, org| {
        let Some(view) = hub.profile_view(org, &id)? else {
            return Ok(None);
        };
        let saved = hub.wifi_password_saved(org, &id)?;
        Ok(Some((view, saved)))
    })
    .await
    {
        Ok(Some((p, saved))) => (
            [(CACHE_CONTROL, "private, no-store")],
            Json(json!({
                "id": p.id,
                "name": p.name,
                "settings": p.settings,
                "wifi_password_saved": saved,
                "wallpaper": p.wallpaper_name.map(|name| json!({ "name": name })),
                "updated_at": rfc3339(p.updated_at),
            })),
        )
            .into_response(),
        Ok(None) => no_such_profile(),
        Err(response) => *response,
    }
}

/// The one place the Wi-Fi password leaves the Hub: to an admin of the profile's organization,
/// whose Forge writes it on sticks. Not logged, not cached; 404 when the profile has none.
pub(super) async fn wifi_password_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let password = with_profiles(hub, &headers, Some(slug), move |hub, org| {
        Ok(hub.profile(org, &id)?.and_then(|mut p| {
            p.settings
                .pointer_mut("/wifi/password")
                .map(serde_json::Value::take)
        }))
    })
    .await;
    match password {
        Ok(Some(password)) => Json(json!({ "password": password })).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The profile has no saved Wi-Fi password." })),
        )
            .into_response(),
        Err(response) => *response,
    }
}

/// Every answer of the Wi-Fi password route, refusals and extractor errors too: a cached one could
/// outlive a password saved or a role changed.
pub(super) async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(super) async fn save_profile(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Response {
    save(hub, None, id, request).await
}

pub(super) async fn save_profile_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    request: axum::extract::Request,
) -> Response {
    save(hub, Some(slug), id, request).await
}

async fn save(
    hub: Arc<Hub>,
    slug: Option<String>,
    id: String,
    request: axum::extract::Request,
) -> Response {
    // The session is checked before the body is read, so a stranger cannot make the Hub buffer
    // megabytes.
    let (parts, body) = request.into_parts();
    let access = match admin_of(&hub, &parts.headers, slug).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(body) = axum::body::to_bytes(body, MAX_PROFILE_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let input: ProfileInput = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("The request does not contain a valid profile: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let what = format!("saved the profile {}", input.name);
        hub.put_profile(&access.organization.id, &id, input)?;
        hub.note(&access.organization.id, &access.account.email, what, None);
        Ok::<_, ProfileError>(())
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => unavailable(),
    }
}

pub(super) async fn profile_wallpaper(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    wallpaper(hub, headers, None, id).await
}

pub(super) async fn profile_wallpaper_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    wallpaper(hub, headers, Some(slug), id).await
}

async fn wallpaper(
    hub: Arc<Hub>,
    headers: HeaderMap,
    slug: Option<String>,
    id: String,
) -> Response {
    match with_profiles(hub, &headers, slug, move |hub, org| {
        hub.profile_wallpaper(org, &id)
    })
    .await
    {
        Ok(Some(wallpaper)) => {
            let Some(kind) = content_type(&wallpaper.name) else {
                return unavailable();
            };
            (
                [
                    (CONTENT_TYPE, kind),
                    (CONTENT_DISPOSITION, "attachment"),
                    (CACHE_CONTROL, "private, no-store"),
                ],
                wallpaper.data,
            )
                .into_response()
        }
        Ok(None) => no_such_profile(),
        Err(response) => *response,
    }
}

/// `?force=true` deletes a profile that contests start from and takes it off them.
#[derive(serde::Deserialize)]
pub(super) struct RemoveQuery {
    #[serde(default)]
    force: bool,
}

pub(super) async fn remove_profile(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    Query(query): Query<RemoveQuery>,
    headers: HeaderMap,
) -> Response {
    remove(hub, headers, None, id, query.force).await
}

pub(super) async fn remove_profile_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    Query(query): Query<RemoveQuery>,
    headers: HeaderMap,
) -> Response {
    remove(hub, headers, Some(slug), id, query.force).await
}

async fn remove(
    hub: Arc<Hub>,
    headers: HeaderMap,
    slug: Option<String>,
    id: String,
    force: bool,
) -> Response {
    let access = match admin_of(&hub, &headers, slug).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let removed = tokio::task::spawn_blocking(move || {
        // The name is only for the log: failing to read it must not stop the deletion.
        let name = hub
            .profiles(&access.organization.id)
            .ok()
            .and_then(|all| all.into_iter().find(|profile| profile.id == id))
            .map_or_else(|| id.clone(), |profile| profile.name);
        let done = hub.delete_profile(&access.organization.id, &id, force)?;
        if done == ProfileDeletion::Deleted {
            let what = format!("deleted the profile {name}");
            hub.note(&access.organization.id, &access.account.email, what, None);
        }
        Ok::<_, crate::store::StoreError>(done)
    })
    .await;
    match removed {
        Ok(Ok(ProfileDeletion::Deleted)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(ProfileDeletion::Missing)) => no_such_profile(),
        Ok(Ok(ProfileDeletion::InUse(contests))) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "{} contest(s) start from this profile: {}. Deleting it leaves them without a default profile; sticks already written keep working.",
                    contests.len(),
                    contests.join(", ")
                ),
                "count": contests.len(),
                "contests": contests,
            })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

#[derive(serde::Deserialize)]
pub(super) struct ProfileEdit {
    name: String,
    settings: serde_json::Value,
    /// The page's Remove on the Wi-Fi password. Absent in what Keeper Forge sends.
    #[serde(default)]
    clear_wifi_password: bool,
}

pub(super) async fn edit_profile_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let edit: ProfileEdit = match serde_json::from_slice(&body) {
        Ok(edit) => edit,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("The request does not contain a valid profile change: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.edit_profile(
            &access.organization.id,
            &id,
            &edit.name,
            edit.settings,
            edit.clear_wifi_password,
        )?;
        let what = format!("edited the profile {}", edit.name);
        hub.note(&access.organization.id, &access.account.email, what, None);
        Ok::<_, ProfileError>(())
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => unavailable(),
    }
}
