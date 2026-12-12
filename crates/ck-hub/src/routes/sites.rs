//! The extra allowed sites of contests and sticks.

use axum::extract::Query;

use super::{
    Arc, Bytes, Deserialize, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State,
    StatusCode, denied, json, require_in, unavailable,
};
use crate::sites::{SiteChangeError, SiteScope};

/// A full list of the longest entries, added and removed at once.
pub(super) const MAX_SITES_BODY_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
pub(super) struct Asked {
    /// A contest whose default profile's sites are wanted instead of the lists.
    profile_of: Option<String>,
}

pub(super) async fn allowed_sites_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    Query(asked): Query<Asked>,
    headers: HeaderMap,
) -> Response {
    // Profiles are for admins, the sites in them too.
    let role = if asked.profile_of.is_some() {
        Role::Admin
    } else {
        Role::Viewer
    };
    let access = match require_in(&hub, &headers, slug, role).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let read = tokio::task::spawn_blocking(move || {
        let organization = &access.organization.id;
        match &asked.profile_of {
            Some(contest) => hub.profile_sites(organization, contest).map(|profile| {
                let profile = profile.map(|(name, sites)| json!({ "name": name, "sites": sites }));
                json!({ "profile": profile })
            }),
            None => hub.allowed_sites(organization).map(|lists| json!(lists)),
        }
    });
    match read.await {
        Ok(Ok(answer)) => Json(answer).into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// `{"contest": name}` or `{"stick": id}`, with one of: `set`, the whole allowlist; `reset: true`,
/// back to the profile's; or what to `add` to and `remove` from the added list.
#[derive(Deserialize)]
struct Change {
    #[serde(flatten)]
    scope: SiteScope,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
    set: Option<Vec<String>>,
    #[serde(default)]
    reset: bool,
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
    let edits = !change.add.is_empty() || !change.remove.is_empty();
    // One kind of change at a time: a reset sent with a list must not win over it unseen.
    if u8::from(edits) + u8::from(change.set.is_some()) + u8::from(change.reset) > 1 {
        return refuse(
            StatusCode::BAD_REQUEST,
            "Send a whole list, a reset, or additions and removals, not several.".to_owned(),
        );
    }
    let result = tokio::task::spawn_blocking(move || {
        let (organization, actor) = (&access.organization.id, &access.account.email);
        if change.reset || change.set.is_some() {
            hub.set_firewall(organization, actor, &change.scope, change.set.as_deref())
        } else {
            hub.change_allowed_sites(
                organization,
                actor,
                &change.scope,
                &change.add,
                &change.remove,
            )
            .map(Some)
        }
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
