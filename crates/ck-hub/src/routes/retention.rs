//! The retention setting of an organization (W7 7.2) and the records of what the daily job deleted.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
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

pub(super) async fn contestant_preview(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    use crate::contestant_preview::{PreviewError, Selector};

    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let selector = serde_json::from_slice::<PreviewInput>(&body)
        .ok()
        .and_then(|input| match (input.stick_id, input.handle) {
            (Some(id), None) => ck_protocol::StickId::parse(&id).ok().map(Selector::Stick),
            (None, Some(handle)) if crate::submissions::is_handle(&handle) => {
                Some(Selector::Handle(handle))
            }
            _ => None,
        });
    let Some(selector) = selector else {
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
        Ok(Err(PreviewError::NotFound)) => denied((
            StatusCode::NOT_FOUND,
            "The contestant was not found in this contest.",
        )),
        Ok(Err(PreviewError::Ambiguous)) => denied((
            StatusCode::CONFLICT,
            "The contestant's assignment is ambiguous.",
        )),
        Ok(Err(PreviewError::MultipleRounds)) => denied((
            StatusCode::CONFLICT,
            "Contests with multiple judge rounds cannot be previewed.",
        )),
        Ok(Err(PreviewError::UnknownWindow)) => denied((
            StatusCode::CONFLICT,
            "This contest has no verified time window for the preview.",
        )),
        Ok(Err(PreviewError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
