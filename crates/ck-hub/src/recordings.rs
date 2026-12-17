//! Recordings a stick uploads: screen video segments and snapshots. The stick sends a file in
//! numbered chunks; the Hub writes them to a private blob container and keeps a row that says how
//! far an upload got, so it can resume. The bytes are opaque: the Hub never reads, decodes or runs
//! them. See `docs/superpowers/specs/2026-11-18-recordings-design.md`.

use crate::lock::Locked;
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ck_protocol::{Action, EventKind, StickId, screenshot_file};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::account_watch::flagged_recordings;
use crate::download::{Download, encode};
use crate::hub::Hub;
use crate::key_vault::KeyWrapping;
use crate::org_data::{organization_identity, read_media, valid_age_media_header};
use crate::store::{Store, StoreError};

/// The size of every chunk but the last of a file.
pub const CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// The biggest file the Hub takes.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Uploads of one stick that are started and not complete.
pub const MAX_OPEN_PER_STICK: usize = 3;

/// All the recordings of one stick together.
pub const MAX_STICK_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Chunks one stick may send in a minute. Heartbeats and events have a budget of their own.
pub const MAX_CHUNKS_PER_MINUTE: u32 = 600;

/// Concurrent chunk uploads one stick may hold in flight before acquiring a global slot.
pub const MAX_IN_FLIGHT_CHUNKS_PER_STICK: usize = 2;

/// How long a complete recording is kept when the Hub is not told otherwise.
pub const DEFAULT_RETENTION_DAYS: i64 = 30;

/// The longest retention a Hub may be set to.
pub const MAX_RETENTION_DAYS: i64 = 365;

/// An upload that was started and never completed is removed after this long.
pub const ABANDONED_DAYS: i64 = 3;

/// Recordings listed for one stick.
pub const LIST_LIMIT: u32 = 500;

/// The largest picture a stick may upload. A screen picture is a few hundred kilobytes; the limit
/// keeps a stick from filling the storage with a file that only claims to be one.
pub const MAX_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;

/// The largest evidence log a stick may upload. A view reads the whole log into memory.
pub const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

/// Prefix for an in-progress replacement of a completed evidence log. Valid client file names
/// never start with a dot, so this lock name cannot collide with a real file or be requested directly.
const STAGED_LOG_PREFIX: &str = ".next.";

fn staged_log_name(file: &str) -> String {
    format!("{STAGED_LOG_PREFIX}{file}")
}

/// The first bytes of every JPEG file.
const JPEG_START: [u8; 3] = [0xFF, 0xD8, 0xFF];

/// What a recording is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A segment of screen video (`.mkv`).
    Video,
    /// One picture of the screen (`.jpg`).
    Snapshot,
    /// One boot's evidence log (W6): base64 lines of `age` blobs for the organization.
    Log,
}

impl Kind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Snapshot => "snapshot",
            Self::Log => "log",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "video" => Some(Self::Video),
            "snapshot" => Some(Self::Snapshot),
            "log" => Some(Self::Log),
            _ => None,
        }
    }

    /// The type the file is always served as, whatever the stick said.
    #[must_use]
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Video => "video/x-matroska",
            Self::Snapshot => "image/jpeg",
            Self::Log => "text/plain",
        }
    }
}

/// A recording as kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    pub id: String,
    pub stick_id: String,
    /// The stick's own name for the file.
    pub file: String,
    pub kind: Kind,
    pub size: u64,
    pub sha256: String,
    pub started_at: Option<OffsetDateTime>,
    pub duration_s: Option<u64>,
    /// How many chunks the blob store has accepted.
    pub next_chunk: u32,
    pub created_at: OffsetDateTime,
    pub completed_at: Option<OffsetDateTime>,
    pub expires_at: Option<OffsetDateTime>,
}

impl Recording {
    /// How many chunks the whole file is cut into.
    #[must_use]
    pub fn chunk_count(&self) -> u32 {
        u32::try_from(self.size.div_ceil(CHUNK_BYTES as u64)).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.completed_at.is_some()
    }

    /// Where the bytes are kept, inside the recordings container.
    #[must_use]
    pub fn blob(&self, organization: &str) -> String {
        format!("{organization}/{}/{}", self.stick_id, self.id)
    }
}

/// What an organizer sees of a recording.
#[derive(Debug, Clone, Serialize)]
pub struct RecordingView {
    pub id: String,
    /// A picture taken at a firewall alert.
    pub flagged: bool,
    pub file: String,
    pub kind: Kind,
    pub size: u64,
    pub sha256: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub started_at: Option<OffsetDateTime>,
    pub duration_s: Option<u64>,
    pub complete: bool,
    /// Chunks received so far, for an upload still going.
    pub chunks_received: u32,
    pub chunks_total: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub completed_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

impl From<&Recording> for RecordingView {
    fn from(r: &Recording) -> Self {
        Self {
            id: r.id.clone(),
            flagged: false,
            file: r.file.clone(),
            kind: r.kind,
            size: r.size,
            sha256: r.sha256.clone(),
            started_at: r.started_at,
            duration_s: r.duration_s,
            complete: r.is_complete(),
            chunks_received: r.next_chunk,
            chunks_total: r.chunk_count(),
            created_at: r.created_at,
            completed_at: r.completed_at,
            expires_at: r.expires_at,
        }
    }
}

/// What a stick gets back from the upload calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadStatus {
    pub id: String,
    pub chunk_size: usize,
    pub next_chunk: u32,
    pub complete: bool,
}

impl UploadStatus {
    fn of(r: &Recording) -> Self {
        Self {
            id: r.id.clone(),
            chunk_size: CHUNK_BYTES,
            next_chunk: r.next_chunk,
            complete: r.is_complete(),
        }
    }
}

/// The body of the call that starts an upload.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRequest {
    file: String,
    kind: String,
    size: u64,
    sha256: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    started_at: Option<OffsetDateTime>,
    #[serde(default)]
    duration_s: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordingError {
    /// Uploads are not set up on this Hub, or there is no such recording.
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    BadRequest(&'static str),
    #[error("unknown stick or bad signature")]
    Unauthorized,
    /// The upload was signed by a retired copy of the stick's credential.
    #[error("rotated")]
    Rotated,
    /// Out of order or incomplete; the stick resumes at `next_chunk`.
    #[error("{message}")]
    Conflict {
        message: &'static str,
        next_chunk: u32,
    },
    #[error("too much data")]
    TooBig,
    #[error("too many requests")]
    TooMany,
    #[error("the storage cannot be reached right now")]
    Unavailable,
}

impl From<BlobError> for RecordingError {
    fn from(_: BlobError) -> Self {
        Self::Unavailable
    }
}

impl From<StoreError> for RecordingError {
    fn from(error: StoreError) -> Self {
        tracing::error!("{error}");
        Self::Unavailable
    }
}

/// Why the blob store did not do what was asked.
#[derive(Debug, thiserror::Error)]
#[error("the blob store failed")]
pub struct BlobError;

/// Where the bytes of recordings are kept. Every method blocks, so callers run on a blocking thread.
pub trait Blobs: Send + Sync {
    /// Checks whether the configured recording storage can be reached.
    fn upload_storage_available(&self) -> bool;

    /// Stores one block of `blob`. The same block id again replaces the block.
    ///
    /// # Errors
    /// [`BlobError`] when the store did not take it.
    fn put_block(&self, blob: &str, block_id: &str, bytes: &[u8]) -> Result<(), BlobError>;

    /// Makes `blob` out of the blocks, in this order.
    ///
    /// # Errors
    /// [`BlobError`] when the store did not take it.
    fn commit(&self, blob: &str, block_ids: &[String], content_type: &str)
    -> Result<(), BlobError>;

    /// Removes `blob` and its blocks. A blob that is already gone is not an error.
    ///
    /// # Errors
    /// [`BlobError`] when the store did not do it.
    fn delete(&self, blob: &str) -> Result<(), BlobError>;

    /// The bytes of `blob`, read as they are sent on: the Hub serves recordings itself, so no
    /// storage address ever reaches a browser.
    ///
    /// # Errors
    /// [`BlobError`] when the store has no such blob or cannot be reached.
    fn open(&self, blob: &str) -> Result<Box<dyn Read + Send>, BlobError>;

    /// A signed attachment handoff, when this storage can keep a long download off the Hub.
    fn attachment_link(
        &self,
        _: &str,
        _: &str,
        _: OffsetDateTime,
    ) -> Result<Option<String>, BlobError> {
        Ok(None)
    }

    /// Uncommitted block sizes currently staged for `blob`, keyed by block id.
    ///
    /// # Errors
    /// [`BlobError`] when the staged blocks cannot be read.
    fn staged_blocks(&self, blob: &str) -> Result<HashMap<String, u64>, BlobError>;

    /// The size of the committed `blob`, or `None` when nothing is committed under that name.
    ///
    /// # Errors
    /// [`BlobError`] when the size cannot be read.
    fn committed_size(&self, blob: &str) -> Result<Option<u64>, BlobError>;
}

/// The id of block `index`: all ids of a blob must have the same length.
#[must_use]
pub fn block_id(index: u32) -> String {
    STANDARD.encode(format!("{index:08}"))
}

/// Azure blob storage, reached with short-lived links that carry only the permission needed.
pub struct AzureBlobs {
    download: Download,
    agent: ureq::Agent,
}

/// The storage REST version the links are signed for; sent with every call.
use crate::delegation::STORAGE_VERSION;

/// A link for one call lives this long: enough for a slow 4 MiB chunk.
const CALL_LINK_MINUTES: i64 = 10;

impl AzureBlobs {
    /// `download` names the recordings container.
    #[must_use]
    pub fn new(download: Download) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(StdDuration::from_secs(120)))
            .http_status_as_error(false)
            .build()
            .into();
        Self { download, agent }
    }

    fn call_link(&self, blob: &str, permissions: &str) -> Result<String, BlobError> {
        self.download
            .sas(
                blob,
                permissions,
                Duration::minutes(CALL_LINK_MINUTES),
                None,
                OffsetDateTime::now_utc(),
            )
            .map_err(|_| BlobError)
    }
}

impl Blobs for AzureBlobs {
    fn upload_storage_available(&self) -> bool {
        let Ok(link) = self.call_link(".keeper-status-probe", "r") else {
            return false;
        };
        self.agent
            .head(&link)
            .config()
            .timeout_global(Some(StdDuration::from_millis(1500)))
            .max_redirects(0)
            .build()
            .header("x-ms-version", STORAGE_VERSION)
            .call()
            .is_ok_and(|response| {
                let error = response
                    .headers()
                    .get("x-ms-error-code")
                    .and_then(|code| code.to_str().ok());
                upload_probe_succeeded(response.status().as_u16(), error)
            })
    }

    fn put_block(&self, blob: &str, block_id: &str, bytes: &[u8]) -> Result<(), BlobError> {
        // The link carries a signature, so it is never logged or put in an error.
        let link = format!(
            "{}&comp=block&blockid={}",
            self.call_link(blob, "cw")?,
            encode(block_id)
        );
        let response = self
            .agent
            .put(&link)
            .header("x-ms-version", STORAGE_VERSION)
            .send(bytes)
            .map_err(|_| BlobError)?;
        response
            .status()
            .is_success()
            .then_some(())
            .ok_or(BlobError)
    }

    fn commit(
        &self,
        blob: &str,
        block_ids: &[String],
        content_type: &str,
    ) -> Result<(), BlobError> {
        let mut body = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList>");
        for id in block_ids {
            body.push_str("<Latest>");
            body.push_str(id);
            body.push_str("</Latest>");
        }
        body.push_str("</BlockList>");
        let link = format!("{}&comp=blocklist", self.call_link(blob, "cw")?);
        let response = self
            .agent
            .put(&link)
            .header("x-ms-version", STORAGE_VERSION)
            .header("x-ms-blob-content-type", content_type)
            .send(body.as_bytes())
            .map_err(|_| BlobError)?;
        response
            .status()
            .is_success()
            .then_some(())
            .ok_or(BlobError)
    }

    fn delete(&self, blob: &str) -> Result<(), BlobError> {
        let link = self.call_link(blob, "d")?;
        let response = self
            .agent
            .delete(&link)
            .header("x-ms-version", STORAGE_VERSION)
            .call()
            .map_err(|_| BlobError)?;
        let status = response.status();
        if status.as_u16() == 404 {
            // Nothing committed: uncommitted blocks would stay for 7 days. An empty block list
            // makes them go; the empty blob is then deleted. Gone for good is what clean-up wants.
            self.commit(blob, &[], "application/octet-stream")?;
            let link = self.call_link(blob, "d")?;
            let response = self
                .agent
                .delete(&link)
                .header("x-ms-version", STORAGE_VERSION)
                .call()
                .map_err(|_| BlobError)?;
            return (response.status().is_success() || response.status().as_u16() == 404)
                .then_some(())
                .ok_or(BlobError);
        }
        status.is_success().then_some(()).ok_or(BlobError)
    }

    fn open(&self, blob: &str) -> Result<Box<dyn Read + Send>, BlobError> {
        let link = self.call_link(blob, "r")?;
        let response = self
            .agent
            .get(&link)
            .header("x-ms-version", STORAGE_VERSION)
            .call()
            .map_err(|_| BlobError)?;
        if !response.status().is_success() {
            return Err(BlobError);
        }
        Ok(Box::new(response.into_body().into_reader()))
    }

    fn attachment_link(
        &self,
        blob: &str,
        disposition: &str,
        now: OffsetDateTime,
    ) -> Result<Option<String>, BlobError> {
        self.download
            .attachment(blob, disposition, now)
            .map(Some)
            .map_err(|_| BlobError)
    }

    fn staged_blocks(&self, blob: &str) -> Result<HashMap<String, u64>, BlobError> {
        let link = format!(
            "{}&comp=blocklist&blocklisttype=uncommitted",
            self.call_link(blob, "r")?
        );
        let response = self
            .agent
            .get(&link)
            .header("x-ms-version", STORAGE_VERSION)
            .call()
            .map_err(|_| BlobError)?;
        let status = response.status();
        if status.as_u16() == 404 {
            return Ok(HashMap::new());
        }
        if !status.is_success() {
            return Err(BlobError);
        }
        let body = response
            .into_body()
            .read_to_string()
            .map_err(|_| BlobError)?;
        parse_uncommitted_blocks(&body)
    }

    fn committed_size(&self, blob: &str) -> Result<Option<u64>, BlobError> {
        let link = self.call_link(blob, "r")?;
        let response = self
            .agent
            .head(&link)
            .header("x-ms-version", STORAGE_VERSION)
            .call()
            .map_err(|_| BlobError)?;
        let status = response.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(BlobError);
        }
        response
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.parse::<u64>().ok())
            .map(Some)
            .ok_or(BlobError)
    }
}

fn upload_probe_succeeded(status: u16, error: Option<&str>) -> bool {
    // Azure uses 404 for both the harmless missing probe blob and a missing container.
    (200..300).contains(&status) || status == 404 && error == Some("BlobNotFound")
}

fn tag_value<'a>(text: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    let end = rest.find(&close)?;
    Some((rest[..end].trim(), &rest[end + close.len()..]))
}

/// Reads Azure's block list. The answer comes from outside, so anything that is not a whole,
/// unambiguous list is an error: a half list read as an empty one would hide missing chunks.
fn parse_uncommitted_blocks(xml: &str) -> Result<HashMap<String, u64>, BlobError> {
    let mut blocks = HashMap::new();
    let Some((section, _)) = tag_value(xml, "UncommittedBlocks") else {
        // Only an empty section that closes itself is an empty list; an open one that never closes is cut off.
        let self_closed =
            xml.contains("<UncommittedBlocks/>") || xml.contains("<UncommittedBlocks />");
        return if xml.contains("<BlockList") && self_closed && !xml.contains("<UncommittedBlocks>")
        {
            Ok(blocks)
        } else {
            Err(BlobError)
        };
    };
    let mut cursor = section;
    while let Some((block_xml, rest)) = tag_value(cursor, "Block") {
        let (name, after_name) = tag_value(block_xml, "Name").ok_or(BlobError)?;
        let (size_text, after_size) = tag_value(block_xml, "Size").ok_or(BlobError)?;
        // A second Name or Size would let two readers of the same text disagree.
        if after_name.contains("<Name>") || after_size.contains("<Size>") {
            return Err(BlobError);
        }
        let size = size_text.parse::<u64>().map_err(|_| BlobError)?;
        if blocks.insert(name.to_owned(), size).is_some() {
            return Err(BlobError);
        }
        cursor = rest;
    }
    // A Block that opened and never closed is left in the text.
    if cursor.contains("<Block>") {
        return Err(BlobError);
    }
    Ok(blocks)
}

/// Keeps blobs in memory, for tests and for a Hub with no storage account.
#[derive(Default)]
pub struct MemoryBlobs {
    staged: Mutex<HashMap<(String, String), Vec<u8>>>,
    committed: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryBlobs {
    /// The bytes of a committed blob.
    #[must_use]
    pub fn get(&self, blob: &str) -> Option<Vec<u8>> {
        self.committed.locked().get(blob).cloned()
    }

    /// The names of all committed blobs, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.committed.locked().keys().cloned().collect();
        names.sort();
        names
    }
}

impl Blobs for MemoryBlobs {
    fn upload_storage_available(&self) -> bool {
        true
    }

    fn put_block(&self, blob: &str, block_id: &str, bytes: &[u8]) -> Result<(), BlobError> {
        self.staged
            .locked()
            .insert((blob.to_owned(), block_id.to_owned()), bytes.to_vec());
        Ok(())
    }

    fn commit(
        &self,
        blob: &str,
        block_ids: &[String],
        _content_type: &str,
    ) -> Result<(), BlobError> {
        let mut staged = self.staged.locked();
        let mut whole = Vec::new();
        for id in block_ids {
            let part = staged
                .get(&(blob.to_owned(), id.clone()))
                .ok_or(BlobError)?;
            whole.extend_from_slice(part);
        }
        staged.retain(|(name, _), _| name != blob);
        self.committed.locked().insert(blob.to_owned(), whole);
        Ok(())
    }

    fn delete(&self, blob: &str) -> Result<(), BlobError> {
        self.staged.locked().retain(|(name, _), _| name != blob);
        self.committed.locked().remove(blob);
        Ok(())
    }

    fn open(&self, blob: &str) -> Result<Box<dyn Read + Send>, BlobError> {
        let bytes = self.get(blob).ok_or(BlobError)?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    fn staged_blocks(&self, blob: &str) -> Result<HashMap<String, u64>, BlobError> {
        Ok(self
            .staged
            .locked()
            .iter()
            .filter(|((name, _), _)| name == blob)
            .map(|((_, id), bytes)| (id.clone(), bytes.len() as u64))
            .collect())
    }

    fn committed_size(&self, blob: &str) -> Result<Option<u64>, BlobError> {
        Ok(self.committed.locked().get(blob).map(|b| b.len() as u64))
    }
}

enum EvidenceRecord {
    Done(UploadStatus),
    Open(Recording),
    /// A staged replacement row and the completed row it will atomically swap with on commit.
    Replace {
        staged: Recording,
        old: Recording,
    },
}

/// What an evidence file is, once its name, hash, size and (for a picture) encryption are right.
fn evidence_kind(file: &str, sha256: &str, bytes: &[u8]) -> Result<Kind, RecordingError> {
    let (kind, limit) = match file.rsplit_once('.') {
        Some((_, "log")) => (Kind::Log, MAX_LOG_BYTES),
        Some((_, "jpg")) => (Kind::Snapshot, MAX_SNAPSHOT_BYTES),
        _ => return Err(RecordingError::BadRequest("the file is a .log or a .jpg")),
    };
    // The name becomes a blob path and a lock key: anything but a plain file name could escape the stick's folder.
    if !valid_file_name(file) {
        return Err(RecordingError::BadRequest("the file name is not valid"));
    }
    // The hash is how a retry is told from a different file under the same name.
    if !valid_sha256(sha256) || ck_crypto::sha256_hex(bytes) != sha256 {
        return Err(RecordingError::BadRequest(
            "the file does not match its sha256",
        ));
    }
    // An empty file is a failed write on the stick, not evidence.
    if bytes.is_empty() {
        return Err(RecordingError::BadRequest("the file is empty"));
    }
    // The size limit keeps one upload from filling the organization's storage.
    if bytes.len() as u64 > limit {
        return Err(RecordingError::TooBig);
    }
    // Pictures on a stick are ciphertext; a plain file here is not one of ours.
    if kind == Kind::Snapshot && !valid_age_media_header(bytes) {
        return Err(RecordingError::BadRequest("the picture is not encrypted"));
    }
    Ok(kind)
}

fn valid_file_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn valid_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A recording id: 32 hex digits from a fresh random secret.
fn new_recording_id() -> String {
    let secret = ck_crypto::generate_stick_token();
    ck_crypto::sha256_hex(secret.expose().as_bytes())[..32].to_owned()
}

/// The text a stick signs for a call that has no JSON body.
fn signed_text(call: &str, parts: &[&str]) -> String {
    let mut text = format!("ck-recording-{call}");
    for part in parts {
        text.push('\n');
        text.push_str(part);
    }
    text
}

#[derive(Clone, Copy)]
pub(crate) struct UploadAuth<'a> {
    pub(crate) stick: Option<&'a str>,
    pub(crate) signature: Option<&'a str>,
    pub(crate) session: &'a crate::stick_sessions::SessionHeaders,
}

/// Holds one in-flight chunk upload slot for a stick until the request finishes or is dropped.
pub struct ChunkSlot {
    hub: Arc<Hub>,
    stick: StickId,
}

impl Drop for ChunkSlot {
    fn drop(&mut self) {
        let mut active = self.hub.in_flight_chunks.locked();
        if let Some(count) = active.get_mut(&self.stick) {
            if *count <= 1 {
                active.remove(&self.stick);
            } else {
                *count -= 1;
            }
        }
    }
}

impl Hub {
    /// Lets sticks upload recordings, stored in `blobs`. Complete recordings are kept for
    /// `retention_days` (1 to a year).
    #[must_use]
    pub fn with_recordings(mut self, blobs: Arc<dyn Blobs>, retention_days: i64) -> Self {
        self.recordings = Some((blobs, retention_days.clamp(1, MAX_RETENTION_DAYS)));
        self
    }

    fn record_blob_error(&self, _: &BlobError) {
        self.metrics.count(crate::metrics::Metric::BlobErrors);
    }

    fn blobs(&self) -> Result<(&Arc<dyn Blobs>, i64), RecordingError> {
        self.recordings
            .as_ref()
            .map(|(blobs, days)| (blobs, *days))
            .ok_or(RecordingError::NotFound)
    }

    /// The stick that signed `signed`, and its organization.
    fn stick_for_upload(
        &self,
        auth: &UploadAuth<'_>,
        signed: &[u8],
        domain: &[u8],
    ) -> Result<(String, StickId), RecordingError> {
        self.authenticate_message(
            crate::stick_sessions::SignedMessage {
                stick: auth.stick,
                signature: auth.signature,
                body: signed,
                session: auth.session,
                domain,
                boot: None,
                announces_session: false,
                queued: false,
            },
            (self.clock)(),
            Duration::hours(24),
        )
        .map(|proof| (proof.organization, proof.id))
        .map_err(|error| match error {
            crate::hub::Rejection::Unavailable => RecordingError::Unavailable,
            crate::hub::Rejection::Conflict(_) => RecordingError::Rotated,
            _ => RecordingError::Unauthorized,
        })
    }

    /// A chunk counts against the stick's own minute, not the one heartbeats and events share.
    fn chunk_rate_limit(&self, id: &StickId) -> Result<(), RecordingError> {
        self.rate_limiter("chunk", MAX_CHUNKS_PER_MINUTE, 60).check(
            id.as_str(),
            (self.clock)(),
            RecordingError::TooMany,
        )
    }

    /// The recording of this stick, or a plain not-found: a stick cannot tell another's recording
    /// from none.
    fn own_recording(
        &self,
        organization: &str,
        stick: &StickId,
        id: &str,
    ) -> Result<Recording, RecordingError> {
        match self.store.recording(organization, id)? {
            Some(r) if r.stick_id == stick.to_string() => Ok(r),
            _ => Err(RecordingError::NotFound),
        }
    }

    fn read_blob_bytes(&self, blob: &str, limit: u64) -> Result<Vec<u8>, RecordingError> {
        let (blobs, _) = self.blobs()?;
        let mut bytes = Vec::new();
        blobs
            .open(blob)
            .inspect_err(|error| self.record_blob_error(error))?
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| RecordingError::Unavailable)?;
        Ok(bytes)
    }

    fn discard_recording(&self, organization: &str, recording: &Recording) {
        if let Ok((blobs, _)) = self.blobs() {
            let _ = blobs.delete(&recording.blob(organization));
        }
        let _ = self.store.delete_recording(organization, &recording.id);
    }

    /// Fails closed unless `new_bytes` is a strictly longer, byte-for-byte prefix-preserving
    /// extension of `old` whose entire hash chain decrypts and verifies with the organization's key.
    fn verify_log_replacement(
        &self,
        organization: &str,
        old: &Recording,
        new_bytes: &[u8],
    ) -> Result<(), RecordingError> {
        // Guard: prevent shrinking, rewriting history, or substituting another boot's log.
        if old.kind != Kind::Log || !old.is_complete() || new_bytes.len() as u64 <= old.size {
            return Err(RecordingError::Conflict {
                message: "this file name was already used for other content",
                next_chunk: old.next_chunk,
            });
        }
        let old_bytes = self.read_blob_bytes(&old.blob(organization), MAX_LOG_BYTES)?;
        if ck_crypto::sha256_hex(&old_bytes) != old.sha256
            || new_bytes.len() <= old_bytes.len()
            || !new_bytes.starts_with(&old_bytes)
        {
            return Err(RecordingError::Conflict {
                message: "this file name was already used for other content",
                next_chunk: old.next_chunk,
            });
        }
        // Guard: refuse to replace an accepted log with one that cannot be decrypted or breaks the hash chain.
        let identity = self
            .sessions
            .organization_identity(self.store.as_ref(), organization)
            .map_err(|_| RecordingError::Unavailable)?;
        let (_, problem) = crate::evidence_log::open_log(new_bytes, &identity, &[]);
        if problem.is_some() {
            return Err(RecordingError::Conflict {
                message: "the replacement evidence log failed verification",
                next_chunk: old.next_chunk,
            });
        }
        Ok(())
    }

    /// Starts an upload, or finds the one already started for this file of the stick.
    ///
    /// # Errors
    /// See [`RecordingError`].
    pub fn start_upload(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<UploadStatus, RecordingError> {
        self.start_upload_with(
            UploadAuth {
                stick: stick_header,
                signature,
                session: &crate::stick_sessions::SessionHeaders::default(),
            },
            body,
        )
    }

    #[allow(clippy::too_many_lines)] // Validates the upload request and resolves any existing or staged log row.
    pub(crate) fn start_upload_with(
        &self,
        auth: UploadAuth<'_>,
        body: &[u8],
    ) -> Result<UploadStatus, RecordingError> {
        self.blobs()?;
        let (organization, stick) =
            self.stick_for_upload(&auth, body, ck_protocol::UPLOAD_START_SIGNATURE_DOMAIN)?;
        self.chunk_rate_limit(&stick)?;
        let request: StartRequest = serde_json::from_slice(body)
            .map_err(|_| RecordingError::BadRequest("the request cannot be read"))?;
        let kind = Kind::parse(&request.kind).ok_or(RecordingError::BadRequest(
            "the kind is video, snapshot or log",
        ))?;
        if !valid_file_name(&request.file) {
            return Err(RecordingError::BadRequest("the file name is not valid"));
        }
        if !valid_sha256(&request.sha256) {
            return Err(RecordingError::BadRequest(
                "the sha256 is 64 lowercase hex digits",
            ));
        }
        if request.size == 0 {
            return Err(RecordingError::BadRequest("the file is empty"));
        }
        if request.size > MAX_FILE_BYTES
            || (kind == Kind::Snapshot && request.size > MAX_SNAPSHOT_BYTES)
            || (kind == Kind::Log && request.size > MAX_LOG_BYTES)
        {
            return Err(RecordingError::TooBig);
        }
        // A store cannot keep it; refused here, the stick is told once instead of getting a 503
        // and retrying for ever.
        if request
            .duration_s
            .is_some_and(|s| i64::try_from(s).is_err())
        {
            return Err(RecordingError::BadRequest("the duration is not valid"));
        }
        let existing = self.store.recordings_of(&organization, &stick, 10_000)?;
        let mut target_file = request.file.clone();
        let mut freed_open = 0usize;
        let mut freed_bytes = 0u64;
        if let Some(same) = existing.iter().find(|r| r.file == request.file) {
            if same.size == request.size && same.sha256 == request.sha256 {
                return Ok(UploadStatus::of(same));
            }
            // Guard: only evidence logs may be replaced with a strictly longer snapshot of the same boot.
            if kind != Kind::Log || same.kind != Kind::Log || request.size <= same.size {
                return Err(RecordingError::Conflict {
                    message: "this file name was already used for other content",
                    next_chunk: same.next_chunk,
                });
            }
            if same.is_complete() {
                // Stage beside the completed log so the accepted copy stays intact until verification passes.
                let staged = staged_log_name(&request.file);
                if let Some(pending) = existing.iter().find(|r| r.file == staged) {
                    if pending.size == request.size && pending.sha256 == request.sha256 {
                        return Ok(UploadStatus::of(pending));
                    }
                    if request.size <= pending.size {
                        return Err(RecordingError::Conflict {
                            message: "this file name was already used for other content",
                            next_chunk: pending.next_chunk,
                        });
                    }
                    self.discard_recording(&organization, pending);
                    if !pending.is_complete() {
                        freed_open += 1;
                    }
                    freed_bytes = freed_bytes.saturating_add(pending.size);
                }
                target_file = staged;
            } else {
                // An unfinished shorter log upload is superseded by the newer snapshot.
                self.discard_recording(&organization, same);
                freed_open += 1;
                freed_bytes = freed_bytes.saturating_add(same.size);
            }
        }
        let open = existing
            .iter()
            .filter(|r| !r.is_complete())
            .count()
            .saturating_sub(freed_open);
        if open >= MAX_OPEN_PER_STICK {
            return Err(RecordingError::TooMany);
        }
        let kept: u64 = existing
            .iter()
            .map(|r| r.size)
            .sum::<u64>()
            .saturating_sub(freed_bytes);
        if kept + request.size > MAX_STICK_BYTES {
            return Err(RecordingError::TooBig);
        }
        let recording = Recording {
            id: new_recording_id(),
            stick_id: stick.to_string(),
            file: target_file.clone(),
            kind,
            size: request.size,
            sha256: request.sha256.clone(),
            started_at: request.started_at,
            duration_s: request.duration_s,
            next_chunk: 0,
            created_at: (self.clock)(),
            completed_at: None,
            expires_at: None,
        };
        if self.store.add_recording(&organization, &recording)? {
            return Ok(UploadStatus::of(&recording));
        }
        // Two starts of the same file raced; the other one won and is the upload.
        self.store
            .recordings_of(&organization, &stick, 10_000)?
            .iter()
            .find(|r| r.file == target_file)
            .map(UploadStatus::of)
            .ok_or(RecordingError::Unavailable)
    }

    /// How far an upload got, so the stick can resume.
    ///
    /// # Errors
    /// See [`RecordingError`].
    pub fn upload_status(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        id: &str,
    ) -> Result<UploadStatus, RecordingError> {
        self.upload_status_with(
            UploadAuth {
                stick: stick_header,
                signature,
                session: &crate::stick_sessions::SessionHeaders::default(),
            },
            id,
        )
    }

    pub(crate) fn upload_status_with(
        &self,
        auth: UploadAuth<'_>,
        id: &str,
    ) -> Result<UploadStatus, RecordingError> {
        self.blobs()?;
        let text = signed_text("status", &[id]);
        let (organization, stick) = self.stick_for_upload(&auth, text.as_bytes(), b"")?;
        self.chunk_rate_limit(&stick)?;
        let recording = self.own_recording(&organization, &stick, id)?;
        Ok(UploadStatus::of(&recording))
    }

    /// Checks who sends chunk `index`, its rate limit, open upload ownership, chunk bounds, and the
    /// per-stick in-flight cap before a global chunk slot is acquired or the body is read.
    ///
    /// # Errors
    /// See [`RecordingError`].
    pub fn check_chunk_sender(
        self: &Arc<Self>,
        stick_header: Option<&str>,
        signature: Option<&str>,
        id: &str,
        index: u32,
        chunk_sha256: &str,
    ) -> Result<ChunkSlot, RecordingError> {
        self.check_chunk_sender_with(
            UploadAuth {
                stick: stick_header,
                signature,
                session: &crate::stick_sessions::SessionHeaders::default(),
            },
            id,
            index,
            chunk_sha256,
        )
    }

    pub(crate) fn check_chunk_sender_with(
        self: &Arc<Self>,
        auth: UploadAuth<'_>,
        id: &str,
        index: u32,
        chunk_sha256: &str,
    ) -> Result<ChunkSlot, RecordingError> {
        self.blobs()?;
        let text = signed_text("chunk", &[id, &index.to_string(), chunk_sha256]);
        let (organization, stick) = self.stick_for_upload(&auth, text.as_bytes(), b"")?;
        self.chunk_rate_limit(&stick)?;
        let recording = self.own_recording(&organization, &stick, id)?;
        // Completed uploads accept no further chunks; rejecting here keeps replays out of CHUNKS.
        if recording.is_complete() {
            return Err(RecordingError::Conflict {
                message: "this upload is already complete",
                next_chunk: recording.next_chunk,
            });
        }
        // Out-of-range chunk indices cannot belong to this upload, so refuse before reading body.
        if index >= recording.chunk_count() {
            return Err(RecordingError::BadRequest(
                "the chunk is not the size the file needs here",
            ));
        }
        // Cap in-flight chunk reads per stick so one stick cannot exhaust the global 8-slot pool.
        let mut active = self.in_flight_chunks.locked();
        let count = active.entry(stick.clone()).or_insert(0);
        if *count >= MAX_IN_FLIGHT_CHUNKS_PER_STICK {
            return Err(RecordingError::TooMany);
        }
        *count += 1;
        Ok(ChunkSlot {
            hub: Arc::clone(self),
            stick,
        })
    }

    /// Takes chunk `index` of a recording. A chunk the Hub already has is answered as accepted
    /// without being written again.
    ///
    /// # Errors
    /// See [`RecordingError`].
    pub fn put_chunk(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        id: &str,
        index: u32,
        chunk_sha256: &str,
        bytes: &[u8],
    ) -> Result<UploadStatus, RecordingError> {
        self.store_chunk(
            UploadAuth {
                stick: stick_header,
                signature,
                session: &crate::stick_sessions::SessionHeaders::default(),
            },
            id,
            index,
            chunk_sha256,
            bytes,
            true,
        )
    }

    pub(crate) fn put_checked_chunk(
        &self,
        auth: UploadAuth<'_>,
        id: &str,
        index: u32,
        chunk_sha256: &str,
        bytes: &[u8],
    ) -> Result<UploadStatus, RecordingError> {
        // The route already counted this request in check_chunk_sender; do not double-charge it.
        self.store_chunk(auth, id, index, chunk_sha256, bytes, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn store_chunk(
        &self,
        auth: UploadAuth<'_>,
        id: &str,
        index: u32,
        chunk_sha256: &str,
        bytes: &[u8],
        charge_limit: bool,
    ) -> Result<UploadStatus, RecordingError> {
        let (blobs, _) = self.blobs()?;
        let index_text = index.to_string();
        let text = signed_text("chunk", &[id, &index_text, chunk_sha256]);
        let (organization, stick) = self.stick_for_upload(&auth, text.as_bytes(), b"")?;
        if charge_limit {
            self.chunk_rate_limit(&stick)?;
        }
        if bytes.len() > CHUNK_BYTES {
            return Err(RecordingError::TooBig);
        }
        if ck_crypto::sha256_hex(bytes) != chunk_sha256 {
            return Err(RecordingError::BadRequest(
                "the chunk does not match its sha256",
            ));
        }
        let recording = self.own_recording(&organization, &stick, id)?;
        if recording.is_complete() || index < recording.next_chunk {
            return Ok(UploadStatus::of(&recording));
        }
        if index > recording.next_chunk {
            return Err(RecordingError::Conflict {
                message: "a chunk is missing before this one",
                next_chunk: recording.next_chunk,
            });
        }
        // Every chunk is full except the last, so the sizes always add up to the announced size.
        let last = recording.chunk_count() - 1;
        let expected = if index == last {
            recording.size - u64::from(index) * CHUNK_BYTES as u64
        } else {
            CHUNK_BYTES as u64
        };
        if index > last || bytes.len() as u64 != expected {
            return Err(RecordingError::BadRequest(
                "the chunk is not the size the file needs here",
            ));
        }
        // Plain pictures must be JPEGs. For ciphertext, the JPEG check runs after decryption.
        if recording.kind == Kind::Snapshot
            && index == 0
            && !bytes.starts_with(&JPEG_START)
            && !valid_age_media_header(bytes)
        {
            return Err(RecordingError::BadRequest("the picture is not a JPEG"));
        }
        blobs
            .put_block(&recording.blob(&organization), &block_id(index), bytes)
            .inspect_err(|error| self.record_blob_error(error))?;
        self.store.advance_recording(&organization, id, index)?;
        let after = self.own_recording(&organization, &stick, id)?;
        Ok(UploadStatus::of(&after))
    }

    /// Closes an upload once every chunk is in. It is kept for the Hub's retention period from now.
    ///
    /// # Errors
    /// See [`RecordingError`].
    pub fn complete_upload(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        id: &str,
    ) -> Result<UploadStatus, RecordingError> {
        self.complete_upload_with(
            UploadAuth {
                stick: stick_header,
                signature,
                session: &crate::stick_sessions::SessionHeaders::default(),
            },
            id,
        )
    }

    #[allow(clippy::too_many_lines)] // Commits staged chunks and atomically swaps staged log replacements.
    pub(crate) fn complete_upload_with(
        &self,
        auth: UploadAuth<'_>,
        id: &str,
    ) -> Result<UploadStatus, RecordingError> {
        let (blobs, days) = self.blobs()?;
        let text = signed_text("complete", &[id]);
        let (organization, stick) = self.stick_for_upload(&auth, text.as_bytes(), b"")?;
        self.chunk_rate_limit(&stick)?;
        let recording = self.own_recording(&organization, &stick, id)?;
        if recording.is_complete() {
            return Ok(UploadStatus::of(&recording));
        }
        let total = recording.chunk_count();
        if recording.size == 0 || total == 0 {
            return Err(RecordingError::BadRequest("the file is empty"));
        }
        if recording.next_chunk != total {
            return Err(RecordingError::Conflict {
                message: "chunks are missing",
                next_chunk: recording.next_chunk,
            });
        }
        let ids: Vec<String> = (0..total).map(block_id).collect();
        let blob = recording.blob(&organization);
        let staged = blobs
            .staged_blocks(&blob)
            .inspect_err(|error| self.record_blob_error(error))?;
        // A retry after the commit worked but the record did not: nothing is staged any more, and
        // the blob already holds the declared size, so only the record is left to finish.
        let committed = staged.is_empty()
            && blobs
                .committed_size(&blob)
                .inspect_err(|error| self.record_blob_error(error))?
                == Some(recording.size);
        if !committed {
            // Verify every staged chunk 0..total exists in blob storage and sums to the declared size.
            let mut total_bytes: u64 = 0;
            for (index, id) in ids.iter().enumerate() {
                let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
                let Some(&size) = staged.get(id) else {
                    return Err(RecordingError::Conflict {
                        message: "chunks are missing",
                        next_chunk: index_u32,
                    });
                };
                total_bytes = total_bytes
                    .checked_add(size)
                    .ok_or(RecordingError::TooBig)?;
            }
            if total_bytes != recording.size {
                return Err(RecordingError::Conflict {
                    message: "the uploaded bytes do not match the declared size",
                    next_chunk: recording.next_chunk,
                });
            }
            blobs
                .commit(&blob, &ids, recording.kind.content_type())
                .inspect_err(|error| self.record_blob_error(error))?;
        }
        let now = (self.clock)();
        let expires_at = now + Duration::days(days);
        if let Some(target) = recording.file.strip_prefix(STAGED_LOG_PREFIX) {
            let new_bytes = self.read_blob_bytes(&blob, MAX_LOG_BYTES)?;
            let hash_ok = new_bytes.len() as u64 == recording.size
                && ck_crypto::sha256_hex(&new_bytes) == recording.sha256;
            let old = self
                .store
                .recordings_of(&organization, &stick, 10_000)?
                .into_iter()
                .find(|r| r.file == target);
            let verified = match old {
                Some(ref old) if hash_ok => {
                    self.verify_log_replacement(&organization, old, &new_bytes)
                }
                _ => Err(RecordingError::Conflict {
                    message: "the replacement evidence log failed verification",
                    next_chunk: 0,
                }),
            };
            if let Err(error) = verified {
                self.discard_recording(&organization, &recording);
                return Err(error);
            }
            let Some(old) = old else {
                self.discard_recording(&organization, &recording);
                return Err(RecordingError::Unavailable);
            };
            if !self.store.replace_recording(
                &organization,
                &old.id,
                &recording.id,
                now,
                expires_at,
            )? {
                self.discard_recording(&organization, &recording);
                return Err(RecordingError::Conflict {
                    message: "the evidence log changed while this update was uploading",
                    next_chunk: 0,
                });
            }
            self.metrics.count(crate::metrics::Metric::Uploads);
            // Best-effort cleanup of the superseded blob once the store row atomically points to the new one.
            let _ = blobs.delete(&old.blob(&organization));
            let after = self.own_recording(&organization, &stick, id)?;
            return Ok(UploadStatus::of(&after));
        }
        if self
            .store
            .complete_recording(&organization, id, now, expires_at)?
        {
            self.metrics.count(crate::metrics::Metric::Uploads);
        }
        let after = self.own_recording(&organization, &stick, id)?;
        Ok(UploadStatus::of(&after))
    }

    /// Takes one whole evidence file (a `.log`, or an encrypted `.jpg` picture) for a stick of the
    /// organization from an admin's session: Keeper Forge read it off the stick's disk, where it
    /// never reached the Hub. It is kept like the stick's own upload and under the same limits. The
    /// same file with the same content again changes nothing.
    ///
    /// # Errors
    /// See [`RecordingError`].
    pub fn upload_evidence_file(
        &self,
        organization: &str,
        actor: &str,
        stick: &str,
        file: &str,
        sha256: &str,
        bytes: &[u8],
    ) -> Result<UploadStatus, RecordingError> {
        let (blobs, days) = self.blobs()?;
        let id = StickId::parse(stick).map_err(|_| RecordingError::NotFound)?;
        // Fails closed: one organization cannot write evidence into another's stick, or a deleted one.
        if !self.is_stick_of(organization, &id)? {
            return Err(RecordingError::NotFound);
        }
        self.rate_limiter("evidence_upload", 120, 60).check(
            actor,
            (self.clock)(),
            RecordingError::TooMany,
        )?;
        let kind = evidence_kind(file, sha256, bytes)?;
        let size = bytes.len() as u64;
        let (recording, replaced) =
            match self.evidence_record(organization, &id, file, kind, sha256, size, bytes)? {
                EvidenceRecord::Done(status) => return Ok(status),
                EvidenceRecord::Open(recording) => (recording, None),
                EvidenceRecord::Replace { staged, old } => (staged, Some(old)),
            };
        let now = (self.clock)();
        let expires_at = now + Duration::days(days);
        let blob = recording.blob(organization);
        let mut ids = Vec::new();
        for (index, chunk) in bytes.chunks(CHUNK_BYTES).enumerate() {
            let index = u32::try_from(index).map_err(|_| RecordingError::TooBig)?;
            blobs
                .put_block(&blob, &block_id(index), chunk)
                .inspect_err(|error| self.record_blob_error(error))?;
            // A record the stick left part way already counts its first chunks.
            if index >= recording.next_chunk {
                self.store
                    .advance_recording(organization, &recording.id, index)?;
            }
            ids.push(block_id(index));
        }
        blobs
            .commit(&blob, &ids, kind.content_type())
            .inspect_err(|error| self.record_blob_error(error))?;
        if let Some(old) = replaced {
            if !self.store.replace_recording(
                organization,
                &old.id,
                &recording.id,
                now,
                expires_at,
            )? {
                self.discard_recording(organization, &recording);
                return Err(RecordingError::Conflict {
                    message: "the evidence log changed while this update was uploading",
                    next_chunk: 0,
                });
            }
            self.metrics.count(crate::metrics::Metric::Uploads);
            let _ = blobs.delete(&old.blob(organization));
        } else if self
            .store
            .complete_recording(organization, &recording.id, now, expires_at)?
        {
            self.metrics.count(crate::metrics::Metric::Uploads);
        }
        // The file name is in the text, so each upload is its own entry in the activity log.
        self.note_access(
            organization,
            actor,
            format!(
                "uploaded the evidence file {file} for {}",
                self.stick_name(organization, stick)
            ),
            Some(stick),
        );
        let after = self
            .store
            .recording(organization, &recording.id)?
            .ok_or(RecordingError::Unavailable)?;
        Ok(UploadStatus::of(&after))
    }

    /// The record an evidence file is written to: the one the stick left part way (the content is
    /// proven by the hash, so it is finished here), a staged replacement for a shorter completed log,
    /// or a new one. Complete already: nothing to write.
    #[allow(clippy::too_many_arguments)]
    fn evidence_record(
        &self,
        organization: &str,
        id: &StickId,
        file: &str,
        kind: Kind,
        sha256: &str,
        size: u64,
        bytes: &[u8],
    ) -> Result<EvidenceRecord, RecordingError> {
        let existing = self.store.recordings_of(organization, id, 10_000)?;
        let mut target_file = file.to_owned();
        let mut old_to_replace = None;
        let mut freed_open = 0usize;
        let mut freed_bytes = 0u64;
        if let Some(same) = existing.iter().find(|r| r.file == file) {
            if same.size == size && same.sha256 == sha256 && same.kind == kind {
                return Ok(if same.is_complete() {
                    EvidenceRecord::Done(UploadStatus::of(same))
                } else {
                    EvidenceRecord::Open(same.clone())
                });
            }
            if kind != Kind::Log || same.kind != Kind::Log || size <= same.size {
                return Err(RecordingError::Conflict {
                    message: "this file name was already used for other content",
                    next_chunk: same.next_chunk,
                });
            }
            if same.is_complete() {
                // Verify before creating a staging row so invalid uploads leave nothing behind.
                self.verify_log_replacement(organization, same, bytes)?;
                let staged = staged_log_name(file);
                if let Some(pending) = existing.iter().find(|r| r.file == staged) {
                    if pending.size == size && pending.sha256 == sha256 && !pending.is_complete() {
                        return Ok(EvidenceRecord::Replace {
                            staged: pending.clone(),
                            old: same.clone(),
                        });
                    }
                    self.discard_recording(organization, pending);
                    if !pending.is_complete() {
                        freed_open += 1;
                    }
                    freed_bytes = freed_bytes.saturating_add(pending.size);
                }
                target_file = staged;
                old_to_replace = Some(same.clone());
            } else {
                self.discard_recording(organization, same);
                freed_open += 1;
                freed_bytes = freed_bytes.saturating_add(same.size);
            }
        }
        if existing
            .iter()
            .filter(|r| !r.is_complete())
            .count()
            .saturating_sub(freed_open)
            >= MAX_OPEN_PER_STICK
        {
            return Err(RecordingError::TooMany);
        }
        if existing
            .iter()
            .map(|r| r.size)
            .sum::<u64>()
            .saturating_sub(freed_bytes)
            + size
            > MAX_STICK_BYTES
        {
            return Err(RecordingError::TooBig);
        }
        let recording = Recording {
            id: new_recording_id(),
            stick_id: id.to_string(),
            file: target_file,
            kind,
            size,
            sha256: sha256.to_owned(),
            started_at: None,
            duration_s: None,
            next_chunk: 0,
            created_at: (self.clock)(),
            completed_at: None,
            expires_at: None,
        };
        if !self.store.add_recording(organization, &recording)? {
            return Err(RecordingError::Conflict {
                message: "this file is being uploaded",
                next_chunk: 0,
            });
        }
        Ok(match old_to_replace {
            Some(old) => EvidenceRecord::Replace {
                staged: recording,
                old,
            },
            None => EvidenceRecord::Open(recording),
        })
    }

    /// The recordings of a stick of the organization, newest first, or `None` for an id that is not
    /// a stick id.
    ///
    /// # Errors
    /// [`StoreError`] when the list cannot be read.
    pub fn recordings_of_stick(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<Vec<RecordingView>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        let mut list = self.store.recordings_of(organization, &id, LIST_LIMIT)?;
        // Evidence logs are shown by the admin-only evidence view.
        list.retain(|r| r.kind != Kind::Log);
        let alerts = self
            .store
            .events_of_kinds(organization, &id, &[EventKind::NetworkAlert])?;
        let flagged = flagged_recordings(&alerts, &list);
        let view = |r: &Recording| RecordingView {
            flagged: flagged.contains(&r.id),
            ..RecordingView::from(r)
        };
        Ok(Some(list.iter().map(view).collect()))
    }

    /// A complete recording of the organization, ready to be read, or `None` when there is no
    /// such complete recording.
    ///
    /// # Errors
    /// [`StoreError`] when the recording cannot be read or its bytes cannot be opened.
    pub fn open_recording(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<OpenedRecording>, StoreError> {
        let Some((blobs, _)) = self.recordings.as_ref() else {
            return Ok(None);
        };
        let Some(recording) = self.store.recording(organization, id)?.filter(|r| {
            r.is_complete()
                && r.kind != Kind::Log
                && r.stick_id != crate::dispute_export::MARKER_STICK
        }) else {
            return Ok(None);
        };
        let reader = self.recording_bytes(blobs.as_ref(), organization, &recording)?;
        Ok(reader.map(|reader| (recording, reader)))
    }

    fn recording_bytes(
        &self,
        blobs: &dyn Blobs,
        organization: &str,
        recording: &Recording,
    ) -> Result<Option<Box<dyn Read + Send>>, StoreError> {
        let reader = blobs
            .open(&recording.blob(organization))
            .inspect_err(|error| self.record_blob_error(error))
            .map_err(|_| StoreError("the recording cannot be read from storage".to_owned()))?;
        let reader = read_media(reader, || {
            self.sessions
                .organization_identity(self.store.as_ref(), organization)
        })?;
        Ok(picture_or_video(recording.kind, reader))
    }

    /// The picture a stick took for a screenshot command of the organization, ready to be read, or
    /// `None` when the command is not one, the picture has not arrived or is not a picture the Hub
    /// would keep.
    ///
    /// # Errors
    /// [`StoreError`] when the command or its recordings cannot be read, or the bytes cannot be
    /// opened.
    pub fn open_screenshot(
        &self,
        organization: &str,
        command_id: &str,
    ) -> Result<Option<OpenedRecording>, StoreError> {
        let Some((blobs, _)) = self.recordings.as_ref() else {
            return Ok(None);
        };
        let Some(command) = self
            .store
            .command(organization, command_id)?
            .filter(|c| matches!(c.signed.command.action, Action::Screenshot))
        else {
            return Ok(None);
        };
        let stick = command.signed.command.stick_id;
        let file = screenshot_file(command_id);
        let Some(recording) = self
            .store
            .recordings_of(organization, &stick, u32::MAX)?
            .into_iter()
            .find(|r| r.file == file)
            .filter(|r| {
                r.is_complete() && r.kind == Kind::Snapshot && r.size <= MAX_SNAPSHOT_BYTES
            })
        else {
            return Ok(None);
        };
        let reader = self.recording_bytes(blobs.as_ref(), organization, &recording)?;
        Ok(reader.map(|reader| (recording, reader)))
    }

    /// Everything needed to write all the complete recordings of a stick into one zip, or `None`
    /// for an id that is not a stick id or a Hub with no recordings. The zip is written by
    /// [`Archive::write_zip`], which the caller runs on a blocking thread.
    ///
    /// # Errors
    /// [`StoreError`] when the list cannot be read.
    pub fn recordings_archive(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<Archive>, StoreError> {
        let (Some((blobs, _)), Ok(id)) = (self.recordings.as_ref(), StickId::parse(stick)) else {
            return Ok(None);
        };
        let list = self.store.recordings_of(organization, &id, LIST_LIMIT)?;
        let files = list
            .iter()
            .filter(|r| r.is_complete() && r.kind != Kind::Log)
            .map(|r| ArchiveFile {
                name: archive_name(r),
                blob: r.blob(organization),
                kind: r.kind,
            })
            .collect();
        Ok(Some(Archive {
            blobs: Arc::clone(blobs),
            store: Arc::clone(&self.store),
            key_wrapping: self.sessions.key_wrapping.clone(),
            organization: organization.to_owned(),
            files,
            extras: Vec::new(),
        }))
    }

    /// The complete recordings that were captured inside `window` (a video must also end inside
    /// it), under `media/`. The same rule as the `recording_uploads` and `screenshot_uploads`
    /// counts of the deletion preview, so the export holds what the preview announced.
    ///
    /// # Errors
    /// [`StoreError`] when the list cannot be read.
    pub(crate) fn scoped_recordings(
        &self,
        organization: &str,
        stick: &StickId,
        window: crate::judge::RoundWindow,
    ) -> Result<Option<Archive>, StoreError> {
        let Some((blobs, _)) = self.recordings.as_ref() else {
            return Ok(None);
        };
        let inside = |r: &Recording| {
            let Some(start) = r
                .started_at
                .filter(|at| (window.start..window.end).contains(at))
            else {
                return false;
            };
            r.kind == Kind::Snapshot
                || r.duration_s
                    .and_then(|s| i64::try_from(s).ok())
                    .is_some_and(|s| start + Duration::seconds(s) <= window.end)
        };
        let files = self
            .store
            .recordings_of(organization, stick, u32::MAX)?
            .iter()
            .filter(|r| r.is_complete() && r.kind != Kind::Log && inside(r))
            .map(|r| ArchiveFile {
                name: format!("media/{}", archive_name(r)),
                blob: r.blob(organization),
                kind: r.kind,
            })
            .collect();
        Ok(Some(Archive {
            blobs: Arc::clone(blobs),
            store: Arc::clone(&self.store),
            key_wrapping: self.sessions.key_wrapping.clone(),
            organization: organization.to_owned(),
            files,
            extras: Vec::new(),
        }))
    }

    /// Removes the recordings that have expired and the uploads that were never finished: the blob
    /// first, then the row, so a failure leaves the row for the next round. Returns how many went.
    ///
    /// # Errors
    /// [`StoreError`] when the organizations or their recordings cannot be read.
    pub fn purge_recordings(&self) -> Result<usize, StoreError> {
        let Some((blobs, _)) = self.recordings.as_ref() else {
            return Ok(0);
        };
        let now = (self.clock)();
        let mut removed = 0;
        for organization in self.store.organizations()? {
            let due = self.store.due_recordings(
                &organization.id,
                now,
                now - Duration::days(ABANDONED_DAYS),
            )?;
            for recording in due {
                if let Err(error) = blobs.delete(&recording.blob(&organization.id)) {
                    self.record_blob_error(&error);
                    tracing::warn!("a recording could not be removed from storage; will retry");
                    continue;
                }
                self.store
                    .delete_recording(&organization.id, &recording.id)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn picture_or_video(kind: Kind, mut reader: Box<dyn Read + Send>) -> Option<Box<dyn Read + Send>> {
    if kind != Kind::Snapshot {
        return Some(reader);
    }
    // An encrypted snapshot's media type could not be checked on upload.
    let mut start = [0; JPEG_START.len()];
    reader.read_exact(&mut start).ok()?;
    (start == JPEG_START)
        .then(|| Box::new(std::io::Cursor::new(start).chain(reader)) as Box<dyn Read + Send>)
}

/// A complete recording and its bytes, ready to be read.
pub type OpenedRecording = (Recording, Box<dyn Read + Send>);

/// One file of a stick's zip.
struct ArchiveFile {
    name: String,
    blob: String,
    kind: Kind,
}

/// The recordings of one stick, to be written as one zip.
pub struct Archive {
    blobs: Arc<dyn Blobs>,
    store: Arc<dyn Store>,
    key_wrapping: Option<Arc<KeyWrapping>>,
    organization: String,
    files: Vec<ArchiveFile>,
    /// Small files written before the recordings.
    extras: Vec<(String, Vec<u8>)>,
}

impl Archive {
    /// The names of the recordings in the zip.
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|file| file.name.as_str())
    }

    pub(crate) fn with_extras(mut self, extras: Vec<(String, Vec<u8>)>) -> Self {
        self.extras = extras;
        self
    }

    /// How many files the zip holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Writes the zip to `out` as it reads the files, one at a time, so memory stays small and the
    /// zip needs no seeking. Video and pictures are already compressed, so files are only stored.
    ///
    /// # Errors
    /// An error when `out` stops taking bytes (the person left) or a file cannot be read.
    pub fn write_zip(&self, out: impl std::io::Write) -> std::io::Result<()> {
        let mut zip = zip::ZipWriter::new_stream(out);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .large_file(true);
        let mut identity: Option<age::x25519::Identity> = None;
        for (name, bytes) in &self.extras {
            zip.start_file(name.as_str(), options)
                .map_err(std::io::Error::other)?;
            std::io::Write::write_all(&mut zip, bytes)?;
        }
        for file in &self.files {
            let raw = self
                .blobs
                .open(&file.blob)
                .map_err(|_| std::io::Error::other("a recording could not be read"))?;
            let opened = read_media(raw, || {
                if let Some(identity) = &identity {
                    return Ok(identity.clone());
                }
                let key = organization_identity(
                    self.store.as_ref(),
                    self.key_wrapping.as_deref(),
                    &self.organization,
                )?;
                identity = Some(key.clone());
                Ok(key)
            })
            .map_err(|error| error.to_string())
            .and_then(|reader| {
                picture_or_video(file.kind, reader)
                    .ok_or_else(|| "a snapshot is not a JPEG".to_owned())
            });
            // One bad file (for example another recipient's ciphertext) must not truncate every other
            // recording of the stick, so it is replaced by a note.
            let mut reader = match opened {
                Ok(reader) => reader,
                Err(reason) => {
                    tracing::warn!(file = %file.name, %reason, "a recording was left out of the archive");
                    zip.start_file(format!("{}.unreadable.txt", file.name), options)
                        .map_err(std::io::Error::other)?;
                    std::io::Write::write_all(
                        &mut zip,
                        format!("This recording could not be read: {reason}.\n").as_bytes(),
                    )?;
                    continue;
                }
            };
            zip.start_file(file.name.as_str(), options)
                .map_err(std::io::Error::other)?;
            std::io::copy(&mut reader, &mut zip)?;
        }
        zip.finish().map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// The name of a recording inside the zip: when it was made, then the file name the stick gave
/// (which is plain letters, digits, dots, dashes and underscores), so two files never clash.
fn archive_name(recording: &Recording) -> String {
    let when = recording.started_at.unwrap_or(recording.created_at);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{}",
        when.year(),
        u8::from(when.month()),
        when.day(),
        when.hour(),
        when.minute(),
        when.second(),
        recording.file
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_probe_blob_is_healthy_but_a_missing_container_is_not() {
        assert!(upload_probe_succeeded(200, None));
        assert!(upload_probe_succeeded(404, Some("BlobNotFound")));
        assert!(!upload_probe_succeeded(404, Some("ContainerNotFound")));
        assert!(!upload_probe_succeeded(404, None));
        assert!(!upload_probe_succeeded(403, None));
    }

    #[test]
    fn block_ids_have_one_length_and_differ() {
        assert_eq!(block_id(0).len(), block_id(123_456).len());
        assert_ne!(block_id(1), block_id(2));
    }

    #[test]
    fn file_names_are_plain() {
        assert!(valid_file_name("screen-20261118-101500.mkv"));
        assert!(!valid_file_name(".hidden"));
        assert!(!valid_file_name("a/b.mkv"));
        assert!(!valid_file_name(""));
        assert!(!valid_file_name(&"a".repeat(129)));
    }

    #[test]
    fn a_file_is_cut_into_the_chunks_it_needs() {
        let r = |size| Recording {
            id: "i".into(),
            stick_id: "s".into(),
            file: "f".into(),
            kind: Kind::Video,
            size,
            sha256: "0".repeat(64),
            started_at: None,
            duration_s: None,
            next_chunk: 0,
            created_at: OffsetDateTime::UNIX_EPOCH,
            completed_at: None,
            expires_at: None,
        };
        assert_eq!(r(1).chunk_count(), 1);
        assert_eq!(r(CHUNK_BYTES as u64).chunk_count(), 1);
        assert_eq!(r(CHUNK_BYTES as u64 + 1).chunk_count(), 2);
    }

    #[test]
    fn parses_uncommitted_block_lists_and_rejects_malformed_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<BlockList>
  <UncommittedBlocks>
    <Block><Name>MDAwMDAwMDA=</Name><Size>4194304</Size></Block>
    <Block><Name>MDAwMDAwMDE=</Name><Size>1024</Size></Block>
  </UncommittedBlocks>
</BlockList>"#;
        let parsed = parse_uncommitted_blocks(xml).expect("valid xml");
        assert_eq!(parsed.get("MDAwMDAwMDA="), Some(&4_194_304));
        assert_eq!(parsed.get("MDAwMDAwMDE="), Some(&1024));
        assert_eq!(parsed.len(), 2);

        let empty =
            r#"<?xml version="1.0" encoding="utf-8"?><BlockList><UncommittedBlocks /></BlockList>"#;
        assert!(parse_uncommitted_blocks(empty).expect("empty").is_empty());

        assert!(parse_uncommitted_blocks("<html>error</html>").is_err());
        assert!(
            parse_uncommitted_blocks("<BlockList><UncommittedBlocks/></BlockList>")
                .expect("self-closed")
                .is_empty()
        );
        for hostile in [
            "<BlockList><UncommittedBlocks>",
            "<BlockList><UncommittedBlocks><Block><Name>a</Name><Size>1</Size>",
            "<BlockList><UncommittedBlocks><Block><Name>a</Name></Block></UncommittedBlocks></BlockList>",
            "<BlockList><UncommittedBlocks><Block><Name>a</Name><Name>b</Name><Size>1</Size></Block></UncommittedBlocks></BlockList>",
            "<BlockList><UncommittedBlocks><Block><Name>a</Name><Size>1</Size><Size>2</Size></Block></UncommittedBlocks></BlockList>",
            "<BlockList><UncommittedBlocks><Block><Name>a</Name><Size>1</Size></Block><Block><Name>a</Name><Size>2</Size></Block></UncommittedBlocks></BlockList>",
            "<BlockList><UncommittedBlocks><Block><Name>a</Name><Size>1</Size></Block><Block><Name>b</Name></UncommittedBlocks></BlockList>",
        ] {
            assert!(parse_uncommitted_blocks(hostile).is_err(), "{hostile}");
        }
        assert!(
            parse_uncommitted_blocks(
                "<BlockList><UncommittedBlocks><Block><Name>x</Name><Size>nan</Size></Block></UncommittedBlocks></BlockList>"
            )
            .is_err()
        );
    }
}
