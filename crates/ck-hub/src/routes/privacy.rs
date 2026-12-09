//! The privacy notice of an organization (W7 7.4): read by Forge to write onto sticks, set by the owner.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
};
use crate::privacy::{DEFAULT_EN, DEFAULT_RO, MAX_CHARS, PrivacyError};

/// 2 000 characters of at most 4 bytes, or 6 bytes when JSON escapes them, and some slack.
pub(super) const MAX_PRIVACY_BODY_BYTES: usize = 16 * 1024;

/// `text: null` goes back to the defaults. An empty text is refused, not read as `null`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    // `deserialize_with` makes the field required: a request without it must not clear the notice.
    #[serde(deserialize_with = "Option::deserialize")]
    text: Option<String>,
}

pub(super) async fn privacy_notice_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.privacy_notice_of(&access.organization.id)).await
    {
        Ok(Ok(text)) => (
            [("cache-control", "private, no-store")],
            // `text` is the saved notice only. The defaults are drafts: a stick gets one only when
            // a person chose to save it.
            Json(json!({
                "text": text,
                "defaults": { "en": DEFAULT_EN, "ro": DEFAULT_RO },
                "max_chars": MAX_CHARS,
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

pub(super) async fn save_privacy_notice(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Owner).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let input: Input = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("the request is not a privacy notice: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.set_privacy_notice(&access.organization.id, input.text.as_deref())?;
        // The text is not in the log, only that it changed.
        let what = if input.text.is_some() {
            "changed the privacy notice"
        } else {
            "went back to the default privacy notice"
        };
        hub.note(
            &access.organization.id,
            &access.account.email,
            what.to_owned(),
            None,
        );
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(PrivacyError::Invalid(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(PrivacyError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
