//! Contests of an organization: name, default profile and judge round.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
};
use crate::contests::{ContestError, WindowSource};
use crate::store::{Contest, Round, StoreError};

/// A contest is a name, a profile id and at most one round.
pub(super) const MAX_CONTEST_BODY_BYTES: usize = 16 * 1024;

#[derive(serde::Deserialize)]
struct ContestInput {
    default_profile_id: Option<String>,
    rounds: Vec<Round>,
    /// Absent keeps the stored language, `null` clears it, a code sets it.
    #[serde(default)]
    notice_language: Language,
    /// Absent keeps the stored start time, `null` clears it, an RFC 3339 timestamp sets it.
    #[serde(default)]
    starts_at: OptionalTimestamp,
    /// Absent keeps the stored end time, `null` clears it, an RFC 3339 timestamp sets it.
    #[serde(default)]
    ends_at: OptionalTimestamp,
}

#[derive(Default)]
enum OptionalTimestamp {
    #[default]
    Keep,
    Set(Option<time::OffsetDateTime>),
}

impl<'de> serde::Deserialize<'de> for OptionalTimestamp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        time::serde::rfc3339::option::deserialize(d).map(Self::Set)
    }
}

#[derive(Default)]
enum Language {
    #[default]
    Keep,
    Set(Option<String>),
}

impl<'de> serde::Deserialize<'de> for Language {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        <Option<String> as serde::Deserialize>::deserialize(d).map(Self::Set)
    }
}

/// A contest as listed. Not `Debug`, so the password cannot end up in a log.
/// Fields are written out instead of flattening `Contest` so `starts_at`/`ends_at` carry the
/// effective window without colliding with the stored fallback bounds.
#[derive(serde::Serialize)]
struct Listed {
    name: String,
    default_profile_id: Option<String>,
    rounds: Vec<Round>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    admin_password: Option<String>,
    /// Effective start time (profile, then judge, then typed on the contest).
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    starts_at: Option<time::OffsetDateTime>,
    /// Effective end time (profile, then judge, then typed on the contest). The page stops
    /// notifying about the contest's sticks after it.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    ends_at: Option<time::OffsetDateTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_source: Option<WindowSource>,
    /// Start time typed by the organiser on the contest itself, even when overridden by the profile
    /// or judge.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    configured_starts_at: Option<time::OffsetDateTime>,
    /// End time typed by the organiser on the contest itself, even when overridden by the profile
    /// or judge.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    configured_ends_at: Option<time::OffsetDateTime>,
}

fn listed(
    hub: &Hub,
    organization: &str,
    role: Role,
) -> Result<(Vec<Contest>, Vec<Listed>), StoreError> {
    // Only who may write sticks learns the password that opens them.
    let writes_sticks = role.allows(Role::Admin);
    let stored = hub.contests(organization)?;
    let list = stored
        .iter()
        .cloned()
        .map(|contest| {
            let admin_password = writes_sticks
                .then(|| hub.admin_password(organization, &contest.name))
                .transpose()?;
            let resolved = hub.effective_contest_window(organization, &contest)?;
            Ok(Listed {
                name: contest.name,
                default_profile_id: contest.default_profile_id,
                rounds: contest.rounds,
                notice_language: contest.notice_language,
                admin_password,
                starts_at: resolved.map(|(window, _)| window.start),
                ends_at: resolved.map(|(window, _)| window.end),
                window_source: resolved.map(|(_, source)| source),
                configured_starts_at: contest.starts_at,
                configured_ends_at: contest.ends_at,
            })
        })
        .collect::<Result<_, StoreError>>()?;
    Ok((stored, list))
}

pub(super) async fn contests_of(
    State(hub): State<Arc<Hub>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let judges = Arc::clone(&hub);
    match tokio::task::spawn_blocking(move || listed(&hub, &access.organization.id, access.role))
        .await
    {
        Ok(Ok((stored, contests))) => {
            // After the answer is made: a slow judge delays the next list's end times, not this one.
            drop(tokio::task::spawn_blocking(move || {
                judges.warm_rounds(&stored);
            }));
            ([("cache-control", "private, no-store")], Json(contests)).into_response()
        }
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

pub(super) async fn save_contest(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Admin only: a round makes the Hub poll a judge.
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let input: ContestInput = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("the request is not a contest: {e}") })),
            )
                .into_response();
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let stored = hub
            .contests(&access.organization.id)
            .map_err(|e| {
                tracing::error!("{e}");
                ContestError::Unavailable
            })?
            .into_iter()
            .find(|c| c.name == name);
        let notice_language = match input.notice_language {
            Language::Set(language) => language,
            Language::Keep => stored.as_ref().and_then(|c| c.notice_language.clone()),
        };
        let starts_at = match input.starts_at {
            OptionalTimestamp::Set(at) => at,
            OptionalTimestamp::Keep => stored.as_ref().and_then(|c| c.starts_at),
        };
        let ends_at = match input.ends_at {
            OptionalTimestamp::Set(at) => at,
            OptionalTimestamp::Keep => stored.as_ref().and_then(|c| c.ends_at),
        };
        hub.put_contest(
            &access.organization.id,
            &name,
            input.default_profile_id,
            input.rounds,
            notice_language,
            starts_at,
            ends_at,
        )?;
        hub.note(
            &access.organization.id,
            &access.account.email,
            format!("saved the contest {name}"),
            None,
        );
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(ContestError::Invalid(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(ContestError::Unavailable)) | Err(_) => unavailable(),
    }
}

pub(super) async fn remove_contest(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let removed = tokio::task::spawn_blocking(move || {
        let deleted = hub.delete_contest(&access.organization.id, &name)?;
        if deleted {
            let what = format!("deleted the contest {name}");
            hub.note(&access.organization.id, &access.account.email, what, None);
        }
        Ok::<_, StoreError>(deleted)
    })
    .await;
    match removed {
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such contest" })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

/// The CSV of names of a contest: for the page and the report, never a check.
pub(super) const MAX_NAMES_BODY_BYTES: usize = 256 * 1024;

pub(super) async fn save_names(
    State(hub): State<Arc<Hub>>,
    Path((slug, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Admin).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let Ok(text) = String::from_utf8(body.to_vec()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "the file is not UTF-8 text" })),
        )
            .into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let rows = hub.set_contest_names(&access.organization.id, &name, &text)?;
        // Only the count: the names are personal data and stay out of the activity log.
        let what = format!("saved {rows} names for the contest {name}");
        hub.note(&access.organization.id, &access.account.email, what, None);
        Ok(rows)
    })
    .await;
    match result {
        Ok(Ok(rows)) => Json(json!({ "rows": rows })).into_response(),
        Ok(Err(ContestError::Invalid(why))) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": why }))).into_response()
        }
        Ok(Err(ContestError::Unavailable)) | Err(_) => unavailable(),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Html,
    Json,
    Csv,
    Pdf,
}

/// The route of one report format.
pub(super) fn jury(format: Format) -> axum::routing::MethodRouter<Arc<Hub>> {
    axum::routing::get(
        move |State(hub): State<Arc<Hub>>,
              Path((slug, contest)): Path<(String, String)>,
              headers: HeaderMap| jury_response(hub, slug, contest, headers, format),
    )
}

async fn jury_response(
    hub: Arc<Hub>,
    slug: String,
    contest: String,
    headers: HeaderMap,
    format: Format,
) -> Response {
    let access = match require_in(&hub, &headers, slug, Role::Viewer).await {
        Ok(access) => access,
        Err(reason) => return denied(reason),
    };
    let org = access.organization;
    let slug = org.slug;
    let name = contest.clone();
    let account = access.account.email;
    let org_id = org.id.clone();
    let reader = Arc::clone(&hub);
    match tokio::task::spawn_blocking(move || hub.jury_report(&org.id, &contest)).await {
        Ok(Ok(Some(report))) => {
            // A jury report holds contestant data, so a download is a read worth a line.
            reader.note_access(
                &org_id,
                &account,
                format!("downloaded the jury report of {name}"),
                None,
            );
            let cache = [("cache-control", "private, no-store")];
            // The contest name in the file name, so downloads of two contests do not overwrite each other.
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let disposition =
                |ext: &str| format!("attachment; filename=\"jury-report-{safe}.{ext}\"");
            match format {
                Format::Html => {
                    (cache, super::Html(crate::report::html(&report, &slug))).into_response()
                }
                Format::Json => (
                    cache,
                    [("content-disposition", disposition("json"))],
                    Json(report),
                )
                    .into_response(),
                Format::Pdf => (
                    cache,
                    [
                        ("content-type", "application/pdf".to_owned()),
                        ("content-disposition", disposition("pdf")),
                    ],
                    crate::report::pdf(&report),
                )
                    .into_response(),
                Format::Csv => (
                    cache,
                    [
                        ("content-type", "text/csv; charset=utf-8".to_owned()),
                        ("content-disposition", disposition("csv")),
                    ],
                    crate::report::csv(&report),
                )
                    .into_response(),
            }
        }
        Ok(Ok(None)) => (StatusCode::NOT_FOUND, "The contest was not found.").into_response(),
        Ok(Err(error)) => {
            tracing::error!("{error}");
            unavailable()
        }
        Err(_) => unavailable(),
    }
}

#[derive(serde::Deserialize)]
pub(super) struct ModeQuery {
    lead: Option<i64>,
    grace: Option<i64>,
}

/// For the scaler: whether the Hub should run bigger now. 404 without a configured token, so the
/// route does not exist on a Hub that was not set up for it; 503 when a window is unknown.
pub(super) async fn contest_mode(
    State(hub): State<Arc<Hub>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let Some(expected) = hub.contest_mode_token.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let given = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !crate::source::secret_matches(given.as_bytes(), expected.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Parsed after the token check, so an unconfigured Hub answers 404 whatever the query says.
    let Ok(axum::extract::Query(query)) = axum::extract::Query::<ModeQuery>::try_from_uri(&uri)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Minutes, kept within a day so a typo cannot hold the Hub up for good.
    let minutes = |given: Option<i64>, default| {
        time::Duration::minutes(given.unwrap_or(default).clamp(0, 1440))
    };
    let (lead, grace) = (minutes(query.lead, 30), minutes(query.grace, 15));
    let warming = Arc::clone(&hub);
    let answer = tokio::task::spawn_blocking(move || hub.contest_mode(lead, grace)).await;
    // After the answer is made: the cache it reads fills for the next poll.
    drop(tokio::task::spawn_blocking(move || {
        warming.warm_all_rounds();
    }));
    let headers = [("cache-control", "no-store")];
    match answer {
        Ok(Ok(mode)) => (
            headers,
            Json(serde_json::json!({
                "up": mode.up,
                "until": mode.until.map(super::rfc3339),
                "next_start": mode.next_start.map(super::rfc3339),
            })),
        )
            .into_response(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, headers).into_response(),
    }
}
