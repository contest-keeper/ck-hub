//! The organiser's acceptance of the Terms of Service and the DPA.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
};
use crate::terms::{DPA_VERSION, TERMS_VERSION, TermsError};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    tos_version: String,
    dpa_version: String,
    language: String,
}

pub(super) async fn terms_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    match tokio::task::spawn_blocking(move || hub.terms_acceptances(&access.organization.id)).await
    {
        Ok(Ok(list)) => (
            [("cache-control", "private, no-store")],
            Json(json!({
                "current": { "tos_version": TERMS_VERSION, "dpa_version": DPA_VERSION },
                "accepted": list,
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

pub(super) async fn accept_terms(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Owner only: the owner is the organiser who answers for the contract.
    let access = match require_in(&hub, &headers, slug, Role::Owner).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let input: Input = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("the request is not an acceptance: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let entry = hub.accept_terms(
            &access.organization.id,
            &access.account.id,
            &access.account.email,
            &input.tos_version,
            &input.dpa_version,
            &input.language,
        )?;
        hub.note(
            &access.organization.id,
            &access.account.email,
            format!("accepted the terms and DPA, version {}", entry.tos_version),
            None,
        );
        Ok(entry)
    })
    .await;
    match result {
        Ok(Ok(entry)) => (StatusCode::CREATED, Json(entry)).into_response(),
        Ok(Err(TermsError::Invalid)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "the terms or DPA version is not the current one, or the language is unknown" })),
        )
            .into_response(),
        Ok(Err(TermsError::Store(error))) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
