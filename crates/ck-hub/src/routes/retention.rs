//! The retention setting of an organization (W7 7.2) and the records of what the daily job deleted.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, require_totp, unavailable,
};
use crate::retention::{DEFAULT_DAYS, MAX_DAYS, MIN_DAYS, RetentionError};

/// Both fields are required: a request that leaves `holds` out must not lift every hold.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    days: u16,
    holds: Vec<String>,
}

pub(super) const MAX_RETENTION_BODY_BYTES: usize = 128 * 1024;

pub(super) async fn retention_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.retention_of(&access.organization.id)).await {
        Ok(Ok((settings, records))) => {
            let records: Vec<_> = records
                .into_iter()
                .map(|r| {
                    json!({
                        "at": r.at.format(&time::format_description::well_known::Rfc3339).unwrap_or_default(),
                        "days": r.days,
                        "counts": r.counts,
                    })
                })
                .collect();
            (
                [("cache-control", "private, no-store")],
                Json(json!({
                    "days": settings.days,
                    "holds": settings.holds,
                    "default_days": DEFAULT_DAYS,
                    "min_days": MIN_DAYS,
                    "max_days": MAX_DAYS,
                    "records": records,
                })),
            )
                .into_response()
        }
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn save_retention(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Owner only: a shorter period deletes data on the next run.
    let access = match require_in(&hub, &headers, slug, Role::Owner).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let input: Input = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("the request is not a retention setting: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let what = format!(
            "set the retention to {} days, holds: {}",
            input.days,
            input.holds.join(", ")
        );
        hub.set_retention(&access.organization.id, input.days, input.holds)?;
        hub.note(&access.organization.id, &access.account.email, what, None);
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(RetentionError::Invalid(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(RetentionError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewInput {
    stick_id: Option<String>,
    handle: Option<String>,
}

fn selector_of(body: &[u8]) -> Option<crate::contestant_preview::Selector> {
    use crate::contestant_preview::Selector;

    serde_json::from_slice::<PreviewInput>(body)
        .ok()
        .and_then(|input| match (input.stick_id, input.handle) {
            (Some(id), None) => ck_protocol::StickId::parse(&id).ok().map(Selector::Stick),
            (None, Some(handle)) if crate::submissions::is_handle(&handle) => {
                Some(Selector::Handle(handle))
            }
            _ => None,
        })
}

/// Role, then the body, then the code: a malformed body must not use up a correct code.
#[allow(clippy::result_large_err)] // The error is the reply itself, built once per request.
async fn totp_selector(
    hub: &Arc<Hub>,
    headers: &HeaderMap,
    slug: String,
    needed: Role,
    body: &[u8],
) -> Result<(super::Access, crate::contestant_preview::Selector), Response> {
    let access = require_in(hub, headers, slug, needed)
        .await
        .map_err(denied)?;
    let Some(selector) = selector_of(body) else {
        return Err(denied((
            StatusCode::BAD_REQUEST,
            "Provide one stick ID or bound judge handle.",
        )));
    };
    let access = require_totp(hub, headers, access).await.map_err(denied)?;
    Ok((access, selector))
}

fn refused(error: crate::contestant_preview::PreviewError) -> Response {
    use crate::contestant_preview::PreviewError;

    match error {
        PreviewError::NotFound => denied((
            StatusCode::NOT_FOUND,
            "The contestant was not found in this contest.",
        )),
        PreviewError::Ambiguous => denied((
            StatusCode::CONFLICT,
            "The contestant's assignment is ambiguous.",
        )),
        PreviewError::MultipleRounds => denied((
            StatusCode::CONFLICT,
            "Contests with multiple judge rounds cannot be previewed.",
        )),
        PreviewError::UnknownWindow => denied((
            StatusCode::CONFLICT,
            "This contest has no verified time window for the preview.",
        )),
        PreviewError::NotOver => denied((
            StatusCode::CONFLICT,
            "A contestant can be deleted one day after the contest has ended.",
        )),
        PreviewError::Store(error) => {
            tracing::error!("{error}");
            unavailable()
        }
    }
}

pub(super) async fn contestant_preview(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Some(selector) = selector_of(&body) else {
        return denied((
            StatusCode::BAD_REQUEST,
            "Provide one stick ID or bound judge handle.",
        ));
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.contestant_preview(
            &access.organization.id,
            access.organization.slug == "default",
            &name,
            &selector,
        )
    })
    .await;
    match result {
        Ok(Ok(counts)) => (
            [("cache-control", "private, no-store")],
            Json(json!({ "counts": counts })),
        )
            .into_response(),
        Ok(Err(error)) => refused(error),
        Err(_) => unavailable(),
    }
}

/// Owner only, and a fresh authenticator code: the deletion cannot be undone.
pub(super) async fn delete_contestant(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (access, selector) = match totp_selector(&hub, &headers, slug, Role::Owner, &body).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.delete_contestant(
            &access.organization.id,
            access.organization.slug == "default",
            &access.account.email,
            &name,
            &selector,
        )
    })
    .await;
    match result {
        Ok(Ok(counts)) => (
            [("cache-control", "private, no-store")],
            Json(json!({ "counts": counts })),
        )
            .into_response(),
        Ok(Err(error)) => refused(error),
        Err(_) => unavailable(),
    }
}

/// Makes the dispute export of one contestant and answers with its five-minute read-only link.
pub(super) async fn contestant_dispute_export(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    use crate::dispute_export::ExportError;

    // Decrypted pictures of one person: a fresh authenticator code, like the deletion.
    let (access, selector) = match totp_selector(&hub, &headers, slug, Role::Admin, &body).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.dispute_export(
            &access.organization.id,
            access.organization.slug == "default",
            &name,
            &selector,
            &access.account.email,
        )
    })
    .await;
    match result {
        Ok(Ok(url)) => (
            StatusCode::CREATED,
            [("cache-control", "private, no-store")],
            Json(json!({ "url": url, "expires_in_seconds": crate::LINK_LIFETIME_MINUTES * 60, "deleted_after_hours": 24 })),
        )
            .into_response(),
        Ok(Err(ExportError::Scope(error))) => refused(error),
        Ok(Err(ExportError::NoStorage)) => denied((
            StatusCode::SERVICE_UNAVAILABLE,
            "This Hub has no storage that can hand out an export link.",
        )),
        Ok(Err(ExportError::Busy)) => denied((
            StatusCode::TOO_MANY_REQUESTS,
            "An export of this organization is still being made. Try again shortly.",
        )),
        Ok(Err(ExportError::Failed)) | Err(_) => unavailable(),
    }
}
