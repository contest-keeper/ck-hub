//! The HTTP side: turns requests into calls on the [`Hub`] and the Hub's answers into responses.

use std::io::Write;
use std::sync::{Arc, OnceLock};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_ENCODING,
    CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE, VARY,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use ck_protocol::{HEARTBEAT_PATH, SIGNATURE_HEADER, STICK_HEADER};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::accounts::{
    Access, AccessError, Account, LoginError, MIN_PASSWORD_LENGTH, SESSION_LIFETIME_HOURS,
};
use crate::commands::CommandError;
use crate::enrol::{EnrolError, EnrolmentSpec};
use crate::forge::{ForgeError, PairingError, PairingState};
use crate::hub::{Hub, Rejection};
use crate::invite::{AcceptError, InviteError, MemberError, StaffError};
use crate::profiles::{
    MAX_SETTINGS_BYTES, MAX_WALLPAPER_BYTES, ProfileError, ProfileInput, content_type,
};
use crate::recordings::{CHUNK_BYTES, RecordingError, UploadStatus};
use crate::register::{NewStick, RegisterError};
use crate::signing::SignError;
use crate::signup::{SignupError, TokenError};
use crate::store::{Membership, Role};

mod accounts;
mod activity;
mod commands;
mod contests;
mod dashboard_health;
mod docs;
mod downloads;
mod enrolment;
mod evidence;
mod notes;
mod organizations;
mod pause;
mod privacy;
mod profiles;
mod recordings;
mod reports;
mod retention;
mod sites;
mod status;
mod sticks;
mod terms;
mod totp;

use accounts::{
    SESSION_COOKIE, TokenBody, accepted_mail, bad_link, bad_request, forge_connect, forge_token,
    login, logout, me, no_mail, pairing_answer, pairing_poll, pairing_start, password_reset,
    password_reset_confirm, sign_up, verify_email,
};
use activity::activity_in;
use commands::{
    commands_of, one_command, send_batch_in, send_command_in, send_messages_in, thread_of,
};
use contests::{
    Format, MAX_CONTEST_BODY_BYTES, MAX_NAMES_BODY_BYTES, contest_mode, contests_of, jury,
    remove_contest, save_contest, save_names,
};
use downloads::{
    download_forge, download_forge_macos, download_image, download_source_offer, list_images,
};
use enrolment::{
    MAX_SIGN_REQUEST_BYTES, claim_enrolment, config_hash_in, config_signing_key, enrol,
    hardware_write_in, mint_code_in, sign_config_in,
};
use evidence::{evidence_of, evidence_timeline, upload_evidence};
use notes::{add_contest_note_in, add_note_in, contest_notes_of, notes_of};
use organizations::{
    accept_invitation, accept_own_invitation, data_recipient, invitations_of, invite, members_of,
    remove_member, revoke_invitation, set_member_role, staff_approve_account,
    staff_create_organization, staff_organizations, staff_pending_accounts,
};
use pause::{end_pause_in, start_contest_pause_in, start_pause_in};
use privacy::{MAX_PRIVACY_BODY_BYTES, privacy_notice_of, save_privacy_notice};
use profiles::{
    edit_profile_in, list_profiles, no_store, profile_in, profile_wallpaper, profile_wallpaper_in,
    profiles_in, read_profile, remove_profile, remove_profile_in, save_profile, save_profile_in,
    wifi_password_in,
};
use recordings::{
    complete_upload, download_recordings, put_chunk, recordings_of, start_upload, upload_status,
    view_recording, view_screenshot,
};
use reports::{event, heartbeat};
use retention::{MAX_RETENTION_BODY_BYTES, retention_of, save_retention};
use sites::{MAX_SITES_BODY_BYTES, allowed_sites_of, change_sites_in};
use sticks::{
    MAX_REGISTRY_BYTES, archive_stick, contest_submissions_of, delete_stick, devices_of,
    network_of, register_in, restore_stick, retire_credential_in, sticks_of, submissions_of,
};
#[allow(unused_imports)]
use totp::{require_totp, totp_begin, totp_disable, totp_enable};

pub(crate) use recordings::streamed;

/// The page organizers watch. It is one file with no outside resources, so it works on a network
/// with no internet.
const PAGE: &str = include_str!("../page/index.html");
const NOT_FOUND_PAGE: &str = include_str!("../page/not_found.html");
const THEME_JS: &str = include_str!("../page/theme.js");
const APP_JS: &str = include_str!("../page/app.js");
const APP_CSS: &str = include_str!("../page/app.css");
/// The Contest Keeper icon, the same file as the favicon of the website.
const LOGO_SVG: &str = include_str!("../page/logo.svg");
const JURY_REPORT_CSS: &str = include_str!("../page/jury-report.css");
/// The design handoff's tokens and components, and the fonts it names.
const CK_CSS: &str = include_str!("../page/ck.css");
const FONTS: [(&str, &[u8]); 4] = [
    (
        "inter-latin.woff2",
        include_bytes!("../page/fonts/inter-latin.woff2"),
    ),
    (
        "inter-latin-ext.woff2",
        include_bytes!("../page/fonts/inter-latin-ext.woff2"),
    ),
    (
        "jetbrains-mono-latin.woff2",
        include_bytes!("../page/fonts/jetbrains-mono-latin.woff2"),
    ),
    (
        "jetbrains-mono-latin-ext.woff2",
        include_bytes!("../page/fonts/jetbrains-mono-latin-ext.woff2"),
    ),
];

/// Where sticks send events. The stick's agent uses the same address.
pub(crate) const EVENTS_PATH: &str = "/api/v1/events";

/// The body limit of a report: only the events route may carry a large Devices report.
pub(crate) fn report_limit(events: bool) -> usize {
    if events {
        MAX_EVENT_BYTES
    } else {
        MAX_BODY_BYTES
    }
}

/// A heartbeat is a few hundred bytes. Anything much bigger is not one.
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;

/// Fits 128 devices with three 80-character UTF-8 fields each, leaving 96 KiB of the
/// Basic-tier Service Bus message quota for broker and request properties.
pub(crate) const MAX_EVENT_BYTES: usize = ck_protocol::MAX_DEVICES_EVENT_BYTES;

/// Reserve the larger envelope for device inventories. Every body still needs its signature.
pub(crate) fn event_body_fits(body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Kind {
        kind: ck_protocol::EventKind,
    }

    body.len() <= MAX_BODY_BYTES
        || (body.len() <= MAX_EVENT_BYTES
            && serde_json::from_slice::<Kind>(body)
                .is_ok_and(|event| event.kind == ck_protocol::EventKind::Devices))
}

/// Every address the Hub answers, in one list.
#[allow(clippy::too_many_lines)]
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/healthz", get(healthz))
        .route(crate::status::PROBES_ROUTE, get(status::dependency))
        .route(
            crate::status::INCIDENTS_ROUTE,
            axum::routing::put(status::authorize_incidents),
        )
        .route("/assets/i18n.js", get(i18n_js))
        .route("/assets/theme.js", get(theme_js))
        .route("/assets/app.js", get(app_js))
        .route("/assets/jury-report.css", get(jury_report_css))
        .route("/assets/app.css", get(app_css))
        .route("/assets/ck.css", get(ck_css))
        .route("/favicon.svg", get(logo_svg))
        .route("/robots.txt", get(robots_txt))
        .route("/assets/fonts/{name}", get(font))
        .route("/forge/connect", get(page))
        .route("/code", get(page))
        .route("/sticks", get(page))
        .route("/room", get(page))
        .route("/health", get(page))
        .route("/history", get(page))
        .route("/attention", get(page))
        .route("/api/v1/orgs/{slug}/health", get(dashboard_health::health))
        .route("/messages", get(page))
        .route("/actions", get(page))
        .route("/contests", get(page))
        .route("/profiles", get(page))
        .route("/setup", get(page))
        .route("/people", get(page))
        .route("/download/forge", get(download_forge))
        .route("/download/forge/macos", get(download_forge_macos))
        .route("/download/image", get(page))
        .route("/download/image/{id}", get(download_image))
        .route(
            "/download/image/{id}/source-offer",
            get(download_source_offer),
        )
        .route("/api/v1/contest-mode", get(contest_mode))
        .route("/api/v1/images", get(list_images))
        .route(ck_protocol::SESSION_PATH, post(reports::stick_session))
        .route(HEARTBEAT_PATH, post(heartbeat))
        .route(
            EVENTS_PATH,
            post(event).layer(DefaultBodyLimit::max(MAX_EVENT_BYTES)),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks",
            get(sticks_of)
                .post(register_in)
                .layer(DefaultBodyLimit::max(MAX_REGISTRY_BYTES)),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/credential",
            delete(retire_credential_in),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/archive",
            post(archive_stick),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/restore",
            post(restore_stick),
        )
        .route("/api/v1/orgs/{slug}/sticks/{id}", delete(delete_stick))
        .route(
            "/api/v1/orgs/{slug}/invitations",
            get(invitations_of).post(invite),
        )
        .route(
            "/api/v1/orgs/{slug}/invitations/{id}",
            delete(revoke_invitation),
        )
        .route("/api/v1/orgs/{slug}/activity", get(activity_in))
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/commands",
            get(commands_of).post(send_command_in),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/notes",
            get(notes_of).post(add_note_in),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/notes",
            get(contest_notes_of).post(add_contest_note_in),
        )
        .route("/api/v1/orgs/{slug}/sticks/{id}/evidence", get(evidence_of))
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/evidence/timeline",
            get(evidence_timeline),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/evidence/{file}",
            axum::routing::put(upload_evidence),
        )
        .route("/api/v1/orgs/{slug}/sticks/{id}/messages", get(thread_of))
        .route("/api/v1/orgs/{slug}/messages", post(send_messages_in))
        .route("/api/v1/orgs/{slug}/batches", post(send_batch_in))
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/pause",
            post(start_pause_in).delete(end_pause_in),
        )
        .route("/api/v1/orgs/{slug}/pauses", post(start_contest_pause_in))
        .route(
            "/api/v1/orgs/{slug}/commands/{command_id}",
            get(one_command),
        )
        .route("/api/v1/recordings", post(start_upload))
        .route("/api/v1/recordings/{id}", get(upload_status))
        .route(
            "/api/v1/recordings/{id}/chunks/{index}",
            axum::routing::put(put_chunk),
        )
        .route("/api/v1/recordings/{id}/complete", post(complete_upload))
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/recordings",
            get(recordings_of),
        )
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/recordings/archive",
            get(download_recordings),
        )
        .route(
            "/api/v1/orgs/{slug}/recordings/{recording_id}/view",
            get(view_recording),
        )
        .route(
            "/api/v1/orgs/{slug}/commands/{command_id}/screenshot",
            get(view_screenshot),
        )
        .route("/api/v1/config-signing-key", get(config_signing_key))
        .route("/api/v1/orgs/{slug}/data-recipient", get(data_recipient))
        .route(
            "/api/v1/orgs/{slug}/config-signatures",
            post(sign_config_in).layer(DefaultBodyLimit::max(MAX_SIGN_REQUEST_BYTES)),
        )
        .route("/api/v1/orgs/{slug}/config-hashes", post(config_hash_in))
        .route(
            "/api/v1/orgs/{slug}/hardware-writes",
            post(hardware_write_in),
        )
        .route("/api/v1/orgs/{slug}/enrolment-codes", post(mint_code_in))
        .route("/api/v1/enrol", post(enrol))
        .route("/api/v1/enrol/claim", post(claim_enrolment))
        .route(
            "/api/v1/orgs/{slug}/sticks/{id}/submissions",
            get(submissions_of),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/submissions",
            get(contest_submissions_of),
        )
        .route(
            "/api/v1/orgs/{slug}/allowed-sites",
            get(allowed_sites_of)
                .post(change_sites_in)
                .layer(DefaultBodyLimit::max(MAX_SITES_BODY_BYTES)),
        )
        // `{contest}` above is a judge's round number; here it is the contest's name.
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/contestant-deletion-preview",
            post(retention::contestant_preview).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/contestant-dispute-export",
            post(retention::contestant_dispute_export).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/contestant-deletion",
            post(retention::delete_contestant).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/api/v1/orgs/{slug}/contests", get(contests_of))
        .route(
            "/api/v1/orgs/{slug}/docs",
            get(docs::catalog)
                .post(docs::start)
                .layer(DefaultBodyLimit::max(docs::METADATA_BYTES)),
        )
        .route(
            "/api/v1/orgs/{slug}/docs/file",
            post(docs::upload_file).layer(DefaultBodyLimit::max(12 * 1024 * 1024)),
        )
        .route(
            "/api/v1/orgs/{slug}/docs/{id}/chunks/{index}",
            axum::routing::put(docs::put_block),
        )
        .route(
            "/api/v1/orgs/{slug}/docs/{id}/download",
            get(docs::download_catalog),
        )
        .route(
            "/api/v1/orgs/{slug}/docs/{id}/preview",
            get(docs::preview_catalog),
        )
        .route(
            "/api/v1/orgs/{slug}/docs/{id}/complete",
            post(docs::complete),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/docs",
            get(docs::picks)
                .put(docs::save_picks)
                .layer(DefaultBodyLimit::max(docs::METADATA_BYTES)),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/docs/{id}",
            get(docs::download),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/report",
            jury(Format::Html),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/report.json",
            jury(Format::Json),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/report.csv",
            jury(Format::Csv),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{contest}/report.pdf",
            jury(Format::Pdf),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{name}/names",
            axum::routing::put(save_names).layer(DefaultBodyLimit::max(MAX_NAMES_BODY_BYTES)),
        )
        .route(
            "/api/v1/orgs/{slug}/contests/{name}",
            axum::routing::put(save_contest)
                .layer(DefaultBodyLimit::max(MAX_CONTEST_BODY_BYTES))
                .delete(remove_contest),
        )
        .route(
            "/api/v1/orgs/{slug}/retention",
            get(retention_of)
                .put(save_retention)
                .layer(DefaultBodyLimit::max(MAX_RETENTION_BODY_BYTES)),
        )
        .route(
            "/api/v1/orgs/{slug}/terms",
            get(terms::terms_of)
                .post(terms::accept_terms)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/orgs/{slug}/privacy-notice",
            get(privacy_notice_of)
                .put(save_privacy_notice)
                .layer(DefaultBodyLimit::max(MAX_PRIVACY_BODY_BYTES)),
        )
        .route("/api/v1/orgs/{slug}/sticks/{id}/network", get(network_of))
        .route("/api/v1/orgs/{slug}/sticks/{id}/devices", get(devices_of))
        .route("/api/v1/orgs/{slug}/members", get(members_of))
        .route(
            "/api/v1/orgs/{slug}/members/{user_id}",
            delete(remove_member).patch(set_member_role),
        )
        .route("/api/v1/invitations/accept", post(accept_invitation))
        .route(
            "/api/v1/invitations/{id}/accept",
            post(accept_own_invitation),
        )
        .route(
            "/api/v1/staff/organizations",
            get(staff_organizations).post(staff_create_organization),
        )
        .route("/api/v1/staff/accounts", get(staff_pending_accounts))
        .route(
            "/api/v1/staff/accounts/{id}/approve",
            post(staff_approve_account),
        )
        .route("/api/v1/login", post(login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/me", get(me))
        .route("/api/v1/totp/begin", post(totp_begin))
        .route("/api/v1/totp/enable", post(totp_enable))
        .route("/api/v1/totp/disable", post(totp_disable))
        .route("/api/v1/forge/connect", post(forge_connect))
        .route("/api/v1/forge/token", post(forge_token))
        .route("/api/v1/forge/pairings", post(pairing_start))
        .route("/api/v1/forge/pairings/poll", post(pairing_poll))
        .route("/api/v1/forge/pairings/answer", post(pairing_answer))
        .route("/api/v1/orgs/{slug}/profiles", get(profiles_in))
        .route(
            "/api/v1/orgs/{slug}/profiles/{id}",
            get(profile_in)
                .put(save_profile_in)
                .delete(remove_profile_in),
        )
        .route(
            "/api/v1/orgs/{slug}/profiles/{id}/wallpaper",
            get(profile_wallpaper_in),
        )
        .route(
            "/api/v1/orgs/{slug}/profiles/{id}/wifi-password",
            get(wifi_password_in).layer(axum::middleware::map_response(no_store)),
        )
        .route(
            "/api/v1/orgs/{slug}/profiles/{id}/settings",
            axum::routing::put(edit_profile_in)
                .layer(DefaultBodyLimit::max(MAX_SETTINGS_BYTES + 4096)),
        )
        .route("/api/v1/profiles", get(list_profiles))
        .route(
            "/api/v1/profiles/{id}",
            get(read_profile).put(save_profile).delete(remove_profile),
        )
        .route("/api/v1/profiles/{id}/wallpaper", get(profile_wallpaper))
        .route("/api/v1/register", post(sign_up))
        .route("/api/v1/verify-email", post(verify_email))
        .route("/api/v1/password-reset", post(password_reset))
        .route(
            "/api/v1/password-reset/confirm",
            post(password_reset_confirm),
        )
        .fallback(unknown_address)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn(crate::csrf::guard))
        .layer(axum::middleware::from_fn(crate::i18n::translate_errors))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&hub),
            crate::source::layer,
        ))
        .layer(axum::middleware::map_response(security_headers))
        .with_state(hub)
}

/// The page loads its own script and style from this server and talks only to it, so nothing else
/// may load (no inline script or style either), and no other site may put it in a frame.
async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    // A route that serves a file on its own sets a policy for it; every other answer gets the page's.
    if !headers.contains_key("content-security-policy") {
        headers.insert(
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self' data:; \
             img-src 'self'; media-src 'self'; connect-src 'self'; frame-ancestors 'none'"
                .parse()
                .expect("a valid header"),
        );
    }
    // An organiser dashboard behind a sign-in: no search engine should list it.
    headers.insert("x-robots-tag", "noindex, nofollow".parse().expect("valid"));
    headers.insert("x-content-type-options", "nosniff".parse().expect("valid"));
    headers.insert("x-frame-options", "DENY".parse().expect("valid"));
    // Not `no-referrer`: browsers then send `Origin: null` on some POSTs, which the CSRF check refuses.
    headers.insert(
        "referrer-policy",
        "strict-origin-when-cross-origin".parse().expect("valid"),
    );
    // A browser that has seen the Hub once never asks it over plain HTTP again, where the first
    // request could be answered by someone else. Browsers ignore this on plain HTTP itself.
    headers.insert(
        "strict-transport-security",
        "max-age=31536000".parse().expect("valid"),
    );
    response
}

async fn page(State(hub): State<Arc<Hub>>) -> impl IntoResponse {
    let legal = legal_nav(hub.legal_url.as_deref());
    (
        [(CACHE_CONTROL, "no-store")],
        Html(versioned(PAGE).replace("<!--legal-links-->", &legal)),
    )
}

/// The links to the privacy notice and the terms, or nothing while they are not published.
fn legal_nav(base: Option<&str>) -> String {
    let Some(base) = base else {
        return String::new();
    };
    // `link_base` refuses quotes and angle brackets, which leaves `&` to escape.
    let base = base.replace('&', "&amp;");
    let link = |page: &str, label: &str| {
        format!(
            "<a class=\"ck-link\" href=\"{base}/{page}/\" target=\"_blank\" rel=\"noopener\">{label}</a>"
        )
    };
    format!(
        "<nav class=\"hub-legal\" aria-label=\"Legal\">{}{}</nav>",
        link("privacy", "Privacy notice"),
        link("terms", "Terms")
    )
}

/// An address the Hub does not know. A person who opened a page gets a page; the API and every
/// request that is not a plain page view keep the bare `404`.
async fn unknown_address(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    let api = uri.path() == "/api" || uri.path().starts_with("/api/");
    if api || !(method == axum::http::Method::GET || method == axum::http::Method::HEAD) {
        return StatusCode::NOT_FOUND.into_response();
    }
    not_found_page()
}

/// The page for a person who followed a link to something that is not there.
fn not_found_page() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(CACHE_CONTROL, "no-store")],
        Html(versioned(NOT_FOUND_PAGE)),
    )
        .into_response()
}

/// For the readiness probe only: whether the database answers. Liveness stays on `/`, so a
/// database outage takes the Hub out of rotation instead of making Azure restart it in a loop.
async fn healthz(State(hub): State<Arc<Hub>>) -> impl IntoResponse {
    let ready = tokio::task::spawn_blocking(move || hub.store_ready())
        .await
        .unwrap_or(false);
    let (status, text) = if ready {
        (StatusCode::OK, "ok")
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the database does not answer",
        )
    };
    (status, [(CACHE_CONTROL, "no-store")], text)
}

async fn theme_js(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(
        &headers,
        query.as_deref(),
        "text/javascript; charset=utf-8",
        THEME_JS,
        &GZ,
    )
}

async fn i18n_js(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(
        &headers,
        query.as_deref(),
        "text/javascript; charset=utf-8",
        crate::i18n::script(),
        &GZ,
    )
}

async fn app_js(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(
        &headers,
        query.as_deref(),
        "text/javascript; charset=utf-8",
        APP_JS,
        &GZ,
    )
}

async fn robots_txt() -> impl IntoResponse {
    (
        [
            (CONTENT_TYPE, "text/plain; charset=utf-8"),
            (CACHE_CONTROL, "public, max-age=86400"),
        ],
        "User-agent: *\nDisallow: /\n",
    )
}

async fn jury_report_css(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(
        &headers,
        query.as_deref(),
        "text/css; charset=utf-8",
        JURY_REPORT_CSS,
        &GZ,
    )
}

async fn app_css(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(
        &headers,
        query.as_deref(),
        "text/css; charset=utf-8",
        APP_CSS,
        &GZ,
    )
}

async fn ck_css(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(
        &headers,
        query.as_deref(),
        "text/css; charset=utf-8",
        CK_CSS,
        &GZ,
    )
}

async fn logo_svg(headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    static GZ: OnceLock<Bytes> = OnceLock::new();
    asset(&headers, query.as_deref(), "image/svg+xml", LOGO_SVG, &GZ)
}

/// One of the four font files the stylesheet names; any other name is not found.
async fn font(Path(name): Path<String>) -> Response {
    match FONTS.iter().find(|(file, _)| *file == name) {
        Some((_, bytes)) => (
            [
                (CONTENT_TYPE, "font/woff2"),
                (CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            *bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Fingerprint of the page files. The page names its files with it (`?v=`), so a file can be kept
/// for a year and a new build still gets fresh ones.
pub(crate) fn asset_version() -> &'static str {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| {
        let mut hash = Sha256::new();
        for file in [THEME_JS, APP_JS, APP_CSS, CK_CSS, LOGO_SVG, JURY_REPORT_CSS] {
            hash.update(file.as_bytes());
        }
        hash.update(crate::i18n::script().as_bytes());
        let digest = hash.finalize();
        format!(
            "{:016x}",
            u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"))
        )
    })
}

fn versioned(html: &str) -> String {
    html.replace("?v=@v", &format!("?v={}", asset_version()))
}

/// A file of the page: kept by the browser for a year, and sent gzipped to a browser that accepts
/// it. Compressed once, on first use. Only these files are compressed, never the page or an API
/// answer, which can carry tokens next to text a visitor chose (BREACH).
fn asset(
    request: &HeaderMap,
    query: Option<&str>,
    content_type: &'static str,
    body: &'static str,
    gzipped: &'static OnceLock<Bytes>,
) -> Response {
    let accepts = request
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| {
            let mut parts = coding.split(';');
            parts
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("gzip"))
                && parts.all(|param| {
                    let param = param.trim().to_ascii_lowercase();
                    param
                        .strip_prefix("q=")
                        .is_none_or(|q| q.parse::<f32>().is_ok_and(|q| q > 0.0))
                })
        });
    // Only a request that names this build's files is kept for a year; an old or missing `?v=`
    // (a stale page, a rolling deploy, the browser's own favicon request) must be asked again.
    let current = query.is_some_and(|q| {
        q.split('&')
            .any(|pair| pair == format!("v={}", asset_version()))
    });
    let cache = if current {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let headers = [
        (CONTENT_TYPE, content_type),
        (CACHE_CONTROL, cache),
        (VARY, "Accept-Encoding"),
    ];
    if !accepts {
        return (headers, body).into_response();
    }
    let packed = gzipped.get_or_init(|| {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(body.as_bytes()).expect("write to memory");
        Bytes::from(gz.finish().expect("finish in memory"))
    });
    (headers, [(CONTENT_ENCODING, "gzip")], packed.clone()).into_response()
}

/// The stick keeps what it could not send and tries again later.
fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "the Hub cannot keep or read its data right now",
    )
        .into_response()
}

/// The stick id and the signature, as owned text so they can move to the blocking thread.
pub(crate) fn session_headers(headers: &HeaderMap) -> crate::stick_sessions::SessionHeaders {
    crate::stick_sessions::SessionHeaders::read(|name| {
        headers
            .get(name)
            .map(|value| value.to_str().unwrap_or_default().to_owned())
    })
}

fn auth_headers(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    (get(STICK_HEADER), get(SIGNATURE_HEADER))
}

fn error_text(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "error": text }))).into_response()
}

/// Runs `work` with the session cookie's token on a thread where blocking is fine. No cookie is a 401.
async fn with_session<T: Send + 'static>(
    hub: Arc<Hub>,
    headers: &HeaderMap,
    work: impl FnOnce(&Hub, &str) -> T + Send + 'static,
) -> Result<T, Denied> {
    let Some(token) = session_token(headers) else {
        return Err(denied_for(&AccessError::Unauthorized));
    };
    tokio::task::spawn_blocking(move || work(&hub, &token))
        .await
        .map_err(|_| denied_for(&AccessError::Unavailable))
}

/// The cookie that carries a session. `HttpOnly` keeps scripts from reading it, `SameSite=Strict`
/// keeps other sites from using it, and `Secure` keeps it off plain HTTP, so run the Hub behind HTTPS.
fn session_cookie(token: &str, max_age_seconds: i64) -> String {
    format!(
        "{SESSION_COOKIE}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={max_age_seconds}"
    )
}

/// The session of the request: the browser's cookie, or the bearer token Keeper Forge sends.
fn session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(bearer) = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
    {
        return Some(bearer.to_owned());
    }
    let cookies = headers.get(COOKIE)?.to_str().ok()?;
    cookies
        .split(';')
        .filter_map(|cookie| {
            cookie
                .trim()
                .strip_prefix(SESSION_COOKIE)?
                .strip_prefix('=')
        })
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

/// A time as the page and the admin tool read it: UTC, like 2026-11-12T10:00:00Z.
fn rfc3339(at: time::OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .format(&time::format_description::well_known::Rfc3339)
        .expect("a stored time formats")
}

/// Why a request was not allowed: the status to answer with and a short text.
type Denied = (StatusCode, &'static str);

fn denied(denied: Denied) -> Response {
    (denied.0, Json(json!({ "error": denied.1 }))).into_response()
}

fn denied_for(reason: &AccessError) -> Denied {
    match reason {
        AccessError::Unauthorized => (StatusCode::UNAUTHORIZED, "Please log in first."),
        AccessError::NotFound => (StatusCode::NOT_FOUND, "The organization was not found."),
        AccessError::Forbidden => (
            StatusCode::FORBIDDEN,
            "Your role does not permit this action.",
        ),
        AccessError::Ambiguous => (
            StatusCode::CONFLICT,
            "You belong to several organizations. Please use /api/v1/orgs/{slug}/...",
        ),
        AccessError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the Hub cannot read its data right now",
        ),
    }
}

/// For the profile routes, which have no organization in the address: the caller's access to the only organization they belong to: 401 when there is no valid
/// session, 404 when there is none, 409 when there are several, 403 when the role is not enough,
/// 503 when the data cannot be read.
async fn require(hub: &Arc<Hub>, headers: &HeaderMap, needed: Role) -> Result<Access, Denied> {
    let Some(token) = session_token(headers) else {
        return Err(denied_for(&AccessError::Unauthorized));
    };
    let hub = Arc::clone(hub);
    match tokio::task::spawn_blocking(move || hub.access_sole(&token, needed)).await {
        Ok(result) => result.map_err(|reason| denied_for(&reason)),
        Err(_) => Err(denied_for(&AccessError::Unavailable)),
    }
}

/// The caller's access to the organization named in the address.
async fn require_in(
    hub: &Arc<Hub>,
    headers: &HeaderMap,
    slug: String,
    needed: Role,
) -> Result<Access, Denied> {
    let Some(token) = session_token(headers) else {
        return Err(denied_for(&AccessError::Unauthorized));
    };
    let hub = Arc::clone(hub);
    match tokio::task::spawn_blocking(move || hub.access(&token, &slug, needed)).await {
        Ok(result) => result.map_err(|reason| denied_for(&reason)),
        Err(_) => Err(denied_for(&AccessError::Unavailable)),
    }
}
