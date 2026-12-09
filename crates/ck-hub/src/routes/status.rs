use super::{
    Arc, HeaderMap, Hub, IntoResponse, Path, Response, Role, State, StatusCode, denied, require_in,
};

pub(super) async fn authorize_incidents(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    // The ingress writes the public blob only after the Hub's usual session and role checks.
    match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => {
            // The list is one platform-wide public document, so an admin of a customer organization
            // must not write it: only an admin of the operator (default) organization may.
            if tokio::task::spawn_blocking(move || hub.is_operator(&access.organization.id))
                .await
                .unwrap_or(false)
            {
                StatusCode::NO_CONTENT.into_response()
            } else {
                StatusCode::FORBIDDEN.into_response()
            }
        }
        Err(reason) => denied(reason),
    }
}

pub(super) async fn dependency(
    State(hub): State<Arc<Hub>>,
    Path(component): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    // Only the ingress's own probes may do these checks, which can read storage.
    let trusted = hub.ingress_secret.as_ref().is_some_and(|secret| {
        headers
            .get(crate::status::PROBE_HEADER)
            .is_some_and(|given| {
                ck_crypto::sha256_hex(given.as_bytes()) == ck_crypto::sha256_hex(secret.as_bytes())
            })
    });
    if !trusted {
        return StatusCode::NOT_FOUND;
    }
    tokio::task::spawn_blocking(move || {
        let up = match component.as_str() {
            "recordings" => hub
                .recordings
                .as_ref()
                .map(|(blobs, _)| blobs.upload_storage_available()),
            "downloads" => {
                hub.images
                    .as_ref()
                    .zip(hub.download.as_ref())
                    .map(|(images, download)| {
                        images.list().is_ok_and(|images| !images.is_empty())
                            && download
                                .link(super::downloads::FORGE_INSTALLER, (hub.clock)())
                                .is_ok()
                    })
            }
            _ => return StatusCode::NOT_FOUND,
        };
        match up {
            Some(true) => StatusCode::OK,
            Some(false) => StatusCode::SERVICE_UNAVAILABLE,
            None => StatusCode::NO_CONTENT,
        }
    })
    .await
    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
}
