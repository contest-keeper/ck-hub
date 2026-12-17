//! Deleting one contestant (W7 7.3): it removes exactly what the preview counts, needs the owner
//! and a fresh authenticator code, and leaves every other contestant, contest and organization.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ck_hub::{
    BlobError, Blobs, BoundHandle, CodeforcesError, Contest, Hub, Judge, JudgeKind,
    JudgeSubmission, MemoryBlobs, PasswordCost, Registry, Role, Round, RoundWindow, SecretBox,
    Store, router,
};
use ck_protocol::{Event, EventKind, FIRST_PREV_HASH, StickId, Token};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;
use crate::totp::totp_code;

const PASSWORD: &str = "correct horse battery";
const ROUND: u64 = 77;

fn t0() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time")
}

/// The contest ends at `t0`, two hours after it started.
struct Ends;

impl Judge for Ends {
    fn submissions_of(&self, _: u64, _: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        Ok(Vec::new())
    }

    fn round_of(&self, _: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        Ok(Some(RoundWindow {
            start: t0() - Duration::hours(2),
            end: t0(),
        }))
    }
}

/// Recording storage that can be made to fail its deletes.
#[derive(Default)]
struct Flaky {
    inner: MemoryBlobs,
    fail_delete: AtomicBool,
}

impl Blobs for Flaky {
    fn upload_storage_available(&self) -> bool {
        self.inner.upload_storage_available()
    }
    fn put_block(&self, blob: &str, block_id: &str, bytes: &[u8]) -> Result<(), BlobError> {
        self.inner.put_block(blob, block_id, bytes)
    }
    fn commit(&self, blob: &str, ids: &[String], content_type: &str) -> Result<(), BlobError> {
        self.inner.commit(blob, ids, content_type)
    }
    fn delete(&self, blob: &str) -> Result<(), BlobError> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(BlobError);
        }
        self.inner.delete(blob)
    }
    fn open(&self, blob: &str) -> Result<Box<dyn Read + Send>, BlobError> {
        self.inner.open(blob)
    }
    fn staged_blocks(
        &self,
        blob: &str,
    ) -> Result<std::collections::HashMap<String, u64>, BlobError> {
        self.inner.staged_blocks(blob)
    }
    fn committed_size(&self, blob: &str) -> Result<Option<u64>, BlobError> {
        self.inner.committed_size(blob)
    }
}

struct Setup {
    app: Router,
    hub: Arc<Hub>,
    store: Arc<TestCosmos>,
    blobs: Arc<Flaky>,
    now: Arc<Mutex<OffsetDateTime>>,
    orgs: [String; 2],
    owner_cookie: String,
    owner_secret: String,
}

/// `after_end`: how long after the end of the contest the Hub's clock stands.
fn setup(after_end: Duration) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let now = Arc::new(Mutex::new(t0() + after_end));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    let blobs = Arc::new(Flaky::default());
    let key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    let hub = Hub::new(
        Registry::empty(),
        store.clone() as Arc<dyn Store>,
        None,
        clock,
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    })
    .with_secret_key(SecretBox::from_base64(&key).expect("key"))
    .with_recordings(blobs.clone(), 30)
    .with_judge(Arc::new(Ends));
    // The data-recipient route answers only for a Hub that can wrap organization keys.
    #[cfg(feature = "cosmos-emulator")]
    let hub = hub.with_emulator_session_key(SecretBox::from_base64(&key).expect("key"));
    for email in [
        "owner@example.org",
        "admin@example.org",
        "other@example.org",
    ] {
        hub.create_user(email, PASSWORD).expect("user");
    }
    let a = hub
        .create_organization("rcpc", "RCPC", "owner@example.org")
        .expect("organization");
    let b = hub
        .create_organization("other", "Other", "other@example.org")
        .expect("organization");
    hub.add_member("rcpc", "admin@example.org", Role::Admin)
        .expect("admin");
    let hub = Arc::new(hub);
    let mut s = Setup {
        app: router(Arc::clone(&hub)),
        hub,
        store,
        blobs,
        now,
        orgs: [a.id, b.id],
        owner_cookie: String::new(),
        owner_secret: String::new(),
    };
    (s.owner_cookie, s.owner_secret) = s.enrol("owner@example.org");
    Some(s)
}

impl Setup {
    fn advance(&self) {
        *self.now.lock().expect("clock") += Duration::seconds(30);
    }

    /// Turns two-factor on for `email`; returns a session cookie and the secret.
    fn enrol(&self, email: &str) -> (String, String) {
        let (_, account) = self.hub.login(email, PASSWORD).expect("login");
        let begun = self.hub.totp_begin(&account).expect("begin");
        let first = totp_code(
            &begun.secret,
            self.now.lock().expect("clock").unix_timestamp(),
        );
        self.hub
            .totp_enable(&account, PASSWORD, &begun.pending, &first)
            .expect("enable");
        self.advance();
        let code = totp_code(
            &begun.secret,
            self.now.lock().expect("clock").unix_timestamp(),
        );
        let (token, _) = self
            .hub
            .login_with_code(email, PASSWORD, Some(&code))
            .expect("login with a code");
        (format!("ck_session={token}"), begun.secret)
    }

    /// A code nobody has used yet.
    fn code(&self, secret: &str) -> String {
        self.advance();
        totp_code(secret, self.now.lock().expect("clock").unix_timestamp())
    }

    fn contest(&self, org: usize, name: &str, rounds: &[u64]) {
        let rounds = rounds
            .iter()
            .map(|&round_id| Round {
                judge: JudgeKind::Codeforces,
                round_id,
            })
            .collect();
        self.store
            .put_contest(
                &self.orgs[org],
                &Contest {
                    name: name.to_owned(),
                    default_profile_id: None,
                    rounds,
                    notice_language: None,
                    starts_at: None,
                    ends_at: None,
                },
            )
            .expect("contest");
    }

    fn stick(&self, org: usize, id: &str, contest: &str) -> StickId {
        let stick_id = StickId::parse(id).expect("id");
        assert!(
            self.store
                .add_stick(
                    &self.orgs[org],
                    ck_hub::Stick {
                        sessions: ck_hub::StickSessions::default(),
                        stick_id: stick_id.clone(),
                        token: Token::new(format!("secret-of-{id}-{org}-0123456789")),
                        credential_scope: None,
                        retired_at: None,
                        archived_at: None,
                        delete_after: None,
                        deleted_at: None,
                        team: String::new(),
                        site: String::new(),
                        contest: contest.to_owned(),
                        machine_number: None,
                        created_by_user_id: None,
                    }
                )
                .expect("stick")
        );
        stick_id
    }

    /// Everything the preview counts for one contestant, plus things beside it that must stay.
    fn seed(&self, org: usize, stick: &StickId, handle: &str) {
        let org = &self.orgs[org];
        let inside = t0() - Duration::minutes(30);
        for (seq, kind, sent) in [
            (1, EventKind::Login, inside),
            (2, EventKind::SelfTest, inside + Duration::minutes(1)),
            (3, EventKind::Evidence, inside + Duration::minutes(2)),
            // Before the contest: not the contestant's records of it.
            (4, EventKind::Login, t0() - Duration::hours(3)),
        ] {
            self.store
                .append_event(
                    org,
                    Event {
                        stick_id: stick.clone(),
                        boot_id: "boot".into(),
                        seq,
                        prev_hash: FIRST_PREV_HASH.to_owned(),
                        sent_at: sent.into(),
                        kind,
                        payload: json!({ "username": handle }),
                    },
                    sent,
                    None,
                    false,
                )
                .expect("event");
        }
        for (id, kind, started, duration_s) in [
            ("video", ck_hub::Kind::Video, Some(inside), Some(60)),
            ("shot", ck_hub::Kind::Snapshot, Some(inside), None),
            ("unattributed", ck_hub::Kind::Snapshot, None, None),
        ] {
            let recording = ck_hub::Recording {
                id: format!("{stick}-{id}"),
                stick_id: stick.to_string(),
                file: format!("file-{id}"),
                kind,
                size: 1,
                sha256: ck_crypto::sha256_hex(b"x"),
                started_at: started,
                duration_s,
                next_chunk: 0,
                created_at: inside,
                completed_at: None,
                expires_at: None,
            };
            assert!(self.store.add_recording(org, &recording).expect("media"));
            let blob = recording.blob(org);
            self.blobs.put_block(&blob, "b0", b"x").expect("block");
            self.blobs
                .commit(&blob, &["b0".to_owned()], "video/mp4")
                .expect("commit");
        }
        self.store
            .add_organizer_note(
                org,
                stick,
                &ck_hub::OrganizerNote {
                    id: format!("note-{stick}"),
                    at: inside,
                    author: "organiser@example.org".into(),
                    text: "private".into(),
                    command_id: None,
                },
            )
            .expect("note");
        self.store
            .bound_handle(
                org,
                stick,
                "Round",
                Round {
                    judge: JudgeKind::Codeforces,
                    round_id: ROUND,
                },
                Some(&BoundHandle {
                    handle: handle.to_owned(),
                    at: inside,
                    source: EventKind::Login,
                }),
            )
            .expect("binding");
    }

    /// What is left of one contestant: events, recording ids, notes, whether bound, blobs.
    fn left(&self, org: usize, stick: &StickId) -> Value {
        let org = &self.orgs[org];
        let mut recordings: Vec<String> = self
            .store
            .recordings_of(org, stick, 100)
            .expect("recordings")
            .into_iter()
            .map(|r| r.id)
            .collect();
        recordings.sort();
        let blobs: Vec<String> = self
            .blobs
            .inner
            .names()
            .into_iter()
            .filter(|name| name.starts_with(&format!("{org}/{stick}/")))
            .collect();
        json!({
            "events": self.store.event_count(org, stick).expect("count"),
            "recordings": recordings,
            "blobs": blobs.len(),
            "notes": self.store.organizer_notes_of(org, stick, 100).expect("notes").len(),
            "bound": self.store.bound_handle(org, stick, "Round", Round {
                judge: JudgeKind::Codeforces, round_id: ROUND }, None).expect("bound").is_some(),
        })
    }

    fn entries(&self, org: usize) -> Vec<String> {
        self.store
            .activity_of(&self.orgs[org], 100)
            .expect("activity")
            .into_iter()
            .map(|entry| entry.what)
            .filter(|what| what.starts_with("deleted one contestant"))
            .collect()
    }

    async fn post(
        &self,
        path: &str,
        cookie: &str,
        code: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::post(path)
            .header("cookie", cookie)
            .header("content-type", "application/json");
        if let Some(code) = code {
            request = request.header("x-ck-totp", code);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).expect("request"))
            .await
            .expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn preview(&self, org: &str, contest: &str, body: Value) -> (StatusCode, Value) {
        let path = format!("/api/v1/orgs/{org}/contests/{contest}/contestant-deletion-preview");
        self.post(&path, &self.owner_cookie, None, body).await
    }

    /// The deletion by the owner with a fresh code.
    async fn delete(&self, org: &str, contest: &str, body: Value) -> (StatusCode, Value) {
        let code = self.code(&self.owner_secret);
        let path = format!("/api/v1/orgs/{org}/contests/{contest}/contestant-deletion");
        self.post(&path, &self.owner_cookie, Some(&code), body)
            .await
    }
}

/// Organization 0 holds the contestant `target` (handle `ana`), a second contestant `mate` in the
/// same contest, and `alien` in another contest. Organization 1 holds a contest of the same name
/// with a contestant of the same handle.
fn world(s: &Setup) -> [StickId; 4] {
    s.contest(0, "Round", &[ROUND]);
    s.contest(0, "Other", &[ROUND + 1]);
    s.contest(0, "Multi", &[ROUND, ROUND + 2]);
    s.contest(1, "Round", &[ROUND]);
    let target = s.stick(0, "target", "Round");
    let mate = s.stick(0, "mate", "Round");
    let alien = s.stick(0, "alien", "Other");
    let twin = s.stick(1, "twin", "Round");
    s.seed(0, &target, "ana");
    s.seed(0, &mate, "bob");
    s.seed(0, &alien, "cy");
    s.seed(1, &twin, "ana");
    [target, mate, alien, twin]
}

fn snapshot(s: &Setup, sticks: &[StickId; 4]) -> Value {
    json!([
        s.left(0, &sticks[1]),
        s.left(0, &sticks[2]),
        s.left(1, &sticks[3])
    ])
}

#[tokio::test]
async fn deletion_is_refused_without_the_owner_a_fresh_code_or_the_right_scope() {
    let Some(s) = setup(Duration::hours(25)) else {
        return;
    };
    let sticks = world(&s);
    let before = (s.left(0, &sticks[0]), snapshot(&s, &sticks));
    let path = "/api/v1/orgs/rcpc/contests/Round/contestant-deletion";
    let ana = json!({"handle": "ana"});
    // No code, a wrong code, and a code that was already used.
    assert_eq!(
        s.post(path, &s.owner_cookie, None, ana.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.post(path, &s.owner_cookie, Some("000000"), ana.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let used = s.code(&s.owner_secret);
    assert_eq!(
        s.post(
            path,
            &s.owner_cookie,
            Some(&used),
            json!({"handle": "nobody"})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.post(path, &s.owner_cookie, Some(&used), ana.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // An admin with two-factor on is not the owner.
    let (admin_cookie, admin_secret) = s.enrol("admin@example.org");
    let code = s.code(&admin_secret);
    assert_eq!(
        s.post(path, &admin_cookie, Some(&code), ana.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    // Another organization's slug, and a contest or stick that is not this one's.
    let (status, _) = s.delete("other", "Round", ana.clone()).await;
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{status}"
    );
    for (contest, body) in [
        ("Round", json!({"stick_id": "alien"})),
        ("Other", json!({"stick_id": "target"})),
        ("Other", ana.clone()),
        ("Missing", ana.clone()),
        ("Round", json!({"stick_id": "target", "handle": "ana"})),
    ] {
        let (status, _) = s.delete("rcpc", contest, body.clone()).await;
        assert!(status.is_client_error(), "{contest} {body}: {status}");
    }
    // Old records of several rounds cannot be attributed.
    s.stick(0, "multi", "Multi");
    assert_eq!(
        s.delete("rcpc", "Multi", json!({"stick_id": "multi"}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(before, (s.left(0, &sticks[0]), snapshot(&s, &sticks)));
    assert_eq!(s.entries(0).len() + s.entries(1).len(), 0);
}

#[tokio::test]
async fn a_contest_that_has_not_been_over_for_a_day_is_refused() {
    let Some(s) = setup(Duration::hours(23)) else {
        return;
    };
    let sticks = world(&s);
    let before = s.left(0, &sticks[0]);
    let (status, _) = s.delete("rcpc", "Round", json!({"handle": "ana"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(before, s.left(0, &sticks[0]));
}

#[tokio::test]
async fn deleting_a_contestant_removes_what_the_preview_counts_and_nothing_else() {
    let Some(s) = setup(Duration::hours(25)) else {
        return;
    };
    let sticks = world(&s);
    let others = snapshot(&s, &sticks);
    let (status, preview) = s.preview("rcpc", "Round", json!({"handle": "ANA"})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, done) = s.delete("rcpc", "Round", json!({"handle": "ANA"})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done, preview, "it deletes what the preview counted");
    assert_eq!(done["counts"]["events"], 1);
    assert_eq!(done["counts"]["roster_bindings"], 1);
    // The preview lists every kind the deletion covers, also with none.
    for kind in [
        "contest_names",
        "judge_submissions",
        "heartbeats",
        "boots",
        "offline_spans",
    ] {
        assert!(done["counts"].get(kind).is_some(), "{kind}: {done}");
    }
    // What the preview does not count stays: an event before the contest and a snapshot with no
    // capture time, with its file.
    assert_eq!(
        s.left(0, &sticks[0]),
        json!({"events": 1, "recordings": ["target-unattributed"], "blobs": 1, "notes": 0, "bound": false})
    );
    assert_eq!(others, snapshot(&s, &sticks));
    let entries = s.entries(0);
    assert_eq!(entries.len(), 1, "{entries:?}");
    for private in ["target", "ana", "ANA", "mate"] {
        assert!(!entries[0].contains(private), "{private}: {}", entries[0]);
    }
    assert!(entries[0].contains("events 1") && entries[0].contains("roster_bindings 1"));
    assert_eq!(s.entries(1).len(), 0);

    // Again: by the stick it finds nothing more and records nothing; by the handle the binding is
    // gone, so the contestant is not found.
    let (status, again) = s
        .delete("rcpc", "Round", json!({"stick_id": "target"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert!(
        again["counts"]
            .as_object()
            .is_some_and(|c| c.values().all(|v| v == 0))
    );
    assert_eq!(s.entries(0).len(), 1);
    assert_eq!(
        s.delete("rcpc", "Round", json!({"handle": "ana"})).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(others, snapshot(&s, &sticks));
}

#[tokio::test]
async fn a_failed_file_deletion_stops_the_run_and_a_retry_finishes_it() {
    let Some(s) = setup(Duration::hours(25)) else {
        return;
    };
    let sticks = world(&s);
    let others = snapshot(&s, &sticks);
    let (_, preview) = s.preview("rcpc", "Round", json!({"handle": "ana"})).await;
    s.blobs.fail_delete.store(true, Ordering::SeqCst);
    let (status, _) = s.delete("rcpc", "Round", json!({"handle": "ana"})).await;
    assert!(status.is_server_error(), "{status}");
    // The binding is still there, so the retry can find the contestant by the handle.
    assert_eq!(s.left(0, &sticks[0])["bound"], true);
    assert_eq!(s.left(0, &sticks[0])["blobs"], 3);
    s.blobs.fail_delete.store(false, Ordering::SeqCst);
    let (status, done) = s.delete("rcpc", "Round", json!({"handle": "ana"})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    // The failed run wrote its entry before it deleted anything, with everything the preview
    // counted; the retry then records what was left, so no deletion is without a record.
    let counts_of = |entry: &str| {
        let list = entry.rsplit_once(": ").expect("counts").1;
        list.split(", ")
            .map(|part| {
                let (kind, count) = part.rsplit_once(' ').expect("pair");
                (kind.to_owned(), count.parse::<u64>().expect("count"))
            })
            .collect::<std::collections::BTreeMap<String, u64>>()
    };
    let expected: std::collections::BTreeMap<String, u64> = preview["counts"]
        .as_object()
        .expect("counts")
        .iter()
        .filter(|(_, count)| count.as_u64() != Some(0))
        .map(|(kind, count)| (kind.clone(), count.as_u64().expect("number")))
        .collect();
    let entries = s.entries(0);
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(
        entries.iter().any(|entry| counts_of(entry) == expected),
        "{entries:?}"
    );
    assert_eq!(s.left(0, &sticks[0])["blobs"], 1);
    assert_eq!(others, snapshot(&s, &sticks));
}

#[cfg(feature = "cosmos-emulator")]
/// An evidence log of `stick` as a stick uploads it: one `age` line per item for the
/// organization's key, chained by hash, stored complete with its file.
async fn add_log(s: &Setup, org: usize, stick: &StickId, id: &str, at: &[OffsetDateTime]) {
    // Every log is written for the first organization's key: a log of the second one only has to
    // exist and be left alone.
    let response = s
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/orgs/rcpc/data-recipient")
                .header("cookie", &s.owner_cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    let found: Value = serde_json::from_slice(
        &response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes(),
    )
    .expect("recipient JSON");
    #[allow(deprecated)] // The settings contract returns a classic X25519 age recipient.
    let recipient: age::x25519::Recipient = found["data_recipient"]
        .as_str()
        .expect("recipient")
        .parse()
        .expect("age key");
    let mut prev = FIRST_PREV_HASH.to_owned();
    let mut lines = Vec::new();
    for at in at {
        let plain = json!({
            "prev_sha256": prev,
            "at": ck_protocol::Timestamp::from(*at),
            "kind": "note",
            "item": {},
        });
        let line = base64::engine::general_purpose::STANDARD
            .encode(age::encrypt(&recipient, plain.to_string().as_bytes()).expect("encrypt"));
        prev = ck_crypto::sha256_hex(line.as_bytes());
        lines.push(line);
    }
    let bytes = lines.join("\n").into_bytes();
    let recording = ck_hub::Recording {
        id: id.to_owned(),
        stick_id: stick.to_string(),
        file: format!("{id}.log"),
        kind: ck_hub::Kind::Log,
        size: bytes.len() as u64,
        sha256: ck_crypto::sha256_hex(&bytes),
        started_at: None,
        duration_s: None,
        next_chunk: 1,
        created_at: t0() + Duration::hours(30),
        completed_at: Some(t0() + Duration::hours(30)),
        expires_at: None,
    };
    let org = &s.orgs[org];
    assert!(s.store.add_recording(org, &recording).expect("log row"));
    let blob = recording.blob(org);
    s.blobs.put_block(&blob, "b0", &bytes).expect("block");
    s.blobs
        .commit(&blob, &["b0".to_owned()], "application/octet-stream")
        .expect("commit");
}

#[cfg(feature = "cosmos-emulator")]
#[tokio::test]
async fn an_evidence_log_wholly_inside_the_contest_goes_with_its_file_and_others_stay() {
    let Some(s) = setup(Duration::hours(25)) else {
        return;
    };
    let [target, mate, _, twin] = world(&s);
    let inside = [t0() - Duration::minutes(50), t0() - Duration::minutes(5)];
    let straddling = [t0() - Duration::hours(3), t0() - Duration::minutes(5)];
    add_log(&s, 0, &target, "target-log", &inside).await;
    add_log(&s, 0, &target, "target-straddle", &straddling).await;
    add_log(&s, 0, &mate, "mate-log", &inside).await;
    add_log(&s, 1, &twin, "twin-log", &inside).await;
    let (status, preview) = s.preview("rcpc", "Round", json!({"handle": "ana"})).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["counts"]["evidence_logs"], 1);
    let (status, done) = s.delete("rcpc", "Round", json!({"handle": "ana"})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done, preview);
    let present = |org: usize, stick: &StickId, id: &str| {
        s.store.recording(&s.orgs[org], id).expect("read").is_some()
            && s.blobs
                .open(&format!("{}/{stick}/{id}", s.orgs[org]))
                .is_ok()
    };
    assert!(!present(0, &target, "target-log"));
    assert!(
        s.store
            .recording(&s.orgs[0], "target-log")
            .unwrap()
            .is_none()
    );
    assert!(
        s.blobs
            .open(&format!("{}/{target}/target-log", s.orgs[0]))
            .is_err(),
        "the log blob is gone too"
    );
    assert!(present(0, &target, "target-straddle"));
    assert!(present(0, &mate, "mate-log"));
    assert!(present(1, &twin, "twin-log"));
}

#[tokio::test]
async fn nothing_is_deleted_when_the_audit_entry_cannot_be_kept() {
    let Some(s) = setup(Duration::hours(25)) else {
        return;
    };
    let sticks = world(&s);
    let before = (snapshot(&s, &sticks), s.left(0, &sticks[0]));
    s.store.hooks.fail_activity.store(true, Ordering::SeqCst);
    let (status, _) = s.delete("rcpc", "Round", json!({"handle": "ana"})).await;
    assert!(status.is_server_error(), "{status}");
    assert_eq!(before, (snapshot(&s, &sticks), s.left(0, &sticks[0])));
    assert_eq!(s.entries(0).len(), 0);
    // Once the entry can be kept, the same request deletes.
    s.store.hooks.fail_activity.store(false, Ordering::SeqCst);
    let (status, done) = s.delete("rcpc", "Round", json!({"handle": "ana"})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(s.entries(0).len(), 1);
}
