//! The privacy notice of an organization (W7 7.4): read by Forge to write onto sticks, set by the owner.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
};
use crate::privacy::{DEFAULT_EN, DEFAULT_RO, MAX_CHARS, PrivacyError};

/// 2 000 characters of at most 4 bytes, or 6 bytes when JSON escapes them, and some slack.
pub(super) const MAX_PRIVACY_BODY_BYTES: usize = 16 * 1024;

fn bad(why: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
}

/// The body is exactly `{"text": string | null}`: `null` goes back to the defaults, an empty text is
/// refused later, and a missing key or an array such as `[null]` never clears the notice.
fn text_of(body: &[u8]) -> Result<Option<String>, &'static str> {
    const WHY: &str = r#"the request is {"text": a string, or null for the defaults}"#;
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(mut fields)) if fields.len() == 1 => {
            match fields.remove("text") {
                Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::String(text)) => Ok(Some(text)),
                _ => Err(WHY),
            }
        }
        _ => Err(WHY),
    }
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
    let text = match text_of(&body) {
        Ok(text) => text,
        Err(why) => return bad(why),
    };
    let result = tokio::task::spawn_blocking(move || {
        hub.set_privacy_notice(&access.organization.id, text.as_deref())?;
        // The text is not in the log, only that it changed.
        let what = if text.is_some() {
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
        Ok(Err(PrivacyError::Invalid(why))) => bad(&why),
        Ok(Err(PrivacyError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
