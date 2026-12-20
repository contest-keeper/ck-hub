//! Admin and Forge access to organization documents and a contest's explicit choices.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use base64::Engine as _;
use ck_protocol::{MAX_DOC_PACKAGES, MAX_DOCS_ARCHIVE_BYTES, is_valid_doc_name, is_valid_sha256};
use serde::Deserialize;
use tokio::sync::{Semaphore, oneshot};
use tokio::time::Instant;

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, streamed, unavailable,
};
use crate::doc_file;
use crate::documentation::{DocError, DocFile, DocInput, DocKind, DocUpload, curated, label};
use crate::download::encode;
use crate::recordings::{Blobs, CHUNK_BYTES};

pub(super) const METADATA_BYTES: usize = 16 * 1024;
static CHUNKS: Semaphore = Semaphore::const_new(4);
static FINALIZERS: Semaphore = Semaphore::const_new(2);

fn blobs(hub: &Hub) -> Result<&dyn Blobs, DocError> {
    hub.recordings
        .as_ref()
        .map(|(blobs, _)| blobs.as_ref())
        .ok_or(DocError::Unavailable)
}

fn current(hub: &Hub, org: &str, id: &str) -> Result<DocUpload, DocError> {
    // Refuse malformed IDs before they can become a storage address.
    if !is_valid_sha256(id) {
        return Err(DocError::NotFound);
    }
    hub.store.doc_upload(org, id)?.ok_or(DocError::NotFound)
}

fn available(hub: &Hub, org: &str) -> Result<(Vec<DocFile>, bool), DocError> {
    let source = hub.curated_docs.as_deref().map(curated).transpose();
    let curated_unavailable = source.is_err();
    let mut files = source.ok().flatten().unwrap_or_default();
    files.extend(
        hub.store
            .doc_uploads(org)?
            .into_iter()
            .filter(DocUpload::ready)
            .map(|upload| upload.file),
    );
    Ok((files, curated_unavailable))
}

fn cache_free(value: impl serde::Serialize) -> Response {
    ([(CACHE_CONTROL, "private, no-store")], Json(value)).into_response()
}

fn answer(result: Result<Response, DocError>) -> Response {
    let (status, error) = match result {
        Ok(response) => return response,
        Err(DocError::Bad(error)) => (StatusCode::BAD_REQUEST, error),
        Err(DocError::NotFound) => (
            StatusCode::NOT_FOUND,
            "the document or contest was not found",
        ),
        Err(DocError::Unavailable) => return unavailable(),
        Err(DocError::Type) => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected PDF, HTML, UTF-8 text or a tar.zst archive",
        ),
        Err(DocError::TooLarge) => (StatusCode::PAYLOAD_TOO_LARGE, "the document is too large"),
        Err(DocError::Quota) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "the organization's 512 MiB allowance is full",
        ),
        Err(DocError::Incomplete) => (
            StatusCode::CONFLICT,
            "the document is incomplete or its upload expired",
        ),
    };
    (status, Json(json!({ "error": error }))).into_response()
}

async fn work(f: impl FnOnce() -> Result<Response, DocError> + Send + 'static) -> Response {
    answer(
        tokio::task::spawn_blocking(f)
            .await
            .unwrap_or(Err(DocError::Unavailable)),
    )
}

pub(super) async fn catalog(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    work(move || {
        let (packages, curated_unavailable) = available(&hub, &access.organization.id)?;
        Ok(cache_free(json!({
            "packages": packages, "curated_unavailable": curated_unavailable,
            "chunk_size": CHUNK_BYTES, "max_bytes": MAX_DOCS_ARCHIVE_BYTES, "max_picks": MAX_DOC_PACKAGES
        })))
    }).await
}

fn reserve(hub: &Hub, org: &str, upload: &DocUpload) -> Result<DocUpload, DocError> {
    let blobs = blobs(hub)?;
    let now = (hub.clock)();
    if let Some(saved) = hub.store.reserve_doc(org, upload)? {
        let missing = saved.ready() && blobs.committed_size(&saved.blob(org))?.is_none();
        if !saved.expired(now) && !missing {
            return Ok(saved);
        }
    }
    // Only check storage when the reservation cannot be used. External lifecycle rules can remove
    // completed blobs. Abandoned reservations are reclaimed after expiry and a storage-call grace period.
    for stale in hub.store.doc_uploads(org)? {
        if stale.reclaimable(now)
            && (!stale.ready() || blobs.committed_size(&stale.blob(org))?.is_none())
        {
            if !stale.ready() {
                blobs.delete(&stale.blob(org))?;
            }
            hub.store.forget_doc(org, &stale)?;
        }
    }
    let saved = hub.store.reserve_doc(org, upload)?.ok_or(DocError::Quota)?;
    if saved.expired(now) {
        return Err(DocError::Incomplete);
    }
    Ok(saved)
}

pub(super) async fn start(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    work(move || {
        let input: DocInput = serde_json::from_slice(&body)
            .map_err(|_| DocError::Bad("expected filename, size and block checksums"))?;
        let upload = DocUpload::new(input, (hub.clock)())?;
        let reserved = reserve(&hub, &access.organization.id, &upload)?;
        Ok((
            StatusCode::CREATED,
            cache_free(json!({ "id": reserved.file.id, "ready": reserved.ready() })),
        )
            .into_response())
    })
    .await
}

pub(super) async fn put_block(
    State(hub): State<Arc<Hub>>,
    Path((slug, id, index)): Path<(String, String, u32)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(slot) = CHUNKS.try_acquire() else {
        return unavailable();
    };
    let body =
        match tokio::time::timeout(Duration::from_secs(120), to_bytes(body, CHUNK_BYTES)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(_)) => return answer(Err(DocError::TooLarge)),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        };
    work(move || {
        let _slot = slot;
        let org = &access.organization.id;
        let upload = current(&hub, org, &id)?;
        if upload.expired((hub.clock)()) {
            return Err(DocError::Incomplete);
        }
        upload.stage(blobs(&hub)?, org, index, &body)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

pub(super) async fn complete(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let key = (access.organization.id.clone(), id.clone());
    checked(key, COMPLETE_WAIT, async move {
        // Hashing or inspecting two large uploads at once is enough for the Hub.
        let Ok(slot) = FINALIZERS.acquire().await else {
            return Err(DocError::Unavailable);
        };
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            finish(&hub, &access, &id)
        })
        .await
        .unwrap_or(Err(DocError::Unavailable))
    })
    .await
}

/// Cloudflare drops a request that has no answer after 100 seconds. A check still running by then
/// answers 202 and goes on; the page asks again until it gets the outcome.
const COMPLETE_WAIT: Duration = Duration::from_secs(75);

/// Checks that are running (`None`) or ended in a refusal no request has read yet, by organization
/// and document. It is lost with the process, so the next request after a restart checks again.
static CHECKS: Mutex<BTreeMap<(String, String), Option<DocError>>> = Mutex::new(BTreeMap::new());
/// Checks go on after their request has ended, so the number running is bounded here.
/// shortcut: a refusal nobody asks for again stays until the restart; expire them if that ever adds up.
const MAX_CHECKS: usize = 8;

async fn checked(
    key: (String, String),
    wait: Duration,
    check: impl Future<Output = Result<Response, DocError>> + Send + 'static,
) -> Response {
    let pending = || (StatusCode::ACCEPTED, Json(json!({ "pending": true }))).into_response();
    let deadline = Instant::now() + wait;
    loop {
        {
            let mut checks = CHECKS.lock().unwrap_or_else(PoisonError::into_inner);
            match checks.get(&key).copied() {
                // A second check of the same file would read the whole blob again: wait for this one.
                Some(None) => {}
                Some(Some(refusal)) => {
                    checks.remove(&key);
                    return answer(Err(refusal));
                }
                // Nothing runs, or it ended: this check is the first, or finds the file ready.
                None => {
                    if checks.values().filter(|refusal| refusal.is_none()).count() >= MAX_CHECKS {
                        return unavailable();
                    }
                    checks.insert(key.clone(), None);
                    break;
                }
            }
        }
        if Instant::now() >= deadline {
            return pending();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (send, receive) = oneshot::channel();
    let running = key.clone();
    tokio::spawn(async move {
        let result = check.await;
        {
            let mut checks = CHECKS.lock().unwrap_or_else(PoisonError::into_inner);
            match result.as_ref().err() {
                // Kept until a request answers with it: sending it does not prove anyone read it.
                Some(refusal) => checks.insert(running, Some(*refusal)),
                None => checks.remove(&running),
            };
        }
        // Nobody may be waiting any more.
        let _ = send.send(result);
    });
    match tokio::time::timeout_at(deadline, receive).await {
        Ok(Ok(result)) => {
            if result.is_err() {
                let mut checks = CHECKS.lock().unwrap_or_else(PoisonError::into_inner);
                checks.remove(&key);
            }
            answer(result)
        }
        Ok(Err(_)) => unavailable(),
        Err(_) => pending(),
    }
}

fn finish(hub: &Hub, access: &crate::accounts::Access, id: &str) -> Result<Response, DocError> {
    let org = &access.organization.id;
    let upload = current(hub, org, id)?;
    if upload.ready() {
        return Ok(cache_free(upload.file));
    }
    if upload.expired((hub.clock)()) {
        return Err(DocError::Incomplete);
    }
    let blobs = blobs(hub)?;
    let started = std::time::Instant::now();
    let result = upload.check(blobs, org);
    tracing::info!(
        ms = started.elapsed().as_millis(),
        bytes = upload.file.size,
        "document checked"
    );
    if matches!(result, Err(DocError::Type)) {
        // Refused content has no published metadata. Release its allowance once the blob is gone.
        blobs.delete(&upload.blob(org))?;
        hub.store.forget_doc(org, &upload)?;
    }
    let saved = hub
        .store
        .publish_doc(org, &upload, &result?)?
        .ok_or(DocError::NotFound)?;
    // The upload only reserved the file; the file exists for the organization from here.
    hub.note(
        org,
        &access.account.email,
        format!("added the document {}", saved.file.filename),
        None,
    );
    Ok(cache_free(saved.file))
}

#[derive(Deserialize)]
struct FileInput {
    filename: String,
    title: String,
    #[serde(default)]
    languages: Vec<String>,
    data_base64: String,
}

/// An admin adds one file from their computer to the shared library in a single request. The Hub
/// wraps it into a package, then stores and publishes it like a chunked upload.
pub(super) async fn upload_file(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(slot) = FINALIZERS.acquire().await else {
        return unavailable();
    };
    work(move || {
        let _slot = slot;
        let org = &access.organization.id;
        let input: FileInput = serde_json::from_slice(&body)
            .map_err(|_| DocError::Bad("expected filename, title, languages and data_base64"))?;
        // The name is only a label for the file type; the stored name is made from its safe characters.
        if !ck_protocol::is_valid_stick_file_name(&input.filename)
            || !label(&input.title, 100)
            || input.languages.len() > 8
            || !input
                .languages
                .iter()
                .all(|language| matches!(language.as_str(), "c" | "cpp" | "python3"))
        {
            return Err(DocError::Bad(
                "the file name, title or languages are not valid",
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&input.data_base64)
            .map_err(|_| DocError::Bad("data_base64 is not valid base64"))?;
        let package = doc_file::package(&input.filename, &input.title, &bytes)?;
        let stem: String = input
            .filename
            .rsplit_once('.')
            .map_or(input.filename.as_str(), |(stem, _)| stem)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .take(80)
            .collect();
        let stored = DocInput {
            filename: format!("{stem}.tar.zst"),
            size: package.len() as u64,
            blocks: package
                .chunks(CHUNK_BYTES)
                .map(ck_crypto::sha256_hex)
                .collect(),
        };
        let mut upload = DocUpload::new(stored, (hub.clock)())?;
        input.title.trim().clone_into(&mut upload.file.name);
        upload.file.languages = input.languages;
        let reserved = reserve(&hub, org, &upload)?;
        if reserved.ready() {
            return Ok((StatusCode::CREATED, cache_free(reserved.file)).into_response());
        }
        let blobs = blobs(&hub)?;
        for (index, chunk) in (0u32..).zip(package.chunks(CHUNK_BYTES)) {
            reserved.stage(blobs, org, index, chunk)?;
        }
        let sha = reserved.check(blobs, org)?;
        let saved = hub
            .store
            .publish_doc(org, &reserved, &sha)?
            .ok_or(DocError::NotFound)?;
        hub.note(
            org,
            &access.account.email,
            format!("added the document {}", input.filename),
            None,
        );
        Ok((StatusCode::CREATED, cache_free(saved.file)).into_response())
    })
    .await
}

pub(super) async fn picks(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug.clone(), Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    work(move || {
        let picks = hub
            .store
            .contest_docs(&access.organization.id, &contest)?
            .ok_or(DocError::NotFound)?;
        let root = format!(
            "/api/v1/orgs/{}/contests/{}/docs",
            encode(&slug),
            encode(&contest)
        );
        let packages: Vec<_> = picks
            .into_iter()
            .map(|file| {
                let url = format!("{root}/{}", file.id);
                let mut item = json!(file);
                item["url"] = json!(url);
                item
            })
            .collect();
        Ok(cache_free(json!({ "packages": packages })))
    })
    .await
}

#[derive(Deserialize)]
struct Selection {
    ids: Vec<String>,
}

pub(super) async fn save_picks(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    work(move || {
        let org = &access.organization.id;
        let input: Selection = serde_json::from_slice(&body)
            .map_err(|_| DocError::Bad("expected a list of document ids"))?;
        let mut ids = HashSet::new();
        if input.ids.len() > MAX_DOC_PACKAGES
            || !input
                .ids
                .iter()
                .all(|id| is_valid_doc_name(id) && ids.insert(id))
        {
            return Err(DocError::Bad(
                "the document choices contain too many, duplicate or invalid ids",
            ));
        }
        let existing = hub
            .store
            .contest_docs(org, &contest)?
            .ok_or(DocError::NotFound)?;
        let (catalog, curated_unavailable) = available(&hub, org)?;
        // A catalog update or temporary storage outage must not silently erase an existing curated pick.
        let mut picks = Vec::new();
        for id in input.ids {
            let item = catalog.iter().find(|file| file.id == id).or_else(|| {
                existing
                    .iter()
                    .find(|file| file.id == id && file.is_curated())
            });
            let Some(file) = item else {
                if curated_unavailable && !is_valid_sha256(&id) {
                    return Err(DocError::Unavailable);
                }
                return Err(DocError::Bad(
                    "a document does not belong to this organization's library",
                ));
            };
            picks.push(file.clone());
        }
        let picks_len = picks.len();
        if !hub.store.save_contest_docs(org, &contest, &picks)? {
            return Err(DocError::NotFound);
        }
        hub.note(
            org,
            &access.account.email,
            format!("chose {picks_len} documents for the contest {contest}"),
            None,
        );
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

pub(super) async fn download(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    work(move || {
        let org = &access.organization.id;
        let file = hub
            .store
            .contest_docs(org, &contest)?
            .and_then(|files| files.into_iter().find(|file| file.id == id))
            .ok_or(DocError::NotFound)?;
        deliver(&hub, org, &file)
    })
    .await
}

/// Admin download of any file in the organization's catalog, without choosing a contest first.
pub(super) async fn download_catalog(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    work(move || {
        let org = &access.organization.id;
        let file = available(&hub, org)?
            .0
            .into_iter()
            .find(|file| file.id == id)
            .ok_or(DocError::NotFound)?;
        deliver(&hub, org, &file)
    })
    .await
}

/// Admin preview of a catalog file for a new browser tab: HTML, PDF and text inline, a package as its start page.
/// The session cookie authorizes it, so no token is ever put in the URL.
pub(super) async fn preview_catalog(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let result = tokio::task::spawn_blocking(move || {
        let org = &access.organization.id;
        let file = available(&hub, org)?
            .0
            .into_iter()
            .find(|file| file.id == id)
            .ok_or(DocError::NotFound)?;
        let (backend, blob) = if file.is_curated() {
            (
                hub.curated_docs.as_deref().ok_or(DocError::Unavailable)?,
                file.curated_blob(),
            )
        } else {
            let upload = current(&hub, org, &file.id)?;
            if upload.file.sha256 != file.sha256 {
                return Err(DocError::NotFound);
            }
            (blobs(&hub)?, upload.blob(org))
        };
        if backend.committed_size(&blob)? != Some(file.size) {
            return Err(DocError::NotFound);
        }
        preview_body(&file, backend.open(&blob)?)
    })
    .await
    .unwrap_or(Err(DocError::Unavailable));
    match result {
        Ok((content_type, body)) => {
            let mut response = (
                [
                    (CONTENT_TYPE, content_type),
                    (CONTENT_DISPOSITION, "inline"),
                    (CACHE_CONTROL, "private, no-store"),
                    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                body,
            )
                .into_response();
            // An opaque origin without scripts: an uploaded page cannot reach the Hub or the admin's session.
            let csp = if content_type.starts_with("application/pdf") {
                "default-src 'none'; object-src 'self'; plugin-types application/pdf; sandbox allow-downloads"
            } else {
                "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'"
            };
            response.headers_mut().insert(
                "content-security-policy",
                csp.parse().expect("static header"),
            );
            response
        }
        Err(error) => {
            let (status, text) = match error {
                DocError::NotFound => (StatusCode::NOT_FOUND, "The file was not found."),
                DocError::Bad(text) => (StatusCode::UNPROCESSABLE_ENTITY, text),
                _ => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The preview is unavailable.",
                ),
            };
            (
                status,
                [
                    (CONTENT_TYPE, "text/plain; charset=utf-8"),
                    (CACHE_CONTROL, "private, no-store"),
                    (X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                text,
            )
                .into_response()
        }
    }
}

const PREVIEW_BYTES: u64 = 8 * 1024 * 1024;
const PREVIEW_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const NO_PREVIEW: DocError = DocError::Bad("This file cannot be previewed. Download it instead.");

fn preview_body(
    file: &DocFile,
    reader: Box<dyn Read + Send>,
) -> Result<(&'static str, Vec<u8>), DocError> {
    let mut body = Vec::new();
    let (content_type, limit) = match file.kind {
        DocKind::Html => ("text/html; charset=utf-8", PREVIEW_BYTES),
        DocKind::Pdf => ("application/pdf", PREVIEW_BYTES),
        DocKind::Text if file.filename.to_ascii_lowercase().ends_with(".md") => {
            if file.size > PREVIEW_BYTES {
                return Err(DocError::Bad(
                    "This file is too large to preview. Download it instead.",
                ));
            }
            reader
                .take(PREVIEW_BYTES)
                .read_to_end(&mut body)
                .map_err(|_| DocError::Unavailable)?;
            let page = doc_file::markdown_page(&file.name, &String::from_utf8_lossy(&body));
            return Ok(("text/html; charset=utf-8", page.into_bytes()));
        }
        DocKind::Text => ("text/plain; charset=utf-8", PREVIEW_BYTES),
        DocKind::TarZst => {
            let decoder =
                zstd::stream::read::Decoder::new(reader.take(file.size)).map_err(|_| NO_PREVIEW)?;
            return start_page(decoder.take(PREVIEW_ARCHIVE_BYTES))
                .map(|page| ("text/html; charset=utf-8", page));
        }
    };
    if file.size > limit {
        return Err(DocError::Bad(
            "This file is too large to preview. Download it instead.",
        ));
    }
    reader
        .take(limit)
        .read_to_end(&mut body)
        .map_err(|_| DocError::Unavailable)?;
    Ok((content_type, body))
}

/// The package's `index.html`, at the top or one folder down, read from a tar stream.
fn start_page(mut tar: impl Read) -> Result<Vec<u8>, DocError> {
    let mut header = [0u8; 512];
    loop {
        if tar.read_exact(&mut header).is_err() || header.iter().all(|byte| *byte == 0) {
            return Err(NO_PREVIEW);
        }
        let text = |range: std::ops::Range<usize>| {
            let field = &header[range];
            let end = field
                .iter()
                .position(|b| *b == 0 || *b == b' ')
                .unwrap_or(field.len());
            std::str::from_utf8(&field[..end]).unwrap_or("").to_owned()
        };
        // Base-256 sizes (huge files) fail to parse and end the search.
        let size = u64::from_str_radix(&text(124..136), 8).map_err(|_| NO_PREVIEW)?;
        let name = text(0..100);
        let name = name.strip_prefix("./").unwrap_or(&name);
        let wanted = matches!(header[156], b'0' | 0)
            && (name == "index.html"
                || name
                    .strip_suffix("/index.html")
                    .is_some_and(|dir| !dir.is_empty() && !dir.contains('/')));
        if wanted {
            if size > PREVIEW_BYTES {
                return Err(NO_PREVIEW);
            }
            let mut page = Vec::new();
            (&mut tar)
                .take(size)
                .read_to_end(&mut page)
                .map_err(|_| NO_PREVIEW)?;
            return Ok(page);
        }
        let padded = size.div_ceil(512) * 512;
        if io::copy(&mut (&mut tar).take(padded), &mut io::sink()).map_err(|_| NO_PREVIEW)?
            != padded
        {
            return Err(NO_PREVIEW);
        }
    }
}

fn deliver(hub: &Hub, org: &str, file: &DocFile) -> Result<Response, DocError> {
    let (backend, blob) = if file.is_curated() {
        let blob = file.curated_blob();
        if let Some(download) = &hub.download {
            let disposition = format!("attachment; filename*=UTF-8''{}", encode(&file.filename));
            return Ok(super::downloads::redirect_to(download.attachment(
                &blob,
                &disposition,
                (hub.clock)(),
            )));
        }
        (
            hub.curated_docs.as_deref().ok_or(DocError::Unavailable)?,
            blob,
        )
    } else {
        // The chosen id cannot address an upload outside the authorized partition.
        let upload = current(hub, org, &file.id)?;
        if upload.file.sha256 != file.sha256 {
            return Err(DocError::NotFound);
        }
        (blobs(hub)?, upload.blob(org))
    };
    send_attachment(backend, &blob, file, (hub.clock)())
}

fn send_attachment(
    backend: &dyn Blobs,
    blob: &str,
    file: &DocFile,
    now: time::OffsetDateTime,
) -> Result<Response, DocError> {
    if backend.committed_size(blob)? != Some(file.size) {
        return Err(DocError::NotFound);
    }
    let disposition = format!("attachment; filename*=UTF-8''{}", encode(&file.filename));
    // Azure's separate origin forces attachment/octet-stream, including for large HTML files.
    if let Some(url) = backend.attachment_link(blob, &disposition, now)? {
        return Ok(super::downloads::redirect_to(Ok(url)));
    }
    let size = file.size;
    let mut reader = backend.open(blob)?.take(size);
    let body = streamed(move |out| {
        if io::copy(&mut reader, out)? != size {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        Ok(())
    });
    Ok((
        [
            (CONTENT_TYPE, "application/octet-stream".to_owned()),
            (CONTENT_DISPOSITION, disposition),
            (CONTENT_LENGTH, size.to_string()),
            (CACHE_CONTROL, "private, no-store".to_owned()),
            (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AzureBlobs, BlobError, Download};
    use std::collections::HashMap;
    use time::OffsetDateTime;

    struct LargeAttachment(AzureBlobs);

    impl Blobs for LargeAttachment {
        fn upload_storage_available(&self) -> bool {
            unreachable!("download only")
        }

        fn put_block(&self, _: &str, _: &str, _: &[u8]) -> Result<(), BlobError> {
            unreachable!("download only")
        }

        fn commit(&self, _: &str, _: &[String], _: &str) -> Result<(), BlobError> {
            unreachable!("download only")
        }

        fn delete(&self, _: &str) -> Result<(), BlobError> {
            unreachable!("download only")
        }

        fn open(&self, _: &str) -> Result<Box<dyn Read + Send>, BlobError> {
            panic!("a large HTML file must stay on the separate storage origin");
        }

        fn staged_blocks(&self, _: &str) -> Result<HashMap<String, u64>, BlobError> {
            unreachable!("download only")
        }

        fn committed_size(&self, _: &str) -> Result<Option<u64>, BlobError> {
            Ok(Some(MAX_DOCS_ARCHIVE_BYTES))
        }

        fn attachment_link(
            &self,
            blob: &str,
            name: &str,
            now: OffsetDateTime,
        ) -> Result<Option<String>, BlobError> {
            self.0.attachment_link(blob, name, now)
        }
    }

    fn tar_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in entries {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
            header[156] = b'0';
            out.extend_from_slice(&header);
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(512) * 512, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    #[test]
    fn a_package_previews_its_start_page_or_says_it_cannot() {
        let page = tar_of(&[
            ("guide/a.css", b"x"),
            ("./guide/index.html", b"<h1>hi</h1>"),
        ]);
        assert_eq!(start_page(page.as_slice()).unwrap(), b"<h1>hi</h1>");
        for hostile in [
            tar_of(&[("a/b/index.html", b"deep"), ("notindex.html", b"no")]),
            tar_of(&[]),
            b"not a tar".to_vec(),
        ] {
            assert!(matches!(
                start_page(hostile.as_slice()),
                Err(DocError::Bad(_))
            ));
        }
    }

    #[test]
    fn html_pdf_and_text_preview_with_their_own_type_and_a_size_cap() {
        let file = |kind, size| DocFile {
            id: "f".into(),
            name: "f".into(),
            filename: "f".into(),
            kind,
            size,
            sha256: String::new(),
            languages: Vec::new(),
            version: None,
            license: None,
            attribution: None,
            description: None,
        };
        let open = || Box::new(io::Cursor::new(b"body".to_vec())) as Box<dyn Read + Send>;
        let (kind, body) = preview_body(&file(DocKind::Pdf, 4), open()).unwrap();
        assert_eq!((kind, body.as_slice()), ("application/pdf", &b"body"[..]));
        assert!(preview_body(&file(DocKind::Html, PREVIEW_BYTES + 1), open()).is_err());
        let zst = zstd::stream::encode_all(tar_of(&[("index.html", b"ok")]).as_slice(), 1).unwrap();
        let reader = Box::new(io::Cursor::new(zst.clone())) as Box<dyn Read + Send>;
        let (_, page) = preview_body(&file(DocKind::TarZst, zst.len() as u64), reader).unwrap();
        assert_eq!(page, b"ok");
    }

    #[test]
    fn large_html_uses_the_signed_attachment_without_streaming_through_the_hub() {
        let backend = LargeAttachment(AzureBlobs::new(
            Download::new("ckdlabc12", "recordings", "a2V5LWZvci10ZXN0cw==").expect("fixture key"),
        ));
        let file = DocFile {
            id: "fixture".into(),
            filename: "handout.html".into(),
            name: "handout.html".into(),
            kind: DocKind::Html,
            size: MAX_DOCS_ARCHIVE_BYTES,
            sha256: ck_crypto::sha256_hex(b"fixture"),
            languages: Vec::new(),
            version: None,
            license: None,
            attribution: None,
            description: None,
        };
        let response = send_attachment(
            &backend,
            "docs/org/fixture/1",
            &file,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("attachment");
        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response.headers()[axum::http::header::LOCATION]
            .to_str()
            .expect("signed location");
        assert!(
            location.starts_with(
                "https://ckdlabc12.blob.core.windows.net/recordings/docs/org/fixture/1?"
            )
        );
        assert!(location.contains("&rsct=application%2Foctet-stream"));
        assert!(location.contains("&rscd=attachment%3B%20filename%2A%3DUTF-8%27%27handout.html"));
        assert!(location.contains("&rscc=private%2C%20no-store"));
    }

    #[tokio::test]
    async fn a_slow_check_runs_once_and_keeps_its_refusal_for_the_next_request() {
        let key = || ("org".to_owned(), "file".to_owned());
        let slow = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Err(DocError::Type)
        };
        let short = Duration::from_millis(10);
        assert_eq!(
            checked(key(), short, slow).await.status(),
            StatusCode::ACCEPTED
        );
        let again = async { panic!("a running check must not start twice") };
        assert_eq!(
            checked(key(), short, again).await.status(),
            StatusCode::ACCEPTED
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        let unused = async { panic!("the kept refusal answers without a check") };
        assert_eq!(
            checked(key(), short, unused).await.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        let fresh = async { Ok(StatusCode::OK.into_response()) };
        assert_eq!(
            checked(key(), Duration::from_secs(5), fresh).await.status(),
            StatusCode::OK
        );
    }
}
