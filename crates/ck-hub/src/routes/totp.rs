//! Turning two-factor sign-in on and off, and the guard for actions that want a fresh code.

use crate::totp::TotpError;

use super::{
    Access, AccessError, Arc, Denied, Deserialize, HeaderMap, Hub, IntoResponse, Json, Response,
    Role, State, StatusCode, denied, denied_for, json, require_in, session_token, unavailable,
};

/// The header that carries a code for one action.
const CODE_HEADER: &str = "x-ck-totp";

/// [`require_in`] and a fresh authenticator code in the `X-CK-TOTP` header: for the actions that
/// must not run on a session alone, such as deleting people's data. The account must have
/// two-factor on, so it cannot be skipped by never turning it on.
// Its first caller is the contestant deletion (W3 7.3), in its own PR.
#[allow(dead_code)]
pub(super) async fn require_totp_in(
    hub: &Arc<Hub>,
    headers: &HeaderMap,
    slug: String,
    needed: Role,
) -> Result<Access, Denied> {
    let access = require_in(hub, headers, slug, needed).await?;
    let code = headers
        .get(CODE_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let hub = Arc::clone(hub);
    let account = access.account.clone();
    match tokio::task::spawn_blocking(move || hub.check_account_totp(&account, &code)).await {
        Ok(Ok(())) => Ok(access),
        Ok(Err(error)) => Err(refused(&error)),
        Err(_) => Err(denied_for(&AccessError::Unavailable)),
    }
}

fn refused(error: &TotpError) -> Denied {
    match error {
        TotpError::NotEnrolled => (
            StatusCode::FORBIDDEN,
            "Turn on two-factor sign-in first, then try again.",
        ),
        TotpError::WrongCode => (
            StatusCode::FORBIDDEN,
            "A fresh code from your authenticator app is needed.",
        ),
        TotpError::TooManyAttempts => (
            StatusCode::TOO_MANY_REQUESTS,
            "There have been too many incorrect codes. Please wait a few minutes.",
        ),
        TotpError::WrongPassword => (StatusCode::FORBIDDEN, "That password is not right."),
        TotpError::AlreadyEnrolled => (StatusCode::CONFLICT, "Two-factor sign-in is already on."),
        TotpError::Unavailable => denied_for(&AccessError::Unavailable),
    }
}

async fn account_of(hub: &Arc<Hub>, headers: &HeaderMap) -> Result<crate::Account, Denied> {
    let Some(token) = session_token(headers) else {
        return Err(denied_for(&AccessError::Unauthorized));
    };
    let hub = Arc::clone(hub);
    match tokio::task::spawn_blocking(move || hub.account(&token)).await {
        Ok(result) => result.map_err(|reason| denied_for(&reason)),
        Err(_) => Err(denied_for(&AccessError::Unavailable)),
    }
}

pub(super) async fn totp_begin(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Response {
    let account = match account_of(&hub, &headers).await {
        Ok(account) => account,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.totp_begin(&account)).await {
        Ok(Ok(enrolment)) => (
            [("cache-control", "no-store")],
            Json(json!({
                "secret": enrolment.secret,
                "uri": enrolment.uri,
                "pending": enrolment.pending,
            })),
        )
            .into_response(),
        Ok(Err(error)) => denied(refused(&error)),
        Err(_) => unavailable(),
    }
}

#[derive(Deserialize)]
pub(super) struct EnableBody {
    password: String,
    pending: String,
    code: String,
}

pub(super) async fn totp_enable(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(body): Json<EnableBody>,
) -> Response {
    let account = match account_of(&hub, &headers).await {
        Ok(account) => account,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || {
        hub.totp_enable(&account, &body.password, &body.pending, &body.code)
    })
    .await
    {
        // Every session ended, this one too: the person logs in again, with a code.
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => denied(refused(&error)),
        Err(_) => unavailable(),
    }
}

#[derive(Deserialize)]
pub(super) struct DisableBody {
    code: String,
}

pub(super) async fn totp_disable(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Json(body): Json<DisableBody>,
) -> Response {
    let account = match account_of(&hub, &headers).await {
        Ok(account) => account,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.totp_disable(&account, &body.code)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => denied(refused(&error)),
        Err(_) => unavailable(),
    }
}
