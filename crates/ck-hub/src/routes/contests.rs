//! Contests of an organization: name, default profile and judge round.

use super::{
    Arc, Bytes, HeaderMap, Hub, IntoResponse, Json, Path, Response, Role, State, StatusCode,
    denied, json, require_in, unavailable,
};
use crate::contests::{ContestError, profile_window};
use crate::store::{Contest, Round, StoreError};

/// A contest is a name, a profile id and at most one round.
pub(super) const MAX_CONTEST_BODY_BYTES: usize = 16 * 1024;

#[derive(serde::Deserialize)]
struct ContestInput {
    default_profile_id: Option<String>,
    rounds: Vec<Round>,
    #[serde(default)]
    rehearsal: bool,
    /// Absent keeps the stored language, `null` clears it, a code sets it.
    #[serde(default)]
    notice_language: Language,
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
#[derive(serde::Serialize)]
struct Listed {
    #[serde(flatten)]
    contest: Contest,
    #[serde(skip_serializing_if = "Option::is_none")]
    admin_password: Option<String>,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    starts_at: Option<time::OffsetDateTime>,
    /// When its last round ends. The page stops notifying about the contest's sticks after it.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    ends_at: Option<time::OffsetDateTime>,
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
            let window = profile_window(hub.store.as_ref(), organization, &contest)?
                .or_else(|| hub.contest_round_window(&contest));
            Ok(Listed {
                contest,
                admin_password,
                starts_at: window.map(|window| window.start),
                ends_at: window.map(|window| window.end),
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
        let notice_language = match input.notice_language {
            Language::Set(language) => language,
            Language::Keep => hub
                .contests(&access.organization.id)
                .map_err(|e| {
                    tracing::error!("{e}");
                    ContestError::Unavailable
                })?
                .into_iter()
                .find(|c| c.name == name)
                .and_then(|c| c.notice_language),
        };
        hub.put_contest(
            &access.organization.id,
            &name,
            input.default_profile_id,
            input.rounds,
            input.rehearsal,
            notice_language,
        )?;
        let what = format!("saved the contest {name}");
        hub.note(&access.organization.id, &access.account.email, what, None);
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
enum Format {
    Html,
    Json,
    Csv,
    Pdf,
}

pub(super) async fn jury_csv(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    jury_response(hub, slug, contest, headers, Format::Csv).await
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
    match tokio::task::spawn_blocking(move || hub.jury_report(&org.id, &contest)).await {
        Ok(Ok(Some(report))) => {
            let cache = [("cache-control", "private, no-store")];
            match format {
                Format::Html => {
                    (cache, super::Html(crate::report::html(&report, &slug))).into_response()
                }
                Format::Json => (
                    cache,
                    [(
                        "content-disposition",
                        "attachment; filename=\"jury-report.json\"",
                    )],
                    Json(report),
                )
                    .into_response(),
                Format::Pdf => (
                    cache,
                    [
                        ("content-type", "application/pdf"),
                        (
                            "content-disposition",
                            "attachment; filename=\"jury-report.pdf\"",
                        ),
                    ],
                    crate::report::pdf(&report),
                )
                    .into_response(),
                Format::Csv => (
                    cache,
                    [
                        ("content-type", "text/csv; charset=utf-8"),
                        (
                            "content-disposition",
                            "attachment; filename=\"jury-report.csv\"",
                        ),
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

pub(super) async fn jury_html(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    jury_response(hub, slug, contest, headers, Format::Html).await
}

pub(super) async fn jury_pdf(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    jury_response(hub, slug, contest, headers, Format::Pdf).await
}

pub(super) async fn jury_json(
    State(hub): State<Arc<Hub>>,
    Path((slug, contest)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    jury_response(hub, slug, contest, headers, Format::Json).await
}
