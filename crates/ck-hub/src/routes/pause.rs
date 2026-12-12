//! The pause buttons (W5c): approve a pause for one stick or a contest, or end one.

use super::{
    Arc, Bytes, Deserialize, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State,
    StatusCode, denied, json, require_in, unavailable,
};
use crate::PauseError;

#[derive(Deserialize)]
pub(super) struct PauseBody {
    #[serde(default)]
    contest: String,
    minutes: u16,
    #[serde(default)]
    reason: Option<String>,
}

fn answer(error: PauseError) -> Response {
    let refuse =
        |status: StatusCode, why: String| (status, Json(json!({ "error": why }))).into_response();
    match error {
        PauseError::NotFound => refuse(StatusCode::NOT_FOUND, error.to_string()),
        PauseError::BadRequest(why) => refuse(StatusCode::BAD_REQUEST, why),
        PauseError::Store(error) => {
            tracing::error!("{error}");
            unavailable()
        }
    }
}

pub(super) async fn start_pause_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(body) = serde_json::from_slice::<PauseBody>(&body) else {
        return answer(PauseError::BadRequest(
            "The pause could not be read.".to_owned(),
        ));
    };
    match tokio::task::spawn_blocking(move || {
        hub.start_pause(
            &access.organization.id,
            &access.account,
            &id,
            body.minutes,
            body.reason,
        )
    })
    .await
    {
        Ok(Ok(outcome)) => (StatusCode::CREATED, Json(outcome)).into_response(),
        Ok(Err(error)) => answer(error),
        Err(_) => unavailable(),
    }
}

pub(super) async fn end_pause_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || {
        hub.end_pause(&access.organization.id, &access.account, &id)
    })
    .await
    {
        Ok(Ok(outcome)) => Json(outcome).into_response(),
        Ok(Err(error)) => answer(error),
        Err(_) => unavailable(),
    }
}

pub(super) async fn start_contest_pause_in(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(body) = serde_json::from_slice::<PauseBody>(&body) else {
        return answer(PauseError::BadRequest(
            "The pause could not be read.".to_owned(),
        ));
    };
    if body.contest.trim().is_empty() {
        return answer(PauseError::BadRequest("Choose a contest.".to_owned()));
    }
    match tokio::task::spawn_blocking(move || {
        hub.start_contest_pause(
            &access.organization.id,
            &access.account,
            &body.contest,
            body.minutes,
            body.reason.as_deref(),
        )
    })
    .await
    {
        Ok(Ok(results)) => {
            let (done, failed): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
            // An approval can stand without the stick having been told (`not_sent`): report it apart.
            let not_sent = done
                .iter()
                .filter_map(|outcome| outcome.as_ref().ok())
                .filter(|outcome| outcome.not_sent.is_some())
                .count();
            Json(json!({
                "paused": done.len(),
                "not_sent": not_sent,
                "failed": failed
                    .into_iter()
                    .filter_map(Result::err)
                    .map(|(stick, why)| json!({ "stick_id": stick, "error": why }))
                    .collect::<Vec<_>>(),
            }))
            .into_response()
        }
        Ok(Err(error)) => answer(error),
        Err(_) => unavailable(),
    }
}
