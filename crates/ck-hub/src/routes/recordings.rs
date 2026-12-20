//! Recordings: the upload protocol sticks use and the links organizers watch them from.

use std::io::Write as _;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Query;
use axum::http::header::{
    CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use serde::Deserialize;

use crate::recordings::UploadAuth;
use crate::store::StoreError;
use tokio_stream::Stream;

use super::{
    Access, Arc, Bytes, CACHE_CONTROL, CHUNK_BYTES, HeaderMap, Hub, IntoResponse, Json, Path,
    RecordingError, Response, Role, State, StatusCode, UploadStatus, auth_headers, denied, json,
    require_in, unavailable,
};

/// Chunks of recordings in flight at once, in the whole Hub. Each one is held in memory while it is
/// checked and written, and the container has 0.5 GiB.
pub(super) static CHUNKS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

/// How long one chunk's body may take to arrive once its slot is held.
pub(super) const BODY_TIMEOUT: Duration = Duration::from_secs(60);

/// Header that carries the SHA-256 of a chunk.
pub(super) const CHUNK_SHA_HEADER: &str = "x-ck-chunk-sha256";

pub(super) async fn start_upload(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (stick, signature) = auth_headers(&headers);
    let session = super::session_headers(&headers);
    let result = tokio::task::spawn_blocking(move || {
        hub.start_upload_with(
            UploadAuth {
                stick: stick.as_deref(),
                signature: signature.as_deref(),
                session: &session,
            },
            &body,
        )
    })
    .await;
    upload_answer(result)
}

pub(super) async fn upload_status(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (stick, signature) = auth_headers(&headers);
    let session = super::session_headers(&headers);
    let result = tokio::task::spawn_blocking(move || {
        hub.upload_status_with(
            UploadAuth {
                stick: stick.as_deref(),
                signature: signature.as_deref(),
                session: &session,
            },
            &id,
        )
    })
    .await;
    upload_answer(result)
}

/// One chunk of a recording. The stick is checked before the body is read, and only a few chunks
/// are held in memory at a time: a body nobody signed for is never buffered.
pub(super) async fn put_chunk(
    State(hub): State<Arc<Hub>>,
    Path((id, index)): Path<(String, u32)>,
    request: axum::extract::Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let (stick, signature) = auth_headers(&parts.headers);
    let session = super::session_headers(&parts.headers);
    let sha = parts
        .headers
        .get(CHUNK_SHA_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let Some(sha) = sha else {
        return upload_answer(Ok(Err(RecordingError::BadRequest(
            "the x-ck-chunk-sha256 header is missing",
        ))));
    };
    let known = {
        let (hub, stick, signature) = (Arc::clone(&hub), stick.clone(), signature.clone());
        let (id, sha, session) = (id.clone(), sha.clone(), session.clone());
        tokio::task::spawn_blocking(move || {
            hub.check_chunk_sender_with(
                UploadAuth {
                    stick: stick.as_deref(),
                    signature: signature.as_deref(),
                    session: &session,
                },
                &id,
                index,
                &sha,
            )
        })
        .await
    };
    let in_flight = match known {
        Ok(Ok(slot)) => slot,
        Ok(Err(refusal)) => return upload_answer(Ok(Err(refusal))),
        Err(failed) => return upload_answer(Err(failed)),
    };
    let Ok(_slot) = CHUNKS.acquire().await else {
        return unavailable();
    };
    // A stalled body must not keep a slot for ever: 8 slow signed uploads would block all recordings.
    let read =
        tokio::time::timeout(BODY_TIMEOUT, axum::body::to_bytes(body, CHUNK_BYTES + 1)).await;
    let body = match read {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return upload_answer(Ok(Err(RecordingError::TooBig))),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let result = tokio::task::spawn_blocking(move || {
        // Held until the write returns: a client that disconnects drops this request, but the write
        // cannot be aborted, so the stick's slot must stay taken while it runs.
        let _in_flight = in_flight;
        hub.put_checked_chunk(
            UploadAuth {
                stick: stick.as_deref(),
                signature: signature.as_deref(),
                session: &session,
            },
            &id,
            index,
            &sha,
            &body,
        )
    })
    .await;
    upload_answer(result)
}

pub(super) async fn complete_upload(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (stick, signature) = auth_headers(&headers);
    let session = super::session_headers(&headers);
    let result = tokio::task::spawn_blocking(move || {
        hub.complete_upload_with(
            UploadAuth {
                stick: stick.as_deref(),
                signature: signature.as_deref(),
                session: &session,
            },
            &id,
        )
    })
    .await;
    upload_answer(result)
}

pub(super) fn upload_answer(
    result: Result<Result<UploadStatus, RecordingError>, tokio::task::JoinError>,
) -> Response {
    match result {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(RecordingError::NotFound)) => StatusCode::NOT_FOUND.into_response(),
        Ok(Err(RecordingError::BadRequest(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(RecordingError::Unauthorized)) => {
            (StatusCode::UNAUTHORIZED, "unknown stick or bad signature").into_response()
        }
        Ok(Err(RecordingError::Rotated)) => (StatusCode::CONFLICT, "rotated").into_response(),
        Ok(Err(RecordingError::Conflict {
            message,
            next_chunk,
        })) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": message, "next_chunk": next_chunk })),
        )
            .into_response(),
        Ok(Err(RecordingError::TooBig)) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Ok(Err(RecordingError::TooMany)) => {
            (StatusCode::TOO_MANY_REQUESTS, "too many requests").into_response()
        }
        Ok(Err(RecordingError::Unavailable)) | Err(_) => unavailable(),
    }
}

pub(super) async fn recordings_of(
    State(hub): State<Arc<Hub>>,
    Path((slug, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => show_recordings(hub, access, id).await,
        Err(reason) => denied(reason),
    }
}

pub(super) async fn show_recordings(hub: Arc<Hub>, access: Access, id: String) -> Response {
    match tokio::task::spawn_blocking(move || hub.recordings_of_stick(&access.organization.id, &id))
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

/// What a browser needs to be handed bytes: how many bytes go to the browser before the sender
/// waits for it to catch up.
const STREAM_BUFFER_CHUNKS: usize = 4;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// How long a person may take nothing before the download is given up. Each stalled one holds a
/// blocking thread, which other requests need.
const STALLED_AFTER: Duration = Duration::from_secs(120);

/// A body filled by `fill` on a blocking thread, a piece at a time, so a big recording never sits
/// in memory. When the person closes the page, or takes nothing for [`STALLED_AFTER`], the next
/// write fails and `fill` stops.
pub(crate) fn streamed(
    fill: impl FnOnce(&mut ChannelWriter) -> std::io::Result<()> + Send + 'static,
) -> Body {
    streamed_within(STALLED_AFTER, fill)
}

fn streamed_within(
    patience: Duration,
    fill: impl FnOnce(&mut ChannelWriter) -> std::io::Result<()> + Send + 'static,
) -> Body {
    let (sender, pieces) = tokio::sync::mpsc::channel(STREAM_BUFFER_CHUNKS);
    // Apart from the pieces: there may be no room among them when it has to be said.
    let (failed, failure) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let mut writer = ChannelWriter {
            sender,
            buffer: Vec::with_capacity(STREAM_CHUNK_BYTES),
            patience,
        };
        if let Err(error) = fill(&mut writer).and_then(|()| writer.flush()) {
            // Said while the pieces are still open, so the body cannot end before it knows.
            let _ = failed.send(error);
        }
    });
    Body::from_stream(Pieces {
        pieces,
        failure: Some(failure),
    })
}

/// The pieces of a body, then the failure if there was one: the body ends in an error, which makes
/// the browser drop the file instead of keeping half of it as if it were whole.
struct Pieces {
    pieces: tokio::sync::mpsc::Receiver<Bytes>,
    failure: Option<tokio::sync::oneshot::Receiver<std::io::Error>>,
}

impl Stream for Pieces {
    type Item = std::io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(piece) = ready!(self.pieces.poll_recv(context)) {
            return Poll::Ready(Some(Ok(piece)));
        }
        let Some(failure) = self.failure.as_mut() else {
            return Poll::Ready(None);
        };
        let failure = ready!(Pin::new(failure).poll(context));
        self.failure = None;
        Poll::Ready(failure.ok().map(Err))
    }
}

pub(crate) struct ChannelWriter {
    sender: tokio::sync::mpsc::Sender<Bytes>,
    buffer: Vec<u8>,
    patience: Duration,
}

impl ChannelWriter {
    /// Hands one piece on, waiting at most `patience` for room. Only for a blocking thread.
    fn send(&self, piece: Bytes) -> std::io::Result<()> {
        tokio::runtime::Handle::current()
            .block_on(self.sender.send_timeout(piece, self.patience))
            .map_err(|_| std::io::Error::other("the person left or stopped reading"))
    }
}

impl std::io::Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= STREAM_CHUNK_BYTES {
            self.flush()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::take(&mut self.buffer));
        self.send(chunk)
    }
}

#[derive(Deserialize)]
pub(super) struct ViewQuery {
    /// `?download=1` saves the file instead of showing it.
    download: Option<String>,
}

/// Serves a complete recording of the organization through the Hub, so the storage address never
/// reaches the browser. The file is shown as the type the Hub chose, so the file's own claims
/// about itself never matter, and the page is locked down so a file cannot run anything.
pub(super) async fn view_recording(
    State(hub): State<Arc<Hub>>,
    Path((slug, recording_id)): Path<(String, String)>,
    Query(query): Query<ViewQuery>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let download = query.download.is_some();
    let opened = tokio::task::spawn_blocking(move || {
        let opened = hub.open_recording(&access.organization.id, &recording_id)?;
        // Who watched a contestant's recording is part of the audit log.
        if let Some((recording, _)) = &opened {
            let (org, who) = (&access.organization.id, &access.account.email);
            if download {
                // Saving a copy is never rate-limited, and with no entry there is no file.
                let what = format!("downloaded recording {recording_id}");
                hub.try_note(org, who, what, Some(&recording.stick_id), (hub.clock)())?;
            } else {
                let what = format!("opened recording {recording_id}");
                hub.note_access(org, who, what, Some(&recording.stick_id));
            }
        }
        Ok::<_, StoreError>(opened)
    })
    .await;
    match opened {
        Ok(Ok(Some((recording, mut reader)))) => {
            let disposition = if download { "attachment" } else { "inline" };
            let body = streamed(move |out| std::io::copy(&mut reader, out).map(|_| ()));
            (
                [
                    (CONTENT_TYPE, recording.kind.content_type().to_owned()),
                    (
                        CONTENT_DISPOSITION,
                        format!("{disposition}; filename=\"{}\"", recording.file),
                    ),
                    (CACHE_CONTROL, "private, no-store".to_owned()),
                    (CONTENT_SECURITY_POLICY, MEDIA_POLICY.to_owned()),
                ],
                body,
            )
                .into_response()
        }
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The recording was not found." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// The picture a stick took for a screenshot command. Only a member of the organization gets it,
/// always as a JPEG, and a file that is not one is never sent.
pub(super) async fn view_screenshot(
    State(hub): State<Arc<Hub>>,
    Path((slug, command_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let opened = tokio::task::spawn_blocking(move || {
        let opened = hub.open_screenshot(&access.organization.id, &command_id);
        if matches!(opened, Ok(Some(_))) {
            let what = format!("opened screenshot {command_id}");
            hub.note_access(&access.organization.id, &access.account.email, what, None);
        }
        opened
    })
    .await;
    match opened {
        Ok(Ok(Some((recording, mut reader)))) => (
            [
                (CONTENT_TYPE, recording.kind.content_type().to_owned()),
                (CACHE_CONTROL, "private, no-store".to_owned()),
                (CONTENT_SECURITY_POLICY, MEDIA_POLICY.to_owned()),
                (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            ],
            streamed(move |out| std::io::copy(&mut reader, out).map(|_| ())),
        )
            .into_response(),
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "The screenshot was not found." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// A file opened on its own may show itself and nothing else: no script, no outside address.
const MEDIA_POLICY: &str = "default-src 'none'; img-src 'self'; media-src 'self'; sandbox";

/// All the complete recordings of a stick in one zip, written as it is sent.
pub(super) async fn download_recordings(
    State(hub): State<Arc<Hub>>,
    Path((slug, stick)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let archive = tokio::task::spawn_blocking(move || {
        let archive = hub.recordings_archive(&access.organization.id, &stick)?;
        // The DPA promises every access is on record: no entry, no download.
        if matches!(&archive, Some(a) if !a.is_empty()) {
            hub.try_note(
                &access.organization.id,
                &access.account.email,
                "downloaded all recordings of a stick".to_owned(),
                Some(&stick),
                (hub.clock)(),
            )?;
        }
        Ok::<_, StoreError>(archive)
    })
    .await;
    match archive {
        Ok(Ok(Some(archive))) if !archive.is_empty() => (
            [
                (CONTENT_TYPE, "application/zip".to_owned()),
                (
                    CONTENT_DISPOSITION,
                    "attachment; filename=\"recordings.zip\"".to_owned(),
                ),
                (CACHE_CONTROL, "private, no-store".to_owned()),
            ],
            streamed(move |out| archive.write_zip(out)),
        )
            .into_response(),
        Ok(Ok(_)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "This stick has no recordings to download." })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_reader_that_stalls_gets_an_error_and_never_a_short_file() {
        let (done, finished) = tokio::sync::oneshot::channel();
        let body = streamed_within(Duration::from_millis(20), move |out| {
            // More than there is room for while nobody reads.
            let written = out
                .write_all(&vec![1; 20 * STREAM_CHUNK_BYTES])
                .and_then(|()| {
                    (0..20).try_for_each(|_| out.write_all(&vec![1; STREAM_CHUNK_BYTES]))
                });
            let _ = done.send(written.is_err());
            written
        });
        assert!(finished.await.expect("the writer gave up"));
        // Read only now: what was queued arrives, then the failure.
        assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
    }
}
