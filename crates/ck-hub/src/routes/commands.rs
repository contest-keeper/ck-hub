//! Commands an organizer queues for a stick and the stick acknowledges.

use crate::activity::{BatchRef, Mark};
use crate::batch::Targets;
use crate::commands::action_type;

use super::{
    Access, Arc, Bytes, CommandError, Deserialize, HeaderMap, Hub, IntoResponse, Json, Path,
    Response, Role, State, StatusCode, denied, json, require_in, unavailable,
};

/// A pause that did not come through the pause buttons would lock a stick without the Hub knowing
/// the organiser approved it.
const PAUSE_ONLY: &str = "Use the pause buttons to pause or resume.";

fn is_pause(action: &ck_protocol::Action) -> bool {
    matches!(
        action,
        ck_protocol::Action::Pause { .. } | ck_protocol::Action::Resume
    )
}

pub(super) async fn commands_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => show_commands(hub, access, id).await,
        Err(reason) => denied(reason),
    }
}

pub(super) async fn show_commands(hub: Arc<Hub>, access: Access, id: String) -> Response {
    match tokio::task::spawn_blocking(move || hub.commands_of_stick(&access.organization.id, &id))
        .await
    {
        Ok(Ok(Some(list))) => Json(list).into_response(),
        Ok(Ok(None)) => (StatusCode::NOT_FOUND, "The stick was not found.").into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn one_command(
    State(hub): State<Arc<Hub>>,
    Path((slug, command_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.command_of(&access.organization.id, &command_id))
        .await
    {
        Ok(Ok(Some(command))) => Json(command).into_response(),
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The command was not found." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn send_command_in(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => queue_command(hub, access, id, body).await,
        Err(reason) => denied(reason),
    }
}

#[derive(Deserialize)]
pub(super) struct NewCommandBody {
    action: ck_protocol::Action,
    #[serde(default)]
    lifetime_seconds: Option<i64>,
}

pub(super) async fn queue_command(
    hub: Arc<Hub>,
    access: Access,
    id: String,
    body: Bytes,
) -> Response {
    let bad =
        |why: String| (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response();
    let body: NewCommandBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => return bad(format!("The command could not be read: {error}")),
    };
    if is_pause(&body.action) {
        return bad(PAUSE_ONLY.to_owned());
    }
    let result = tokio::task::spawn_blocking(move || {
        // The kind only: the text of a message does not belong in the log.
        let kind = action_type(&body.action).replace('_', " ");
        let sent = hub.send_command(
            &access.organization.id,
            &access.account,
            &id,
            body.action,
            body.lifetime_seconds,
        );
        let name = hub.stick_name(&access.organization.id, &id);
        let (what, result) = match &sent {
            Ok(_) => (format!("sent the {kind} command to {name}"), "queued"),
            // A refused send is an action too: the log says who tried and why it did not go.
            Err(CommandError::Store(_) | CommandError::NotFound) => return sent,
            Err(error) => (
                format!("could not send the {kind} command to {name}: {error}"),
                "failed",
            ),
        };
        hub.note_marked(
            &access.organization.id,
            &access.account.email,
            what,
            Some(&id),
            Mark {
                batch: None,
                result: Some(result),
            },
        );
        sent
    })
    .await;
    let refuse =
        |status: StatusCode, why: String| (status, Json(json!({ "error": why }))).into_response();
    match result {
        Ok(Ok(command)) => (StatusCode::CREATED, Json(command)).into_response(),
        Ok(Err(CommandError::BadRequest(why))) => bad(why),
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

pub(super) async fn thread_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.thread_of_stick(&access.organization.id, &id))
        .await
    {
        Ok(Ok(Some(list))) => Json(list).into_response(),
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
pub(super) struct NewMessageBody {
    text: String,
    /// An announcement: every stick of this contest, online or not. Not with `stick_ids`.
    #[serde(default)]
    contest: Option<String>,
    #[serde(default)]
    stick_ids: Vec<String>,
}

pub(super) async fn send_messages_in(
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
    let body: NewMessageBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("The message could not be read: {error}"),
            );
        }
    };
    let contest = match (body.contest, body.stick_ids.is_empty()) {
        (Some(name), true) if !name.trim().is_empty() => Some(name),
        (None, _) => None,
        _ => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "Choose a contest or some sticks, not both.".to_owned(),
            );
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let stick_ids = match &contest {
            // Resolved here, from this organization's own sticks, so a stale page cannot pick others.
            Some(name) => {
                hub.target_ids(&access.organization.id, &Targets::Contest(name.clone()))?
            }
            None => body.stick_ids,
        };
        if contest.is_some() && stick_ids.is_empty() {
            return Err(CommandError::BadRequest(
                "There is no stick to send to.".to_owned(),
            ));
        }
        let sent = hub.send_message(
            &access.organization.id,
            &access.account,
            &stick_ids,
            body.text.trim(),
        )?;
        // How many, never the text: a message does not belong in the log.
        let batch = sent.batch.as_ref().map(|id| BatchRef {
            id: id.clone(),
            size: u32::try_from(sent.sent + sent.skipped.len()).unwrap_or(u32::MAX),
        });
        hub.note_marked(
            &access.organization.id,
            &access.account.email,
            format!(
                "{} {} {}{}",
                if contest.is_some() {
                    "made an announcement to"
                } else {
                    "sent a message to"
                },
                sent.sent,
                if sent.sent == 1 { "stick" } else { "sticks" },
                contest
                    .map(|c| format!(" of the contest {c}"))
                    .unwrap_or_default()
            ),
            None,
            Mark {
                batch: batch.as_ref(),
                result: None,
            },
        );
        Ok(sent)
    })
    .await;
    match result {
        Ok(Ok(sent)) => Json(sent).into_response(),
        Ok(Err(CommandError::BadRequest(why))) => refuse(StatusCode::BAD_REQUEST, why),
        Ok(Err(error @ CommandError::RateLimited)) => {
            refuse(StatusCode::TOO_MANY_REQUESTS, error.to_string())
        }
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewBatchBody {
    /// Every stick of this contest that can take the actions. Not with `stick_ids`.
    #[serde(default)]
    contest: Option<String>,
    #[serde(default)]
    stick_ids: Vec<String>,
    actions: Vec<ck_protocol::Action>,
    /// The number of sticks the caller saw; required when an action ends something.
    #[serde(default)]
    confirm: Option<usize>,
    #[serde(default)]
    lifetime_seconds: Option<i64>,
}

pub(super) async fn send_batch_in(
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
    let body: NewBatchBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("The batch could not be read: {error}"),
            );
        }
    };
    if body.actions.iter().any(is_pause) {
        return refuse(StatusCode::BAD_REQUEST, PAUSE_ONLY.to_owned());
    }
    let targets = match (body.contest, body.stick_ids.is_empty()) {
        (Some(name), true) if !name.trim().is_empty() => Targets::Contest(name),
        (None, false) => Targets::Sticks(body.stick_ids),
        _ => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "Choose a contest or some sticks, not both.".to_owned(),
            );
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let batch = hub.run_batch(
            &access.organization.id,
            &access.account,
            &targets,
            &body.actions,
            body.confirm,
            body.lifetime_seconds,
        )?;
        // Counts and kinds only: the text of a message does not belong in the log.
        let kinds: Vec<String> = body
            .actions
            .iter()
            .map(|a| action_type(a).replace('_', " "))
            .collect();
        let tag = batch.batch.as_ref().map(|id| BatchRef {
            id: id.clone(),
            size: u32::try_from(batch.targets).unwrap_or(u32::MAX),
        });
        hub.note_marked(
            &access.organization.id,
            &access.account.email,
            format!(
                "sent a batch ({}) to {} {}: {} queued, {} skipped",
                kinds.join(", "),
                batch.targets,
                if batch.targets == 1 {
                    "stick"
                } else {
                    "sticks"
                },
                batch.queued,
                batch.skipped
            ),
            None,
            Mark {
                batch: tag.as_ref(),
                result: None,
            },
        );
        Ok(batch)
    })
    .await;
    match result {
        Ok(Ok(batch)) => Json(batch).into_response(),
        Ok(Err(CommandError::BadRequest(why))) => refuse(StatusCode::BAD_REQUEST, why),
        Ok(Err(error @ CommandError::RateLimited)) => {
            refuse(StatusCode::TOO_MANY_REQUESTS, error.to_string())
        }
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
