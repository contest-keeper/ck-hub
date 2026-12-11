//! Organizer notes about a stick or a contest. Admins and owners only: they are about people.

use crate::notes::OrganizerNote;

use super::{
    Arc, Bytes, CommandError, Deserialize, HeaderMap, Hub, IntoResponse, Json, Path, Response,
    Role, State, StatusCode, denied, json, require_in, unavailable,
};

pub(super) async fn notes_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.organizer_notes_of(&access.organization.id, &id))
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

#[derive(Deserialize)]
struct NewNote {
    text: String,
    /// Also send it to the stick, for its evidence log.
    #[serde(default)]
    send_to_stick: bool,
}

pub(super) async fn add_note_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let refuse =
        |status: StatusCode, why: String| (status, Json(json!({ "error": why }))).into_response();
    let body: NewNote = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("The note could not be read: {error}"),
            );
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.add_organizer_note(
            &access.organization.id,
            &access.account,
            &id,
            &body.text,
            body.send_to_stick,
        )
    })
    .await;
    note_answer(result)
}

fn note_answer(
    result: Result<Result<OrganizerNote, CommandError>, tokio::task::JoinError>,
) -> Response {
    let refuse =
        |status: StatusCode, why: String| (status, Json(json!({ "error": why }))).into_response();
    match result {
        Ok(Ok(note)) => (StatusCode::CREATED, Json(note)).into_response(),
        Ok(Err(CommandError::BadRequest(why))) => refuse(StatusCode::BAD_REQUEST, why),
        Ok(Err(error @ CommandError::NotFound)) => refuse(StatusCode::NOT_FOUND, error.to_string()),
        Ok(Err(error @ CommandError::TooManyOpen)) => {
            refuse(StatusCode::CONFLICT, error.to_string())
        }
        Ok(Err(error @ CommandError::RateLimited)) => {
            refuse(StatusCode::TOO_MANY_REQUESTS, error.to_string())
        }
        Ok(Err(CommandError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn contest_notes_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || {
        hub.contest_notes_of(&access.organization.id, &contest)
    })
    .await
    {
        Ok(Ok(Some(list))) => {
            ([("cache-control", "private, no-store")], Json(list)).into_response()
        }
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The contest was not found." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn add_contest_note_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(body) = serde_json::from_slice::<NewNote>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "The note could not be read." })),
        )
            .into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.add_contest_note(
            &access.organization.id,
            &access.account,
            &contest,
            &body.text,
        )
    })
    .await;
    if matches!(result, Ok(Err(CommandError::NotFound))) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The contest was not found." })),
        )
            .into_response();
    }
    note_answer(result)
}
