//! Retention (W7 7.2): the daily job deletes what is past the organization's retention and nothing
//! inside it, skips held contests and contests whose end is not known, and the setting is refused
//! when it is wrong or not an owner's.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ck_hub::{
    AzureBlobs, BlobError, Blobs, CodeforcesError, Contest, Download, Hub, Judge, JudgeKind,
    JudgeSubmission, MemoryBlobs, ParticipantsOutcome, ParticipantsRead, PasswordCost,
    RefusalCounts, RefusalReason, Registry, Round, RoundWindow, Store, router,
};
use ck_protocol::{
    Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus, RecordingMode,
    StickId, Token,
};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha1::Sha1;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;

const PASSWORD: &str = "correct horse battery";
const ROUND: u64 = 77;

fn now() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time")
}

/// The first moment kept at the default 90 days: a document made then is inside the retention.
fn cutoff() -> OffsetDateTime {
    now() - Duration::days(90)
}

const PAST: Duration = Duration::microseconds(-1);
const INSIDE: Duration = Duration::microseconds(1);

/// A judge that says when the round ends.
struct Ends(OffsetDateTime);

impl Judge for Ends {
    fn submissions_of(&self, _: u64, _: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        Ok(Vec::new())
    }

    fn round_of(&self, _: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        Ok(Some(RoundWindow {
            start: self.0 - Duration::hours(2),
            end: self.0,
        }))
    }
}

struct Setup {
    /// Seconds the Hub's clock runs ahead of `now()`.
    skew: Arc<AtomicI64>,
    hub: Arc<Hub>,
    store: Arc<TestCosmos>,
    app: Router,
    org: String,
}

fn setup(judge: Option<Arc<dyn Judge>>) -> Option<Setup> {
    setup_configured(judge, |hub| hub)
}

fn setup_configured(
    judge: Option<Arc<dyn Judge>>,
    configure: impl FnOnce(Hub) -> Hub,
) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let skew = Arc::new(AtomicI64::new(0));
    let clock = {
        let skew = Arc::clone(&skew);
        Box::new(move || now() + Duration::seconds(skew.load(Ordering::SeqCst)))
    };
    let mut hub = Hub::new(
        Registry::empty(),
        Arc::clone(&store) as Arc<dyn Store>,
        None,
        clock,
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    if let Some(judge) = judge {
        hub = hub.with_judge(judge);
    }
    let key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    let hub = configure(hub.with_secret_key(ck_hub::SecretBox::from_base64(&key).expect("key")));
    hub.create_user("owner@example.org", PASSWORD)
        .expect("owner");
    let org = hub
        .create_organization("rcpc", "RCPC", "owner@example.org")
        .expect("organization");
    let hub = Arc::new(hub);
    Some(Setup {
        skew,
        app: router(Arc::clone(&hub)),
        org: org.id,
        hub,
        store,
    })
}

fn heartbeat(stick: &str) -> Heartbeat {
    Heartbeat {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: "boot-1".to_owned(),
        seq: 1,
        sent_at: now().into(),
        uptime_s: 10,
        hostname: "pc".to_owned(),
        image_version: "1".to_owned(),
        config_sha256: "0".repeat(64),
        team: "A".to_owned(),
        site: "Lab".to_owned(),
        recording: RecorderStatus {
            mode: RecordingMode::Off,
            state: RecorderState::Off,
        },
        screen_unlock: false,
        screenshot: false,
        recording_control: false,
        allowed_sites_sha256: None,
        firewall: None,
        identity_required: None,
        event_head: None,
        config_trust: None,
        connectivity: None,
        capabilities: Vec::new(),
        contest_window_sha256: None,
        queue: None,
        protection: None,
        clock_offset_ms: None,
        devices_sha256: None,
        battery: None,
    }
}

impl Setup {
    fn add_stick(&self, id: &str, contest: &str) -> StickId {
        let stick_id = StickId::parse(id).expect("id");
        assert!(
            self.store
                .add_stick(
                    &self.org,
                    ck_hub::Stick {
                        sessions: ck_hub::StickSessions::default(),
                        stick_id: stick_id.clone(),
                        token: Token::new(format!("secret-of-{id}-0123456789")),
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

    fn contest(&self, name: &str, round: Option<u64>) {
        self.store
            .put_contest(
                &self.org,
                &Contest {
                    name: name.to_owned(),
                    default_profile_id: None,
                    rounds: round
                        .map(|round_id| {
                            vec![Round {
                                judge: JudgeKind::Codeforces,
                                round_id,
                            }]
                        })
                        .unwrap_or_default(),
                    notice_language: None,
                    starts_at: None,
                    ends_at: None,
                },
            )
            .expect("contest");
    }

    /// One document of every kind the job deletes, all made at `at`.
    fn seed(&self, stick: &StickId, at: OffsetDateTime) {
        let org = &self.org;
        self.store
            .record_heartbeat(org, heartbeat(stick.as_str()), at)
            .expect("heartbeat");
        let event = Event {
            stick_id: stick.clone(),
            boot_id: "boot-1".to_owned(),
            seq: 1,
            prev_hash: FIRST_PREV_HASH.to_owned(),
            sent_at: at.into(),
            kind: EventKind::Login,
            payload: json!({ "username": "ana" }),
        };
        self.store
            .append_event(org, event, at, None, false)
            .expect("event");
        let mut counts = RefusalCounts::default();
        counts.add(RefusalReason::Replay, 1);
        self.store
            .add_refusals(org, stick, at, counts)
            .expect("refusals");
    }

    /// Judge data of the round, made at `at`.
    fn seed_recording(&self, stick: &StickId, at: OffsetDateTime) {
        let recording = ck_hub::Recording {
            id: format!("rec-{stick}"),
            stick_id: stick.to_string(),
            file: "screen.mkv".to_owned(),
            kind: ck_hub::Kind::Video,
            size: 7,
            sha256: ck_crypto::sha256_hex(b"fixture"),
            started_at: Some(at),
            duration_s: None,
            next_chunk: 1,
            created_at: at,
            completed_at: Some(at),
            expires_at: None,
        };
        assert!(
            self.store
                .add_recording(&self.org, &recording)
                .expect("row")
        );
    }

    fn seed_judge(&self, round: u64, at: OffsetDateTime) {
        let row = JudgeSubmission {
            submission_id: Some(1),
            contest_id: round,
            handles: vec!["ana".to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: at,
        };
        self.store
            .add_judge_submissions(&self.org, "codeforces", &[row], at)
            .expect("submission");
        self.store
            .put_participants_read(
                &self.org,
                &ParticipantsRead {
                    judge: JudgeKind::Codeforces,
                    contest_id: round,
                    last_success_at: None,
                    read_at: at,
                    outcome: ParticipantsOutcome::Known,
                },
            )
            .expect("participants");
    }

    /// How many documents of each kind seeded for `stick` and `round` are left.
    fn left(&self, stick: &StickId, round: u64) -> [usize; 5] {
        let org = &self.org;
        let epoch = OffsetDateTime::UNIX_EPOCH;
        [
            usize::try_from(self.store.event_count(org, stick).expect("count")).expect("fits"),
            self.store
                .boot_spans(org, stick, epoch)
                .expect("boots")
                .len(),
            usize::from(self.store.last_heartbeat(org, stick).expect("hb").is_some()),
            self.store
                .judge_submissions(org, "codeforces", round)
                .expect("submissions")
                .len(),
            usize::from(
                self.store
                    .participants_read(org, JudgeKind::Codeforces, round)
                    .expect("participants")
                    .is_some(),
            ),
        ]
    }

    async fn call(
        &self,
        method: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri("/api/v1/orgs/rcpc/retention");
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let body = body.map_or_else(Body::empty, |b| {
            request = std::mem::take(&mut request).header("content-type", "application/json");
            Body::from(b.to_string())
        });
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).expect("request"))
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

    fn cookie(&self, email: &str) -> String {
        if self.hub.login(email, PASSWORD).is_err() {
            self.hub.create_user(email, PASSWORD).expect("user");
        }
        format!(
            "ck_session={}",
            self.hub.login(email, PASSWORD).expect("login").0
        )
    }
}

#[test]
fn what_is_one_microsecond_past_the_cutoff_goes_with_a_record_that_only_counts() {
    let Some(s) = setup(None) else { return };
    let stick = s.add_stick("stick-a", "");
    s.seed(&stick, cutoff() + PAST);
    s.seed_judge(ROUND, cutoff() + PAST);
    assert_eq!(s.left(&stick, ROUND), [1, 1, 1, 1, 1]);
    // Another organization's data is untouched.
    let other = s
        .store
        .create_organization("other", "Other")
        .expect("org")
        .expect("new");
    let theirs = StickId::parse("stick-z").expect("id");
    s.store
        .record_heartbeat(&other.id, heartbeat("stick-z"), cutoff() + PAST)
        .expect("heartbeat");

    let deleted = s.hub.run_retention().expect("run");

    assert_eq!(s.left(&stick, ROUND), [0; 5]);
    assert!(deleted > 0);
    assert!(
        s.store
            .last_heartbeat(&other.id, &theirs)
            .expect("hb")
            .is_some()
    );
    let (_, records) = s.hub.retention_of(&s.org).expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].days, 90);
    let counts: Vec<_> = records[0]
        .counts
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    assert_eq!(
        counts,
        [
            ("boots", 1),
            ("events", 1),
            ("heartbeats", 1),
            ("judge_submissions", 1),
            ("participants", 1),
            ("refusals", 1)
        ]
    );
    // Run again: nothing is left, so nothing is counted twice.
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.hub.retention_of(&s.org).expect("records").1.len(), 1);
}

#[test]
fn a_sticks_disk_record_and_expected_config_go_with_its_old_data() {
    let Some(s) = setup(None) else { return };
    let stick = s.add_stick("stick-a", "");
    let disk = ck_hub::Hardware {
        fingerprint: "ab".repeat(32),
        serial_hint: "1234".to_owned(),
    };
    let at = cutoff() + PAST;
    s.store
        .record_hardware_write(&s.org, &disk, Some(&stick), at)
        .expect("disk");
    s.store
        .record_expected_config(&s.org, &stick, &"cd".repeat(32), at)
        .expect("config");

    s.hub.run_retention().expect("run");

    assert_eq!(s.store.hardware(&s.org).expect("disks").len(), 0);
    assert_eq!(s.store.expected_configs(&s.org).expect("configs").len(), 0);
    let (_, records) = s.hub.retention_of(&s.org).expect("records");
    assert_eq!(records[0].counts["device_config"], 1);
    assert_eq!(records[0].counts["device_hardware"], 1);

    // Inside the retention both stay.
    let inside = cutoff() + INSIDE;
    s.store
        .record_hardware_write(&s.org, &disk, Some(&stick), inside)
        .expect("disk");
    s.store
        .record_expected_config(&s.org, &stick, &"cd".repeat(32), inside)
        .expect("config");
    s.hub.run_retention().expect("run");
    assert_eq!(s.store.hardware(&s.org).expect("disks").len(), 1);
    assert_eq!(s.store.expected_configs(&s.org).expect("configs").len(), 1);
}

#[test]
fn nothing_inside_the_retention_is_deleted() {
    let Some(s) = setup(None) else { return };
    let stick = s.add_stick("stick-a", "");
    // Exactly at the cutoff and just inside it.
    s.seed(&stick, cutoff());
    s.seed_judge(ROUND, cutoff() + INSIDE);
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.left(&stick, ROUND), [1, 1, 1, 1, 1]);
    assert_eq!(s.hub.retention_of(&s.org).expect("records").1.len(), 0);
}

#[test]
fn an_old_organizer_note_goes_with_its_stick_data_and_a_new_one_stays() {
    let Some(s) = setup(None) else { return };
    let stick = s.add_stick("stick-a", "");
    for (id, at) in [
        ("old-note", cutoff() - Duration::seconds(1)),
        ("new-note", cutoff() + INSIDE),
    ] {
        let note = ck_hub::OrganizerNote {
            id: id.into(),
            at,
            author: "organiser@example.org".into(),
            text: id.into(),
            command_id: None,
        };
        s.store
            .add_organizer_note(&s.org, &stick, &note)
            .expect("note");
    }
    assert_eq!(s.hub.run_retention().expect("run"), 1);
    let left = s
        .store
        .organizer_notes_of(&s.org, &stick, 10)
        .expect("notes");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "new-note");
}

#[test]
fn a_contest_whose_end_is_unknown_keeps_its_old_data() {
    // No judge is configured, as after a restart: the round's end cannot be known.
    let Some(s) = setup(None) else { return };
    s.contest("Spring", Some(ROUND));
    let stick = s.add_stick("stick-a", "Spring");
    s.seed(&stick, cutoff() + PAST);
    s.seed_judge(ROUND, cutoff() + PAST);
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.left(&stick, ROUND), [1, 1, 1, 1, 1]);
}

#[test]
fn a_contest_that_ended_inside_the_retention_keeps_old_documents_and_one_that_ended_before_loses_them()
 {
    // The round ended one day inside the retention, the old documents are older than the cutoff.
    let Some(s) = setup(Some(Arc::new(Ends(cutoff() + Duration::days(1))))) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let stick = s.add_stick("stick-a", "Spring");
    s.seed(&stick, cutoff() + PAST);
    s.seed_judge(ROUND, cutoff() + PAST);
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.left(&stick, ROUND), [1, 1, 1, 1, 1]);

    // The same, with a round that ended a day before the cutoff.
    let Some(s) = setup(Some(Arc::new(Ends(cutoff() - Duration::days(1))))) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let stick = s.add_stick("stick-a", "Spring");
    s.seed(&stick, cutoff() + PAST);
    s.seed_judge(ROUND, cutoff() + PAST);
    s.hub.run_retention().expect("run");
    assert_eq!(s.left(&stick, ROUND), [0; 5]);
}

#[test]
fn a_held_contest_is_skipped_until_the_hold_is_lifted() {
    let Some(s) = setup(Some(Arc::new(Ends(cutoff() - Duration::days(1))))) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let stick = s.add_stick("stick-a", "Spring");
    s.seed(&stick, cutoff() + PAST);
    s.seed_judge(ROUND, cutoff() + PAST);
    s.hub
        .set_retention(&s.org, 90, vec!["Spring".to_owned()])
        .expect("hold");
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.left(&stick, ROUND), [1, 1, 1, 1, 1]);
    s.hub.set_retention(&s.org, 90, Vec::new()).expect("lift");
    assert!(s.hub.run_retention().expect("run") > 0);
    assert_eq!(s.left(&stick, ROUND), [0; 5]);
}

#[test]
fn a_hold_set_while_the_run_is_under_way_keeps_the_sticks_it_has_not_reached() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(cutoff() - Duration::days(1)))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let at = cutoff() + PAST;
    let sticks = ["stick-a", "stick-b"].map(|id| {
        let stick = s.add_stick(id, "Spring");
        s.seed(&stick, at);
        s.seed_recording(&stick, at);
        stick
    });
    // The first stick's recording goes, and at that moment the owner holds the contest.
    let (hub, org) = (Arc::clone(&s.hub), s.org.clone());
    *blobs.on_delete.lock().expect("hook") = Some(Box::new(move || {
        hub.set_retention(&org, 90, vec!["Spring".to_owned()])
            .expect("hold");
    }));
    s.hub.run_retention().expect("run");
    let kept: Vec<_> = sticks
        .iter()
        .map(|stick| {
            let recordings = s.store.recordings_of(&s.org, stick, 10).expect("rows");
            (s.left(stick, ROUND)[0], recordings.len())
        })
        .collect();
    assert_eq!(
        kept.iter().filter(|left| **left == (1, 1)).count(),
        1,
        "{kept:?}"
    );
    assert_eq!(
        kept.iter().filter(|left| **left == (0, 0)).count(),
        1,
        "{kept:?}"
    );
}

#[test]
fn a_shorter_period_set_while_the_run_is_under_way_waits_for_the_next_run() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(cutoff() - Duration::days(1)))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let sticks = ["stick-a", "stick-b"].map(|id| {
        let stick = s.add_stick(id, "Spring");
        s.seed(&stick, cutoff() + INSIDE);
        s.seed_recording(&stick, cutoff() + PAST);
        stick
    });
    // The first stick's recording goes, and at that moment the owner shortens the period.
    let (hub, org) = (Arc::clone(&s.hub), s.org.clone());
    *blobs.on_delete.lock().expect("hook") = Some(Box::new(move || {
        hub.set_retention(&org, 30, Vec::new()).expect("shorter");
    }));
    let events = || sticks.each_ref().map(|stick| s.left(stick, ROUND)[0]);
    s.hub.run_retention().expect("run");
    assert_eq!(events(), [1, 1]);
    s.hub.run_retention().expect("next run");
    assert_eq!(events(), [0, 0]);
}

#[test]
fn a_stick_moved_out_of_a_held_contest_keeps_the_data_of_that_contest() {
    let Some(s) = setup(Some(Arc::new(Ends(cutoff() - Duration::days(1))))) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    // The stick no longer names the held contest, so its own age rule would delete these.
    let stick = s.add_stick("stick-a", "");
    s.seed(&stick, cutoff() - Duration::days(1) - Duration::hours(1));
    s.hub
        .set_retention(&s.org, 90, vec!["Spring".to_owned()])
        .expect("hold");
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.left(&stick, ROUND)[..3], [1, 1, 1]);
}

#[test]
fn a_shorter_period_does_not_lift_a_hold() {
    let Some(s) = setup(Some(Arc::new(Ends(cutoff() - Duration::days(1))))) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let stick = s.add_stick("stick-a", "Spring");
    s.seed(&stick, now() - Duration::days(200));
    s.seed_judge(ROUND, now() - Duration::days(200));
    s.hub
        .set_retention(&s.org, 30, vec!["Spring".to_owned()])
        .expect("hold");
    assert_eq!(s.hub.run_retention().expect("run"), 0);
    assert_eq!(s.left(&stick, ROUND), [1, 1, 1, 1, 1]);
}

#[test]
fn a_run_stops_at_the_limit() {
    let Some(s) = setup(None) else { return };
    let stick = s.add_stick("stick-a", "");
    s.seed(&stick, cutoff() + PAST);
    // `delete_stick_data_before` is what the cap reaches: asked for 2 of 3 kinds, it deletes 2.
    let counts = s
        .store
        .delete_stick_data_before(&s.org, &stick, cutoff(), 2)
        .expect("delete");
    assert_eq!(counts.values().sum::<u64>(), 2);
}

#[tokio::test]
async fn the_setting_is_refused_when_wrong_or_not_an_owners() {
    let Some(s) = setup(None) else { return };
    let owner = s.cookie("owner@example.org");
    let (status, body) = s.call("GET", Some(&owner), None).await;
    assert_eq!((status, body["days"].clone()), (StatusCode::OK, json!(90)));
    for days in [29, 366] {
        let (status, _) = s
            .call(
                "PUT",
                Some(&owner),
                Some(json!({"days": days, "holds": []})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{days} days");
    }
    // A request without `holds` must not lift them.
    let (status, _) = s.call("PUT", Some(&owner), Some(json!({"days": 60}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = s
        .call(
            "PUT",
            Some(&owner),
            Some(json!({"days": 60, "holds": [""]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(s.hub.retention_of(&s.org).expect("read").0.days, 90);

    let viewer = s.cookie("viewer@example.org");
    s.hub
        .add_member("rcpc", "viewer@example.org", ck_hub::Role::Viewer)
        .expect("member");
    let (status, _) = s
        .call("PUT", Some(&viewer), Some(json!({"days": 60, "holds": []})))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let stranger = s.cookie("stranger@example.org");
    let (status, _) = s
        .call(
            "PUT",
            Some(&stranger),
            Some(json!({"days": 60, "holds": []})),
        )
        .await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
        "{status}"
    );
    let (status, _) = s
        .call("PUT", None, Some(json!({"days": 60, "holds": []})))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = s
        .call(
            "PUT",
            Some(&owner),
            Some(json!({"days": 60, "holds": ["Spring", "Spring"]})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = s.call("GET", Some(&owner), None).await;
    assert_eq!(
        (body["days"].clone(), body["holds"].clone()),
        (json!(60), json!(["Spring"]))
    );
}

async fn preview(
    s: &Setup,
    org: &str,
    contest: &str,
    cookie: Option<&str>,
    input: Value,
) -> (StatusCode, Value) {
    contestant_request(
        s,
        org,
        contest,
        "contestant-deletion-preview",
        cookie,
        input,
    )
    .await
}

async fn contestant_request(
    s: &Setup,
    org: &str,
    contest: &str,
    action: &str,
    cookie: Option<&str>,
    input: Value,
) -> (StatusCode, Value) {
    let path = format!("/api/v1/orgs/{org}/contests/{contest}/{action}");
    let mut request = Request::post(path).header("content-type", "application/json");
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let response = s
        .app
        .clone()
        .oneshot(
            request
                .body(Body::from(input.to_string()))
                .expect("request"),
        )
        .await
        .expect("preview");
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// One account with two-factor on: its session and its authenticator secret.
struct Exporter {
    email: String,
    cookie: String,
    secret: Vec<u8>,
}

fn base32_decode(text: &str) -> Vec<u8> {
    let (mut out, mut buffer, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in text.bytes() {
        let value = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            .iter()
            .position(|&a| a == c)
            .and_then(|at| u32::try_from(at).ok())
            .expect("base32");
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from(buffer >> bits).expect("a byte"));
            buffer &= (1 << bits) - 1;
        }
    }
    out
}

impl Setup {
    /// The code the authenticator shows at the Hub's clock; each call moves the clock to a new
    /// 30-second step first, because a code is accepted once.
    fn fresh_code(&self, secret: &[u8]) -> String {
        self.skew.fetch_add(30, Ordering::SeqCst);
        let at = (now() + Duration::seconds(self.skew.load(Ordering::SeqCst))).unix_timestamp();
        let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("key");
        mac.update(&u64::try_from(at / 30).expect("step").to_be_bytes());
        let digest = mac.finalize().into_bytes();
        let at = usize::from(digest[19] & 15);
        let word =
            u32::from_be_bytes(digest[at..at + 4].try_into().expect("four bytes")) & 0x7fff_ffff;
        format!("{:06}", word % 1_000_000)
    }

    async fn post(
        &self,
        uri: &str,
        cookie: Option<&str>,
        code: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value, Option<String>) {
        let mut request = Request::post(uri).header("content-type", "application/json");
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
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
        let set = response.headers().get("set-cookie").map(|value| {
            value
                .to_str()
                .expect("text")
                .split(';')
                .next()
                .expect("cookie")
                .to_owned()
        });
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            set,
        )
    }

    /// Turns two-factor on for `email` (made if new) and signs in again with a code.
    async fn two_factor(&self, email: &str) -> Exporter {
        let cookie = self.cookie(email);
        let (status, begun, _) = self
            .post("/api/v1/totp/begin", Some(&cookie), None, json!({}))
            .await;
        assert_eq!(status, StatusCode::OK, "{begun}");
        let secret = base32_decode(begun["secret"].as_str().expect("secret"));
        let code = self.fresh_code(&secret);
        let body = json!({"password": PASSWORD, "pending": begun["pending"], "code": code});
        let (status, answer, _) = self
            .post("/api/v1/totp/enable", Some(&cookie), None, body)
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let code = self.fresh_code(&secret);
        let body = json!({"email": email, "password": PASSWORD, "code": code});
        let (status, answer, set) = self.post("/api/v1/login", None, None, body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        Exporter {
            email: email.to_owned(),
            cookie: set.expect("session"),
            secret,
        }
    }
}

impl Exporter {
    async fn export(&self, s: &Setup, org: &str, input: Value) -> (StatusCode, Value) {
        let code = s.fresh_code(&self.secret);
        let uri = format!("/api/v1/orgs/{org}/contests/Round/contestant-dispute-export");
        let (status, body, _) = s.post(&uri, Some(&self.cookie), Some(&code), input).await;
        (status, body)
    }
}

fn bind_preview(s: &Setup, stick: &StickId, handle: &str, at: OffsetDateTime) {
    s.store
        .bound_handle(
            &s.org,
            stick,
            "Round",
            Round {
                judge: JudgeKind::Codeforces,
                round_id: ROUND,
            },
            Some(&ck_hub::BoundHandle {
                handle: handle.to_owned(),
                at,
                source: EventKind::Login,
            }),
        )
        .expect("binding");
}

#[tokio::test]
async fn contestant_preview_counts_only_the_requested_org_contest_and_stick() {
    let Some(s) = setup(Some(Arc::new(Ends(now())))) else {
        return;
    };
    s.contest("Round", Some(ROUND));
    s.contest("Other", Some(ROUND + 1));
    let target = s.add_stick("target", "Round");
    let unrelated = s.add_stick("other", "Other");
    let in_round = now() - Duration::minutes(30);
    let at_start = now() - Duration::hours(2);
    bind_preview(&s, &target, "fixture-owner", in_round);
    s.seed(&unrelated, in_round);
    for (seq, sent, received, kind) in [
        (1, in_round, in_round, EventKind::Login),
        (2, at_start, at_start, EventKind::SelfTest),
        (
            3,
            in_round,
            now() + Duration::seconds(1),
            EventKind::Evidence,
        ),
        (4, now(), now(), EventKind::Login),
        (
            5,
            at_start - Duration::seconds(1),
            in_round,
            EventKind::Login,
        ),
    ] {
        preview_event(&s, &target, seq, sent, received, kind);
    }
    preview_media(&s, &target, now());
    s.store
        .add_organizer_note(
            &s.org,
            &target,
            &ck_hub::OrganizerNote {
                id: "fixture-note".into(),
                at: in_round,
                author: "fixture-organizer@example.org".into(),
                text: "private note contents".into(),
                command_id: None,
            },
        )
        .expect("note");
    let owner = s.cookie("owner@example.org");
    let settings = json!({"handle": "FIXTURE-OWNER"});
    let (status, data) = preview(&s, "rcpc", "Round", Some(&owner), settings).await;
    assert_eq!(status, StatusCode::OK);
    let counts = &data["counts"];
    assert_eq!(counts["events"], 1);
    assert_eq!(counts["evidence_refs"], 1);
    assert_eq!(counts["self_test_results"], 1);
    assert_eq!(counts["organizer_notes"], 1);
    assert_eq!(counts["recording_uploads"], 1);
    assert_eq!(counts["screenshot_uploads"], 1);
    assert_eq!(counts["roster_bindings"], 1);
    let rendered = data.to_string();
    for fragment in ["target", "fixture-owner", "private", "fixture-organizer"] {
        assert!(!rendered.contains(fragment), "{fragment}");
    }
    let (status, by_stick) = preview(
        &s,
        "rcpc",
        "Round",
        Some(&owner),
        json!({"stick_id": "target"}),
    )
    .await;
    assert_eq!((status, by_stick), (StatusCode::OK, data));
    assert_eq!(
        preview(
            &s,
            "rcpc",
            "Round",
            Some(&owner),
            json!({"stick_id": "other"})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_preview_kept_data(&s, &target, in_round);
}

fn assert_preview_kept_data(s: &Setup, target: &StickId, in_round: OffsetDateTime) {
    assert_eq!(
        s.store.event_count(&s.org, target).expect("still present"),
        5
    );
    assert_eq!(
        s.store.deletion_records(&s.org, 1).expect("deletions"),
        Vec::<ck_hub::DeletionRecord>::new()
    );
    let bound = s
        .store
        .bound_handle(
            &s.org,
            target,
            "Round",
            Round {
                judge: JudgeKind::Codeforces,
                round_id: ROUND,
            },
            None,
        )
        .expect("read binding")
        .expect("binding");
    assert_eq!(bound.handle, "fixture-owner");
    assert_eq!(bound.at, in_round);
}

#[tokio::test]
async fn contestant_preview_refuses_missing_ambiguous_and_foreign_identities() {
    let Some(s) = setup(Some(Arc::new(Ends(now())))) else {
        return;
    };
    s.contest("Round", Some(ROUND));
    let target = s.add_stick("target", "Round");
    let duplicate = s.add_stick("duplicate", "Round");
    let in_round = now() - Duration::minutes(30);
    bind_preview(&s, &target, "fixture-owner", in_round);
    bind_preview(&s, &duplicate, "FIXTURE-owner", in_round);
    let owner = s.cookie("owner@example.org");
    let viewer = s.cookie("viewer@example.org");
    s.hub
        .add_member("rcpc", "viewer@example.org", ck_hub::Role::Viewer)
        .expect("viewer");
    let outsider = s.cookie("outsider@example.org");
    s.hub
        .create_organization("foreign", "Foreign", "outsider@example.org")
        .expect("foreign");
    let owner2 = s.two_factor("owner@example.org").await;
    let viewer2 = s.two_factor("viewer@example.org").await;
    let outsider2 = s.two_factor("outsider@example.org").await;
    let select = json!({"handle": "fixture-owner"});
    for (org, auth, input, status) in [
        (
            "rcpc",
            Some(owner.as_str()),
            select.clone(),
            StatusCode::CONFLICT,
        ),
        (
            "rcpc",
            Some(owner.as_str()),
            json!({"handle": "unknown"}),
            StatusCode::NOT_FOUND,
        ),
        (
            "rcpc",
            Some(owner.as_str()),
            json!({}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "rcpc",
            Some(owner.as_str()),
            json!({"stick_id": "target", "handle": "fixture-owner"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "rcpc",
            Some(viewer.as_str()),
            select.clone(),
            StatusCode::FORBIDDEN,
        ),
        (
            "rcpc",
            Some(outsider.as_str()),
            select.clone(),
            StatusCode::NOT_FOUND,
        ),
        (
            "foreign",
            Some(outsider.as_str()),
            json!({"stick_id": "target"}),
            StatusCode::NOT_FOUND,
        ),
        ("rcpc", None, select, StatusCode::UNAUTHORIZED),
    ] {
        // Turning two-factor on ended the first sessions, so the signed-in ones are used.
        let signed = [
            (&owner, &owner2),
            (&viewer, &viewer2),
            (&outsider, &outsider2),
        ]
        .into_iter()
        .find(|(plain, _)| Some(plain.as_str()) == auth)
        .map(|(_, strong)| strong);
        let cookie = signed.map(|person| person.cookie.as_str()).or(auth);
        assert_eq!(
            preview(&s, org, "Round", cookie, input.clone()).await.0,
            status
        );
        // The export route asks for a code first, so each person signs in with one.
        let strong = [
            (&owner, &owner2),
            (&viewer, &viewer2),
            (&outsider, &outsider2),
        ]
        .into_iter()
        .find(|(plain, _)| Some(plain.as_str()) == auth)
        .map(|(_, strong)| strong);
        let exported = match strong {
            Some(person) => person.export(&s, org, input).await.0,
            None => {
                contestant_request(&s, org, "Round", "contestant-dispute-export", auth, input)
                    .await
                    .0
            }
        };
        assert_eq!(exported, status);
    }
}

struct DisputeBlobs {
    memory: MemoryBlobs,
    signer: AzureBlobs,
    /// How many of the next deletes fail.
    fail_deletes: AtomicU32,
    fail_blocks: AtomicBool,
    /// Runs once, at the next delete.
    on_delete: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

fn dispute_blobs() -> Arc<DisputeBlobs> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).expect("fixture key");
    let key = base64::engine::general_purpose::STANDARD.encode(random);
    Arc::new(DisputeBlobs {
        memory: MemoryBlobs::default(),
        signer: AzureBlobs::new(
            Download::new("fixturestorage", "recordings", &key).expect("fixture signer"),
        ),
        fail_deletes: AtomicU32::new(0),
        fail_blocks: AtomicBool::new(false),
        on_delete: Mutex::new(None),
    })
}

impl Blobs for DisputeBlobs {
    fn upload_storage_available(&self) -> bool {
        true
    }

    fn put_block(&self, name: &str, id: &str, bytes: &[u8]) -> Result<(), BlobError> {
        if self.fail_blocks.load(Ordering::SeqCst) {
            return Err(BlobError);
        }
        self.memory.put_block(name, id, bytes)
    }

    fn commit(&self, name: &str, ids: &[String], content_type: &str) -> Result<(), BlobError> {
        self.memory.commit(name, ids, content_type)
    }

    fn delete(&self, name: &str) -> Result<(), BlobError> {
        let hook = self.on_delete.lock().expect("hook").take();
        if let Some(hook) = hook {
            hook();
        }
        if self
            .fail_deletes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err(BlobError);
        }
        self.memory.delete(name)
    }

    fn open(&self, name: &str) -> Result<Box<dyn Read + Send>, BlobError> {
        self.memory.open(name)
    }

    fn attachment_link(
        &self,
        name: &str,
        disposition: &str,
        at: OffsetDateTime,
    ) -> Result<Option<String>, BlobError> {
        self.signer.attachment_link(name, disposition, at)
    }

    fn staged_blocks(&self, name: &str) -> Result<HashMap<String, u64>, BlobError> {
        self.memory.staged_blocks(name)
    }

    fn committed_size(&self, name: &str) -> Result<Option<u64>, BlobError> {
        self.memory.committed_size(name)
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One contestant's story, in order.
async fn dispute_archive_contains_only_verified_contestant_evidence() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(now()))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    s.contest("Round", Some(ROUND));
    s.contest("Other", Some(ROUND + 1));
    let target = s.add_stick("target", "Round");
    let other = s.add_stick("other", "Other");
    let in_round = now() - Duration::minutes(30);
    let start = now() - Duration::hours(2);
    bind_preview(&s, &target, "fixture-owner", in_round);
    for (stick, seq, at) in [
        (&target, 1, start),
        (&target, 2, start - Duration::microseconds(1)),
        (&target, 3, now()),
        (&other, 1, in_round),
    ] {
        preview_event(&s, stick, seq, at, at, EventKind::Name);
    }
    let pic = b"\xff\xd8\xff\xe0 fixture screenshot";
    for (stick, name, kind, at, duration, bytes) in [
        (
            &target,
            "inside",
            ck_hub::Kind::Snapshot,
            in_round,
            None,
            pic.as_slice(),
        ),
        (
            &target,
            "before",
            ck_hub::Kind::Snapshot,
            start - Duration::seconds(1),
            None,
            pic.as_slice(),
        ),
        (
            &target,
            "straddles",
            ck_hub::Kind::Video,
            now() - Duration::seconds(1),
            Some(2),
            b"outside video".as_slice(),
        ),
        (
            &other,
            "other-media",
            ck_hub::Kind::Snapshot,
            in_round,
            None,
            pic.as_slice(),
        ),
    ] {
        let recording = ck_hub::Recording {
            id: name.into(),
            stick_id: stick.to_string(),
            file: format!("{name}.bin"),
            kind,
            size: u64::try_from(bytes.len()).expect("size"),
            sha256: ck_crypto::sha256_hex(bytes),
            started_at: Some(at),
            duration_s: duration,
            next_chunk: 1,
            created_at: at,
            completed_at: Some(at),
            expires_at: None,
        };
        let path = recording.blob(&s.org);
        let block = ck_hub::block_id(0);
        blobs
            .put_block(&path, &block, bytes)
            .expect("fixture block");
        blobs
            .commit(&path, &[block], "application/octet-stream")
            .expect("fixture media");
        assert!(
            s.store
                .add_recording(&s.org, &recording)
                .expect("media row")
        );
    }
    for (stick, at, name) in [
        (&target, in_round, "selected note"),
        (&target, now(), "after note"),
        (&other, in_round, "other note"),
    ] {
        s.store
            .add_organizer_note(
                &s.org,
                stick,
                &ck_hub::OrganizerNote {
                    id: name.into(),
                    at,
                    author: "fixture-organizer@example.org".into(),
                    text: name.into(),
                    command_id: None,
                },
            )
            .expect("note");
    }
    let owner = s.two_factor("owner@example.org").await;
    let (status, data) = owner
        .export(&s, "rcpc", json!({"handle": "FIXTURE-OWNER"}))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let url = data["url"].as_str().expect("signed link");
    let (blob, query) = url
        .strip_prefix("https://fixturestorage.blob.core.windows.net/recordings/")
        .and_then(|path| path.split_once('?'))
        .expect("recordings attachment");
    assert!(query.split('&').any(|pair| pair == "sp=r"));
    let ends = (now() + Duration::seconds(s.skew.load(Ordering::SeqCst)) + Duration::minutes(5))
        .format(&time::format_description::well_known::Rfc3339)
        .expect("expiry")
        .replace(':', "%3A");
    assert!(query.split('&').any(|pair| pair == format!("se={ends}")));
    assert!(query.contains("rscc=private%2C%20no-store"));

    let bytes = blobs.memory.get(blob).expect("committed ZIP");
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).expect("valid ZIP");
    assert_eq!(zip.len(), 5);
    let media = zip
        .file_names()
        .flatten()
        .find(|name| name.starts_with("media/"))
        .expect("media entry")
        .into_owned();
    let mut contents = Vec::new();
    zip.by_name(&media)
        .expect("photo")
        .read_to_end(&mut contents)
        .expect("photo bytes");
    assert_eq!(contents, pic);
    let events: Value =
        serde_json::from_reader(zip.by_name("events.json").expect("events")).expect("event JSON");
    assert_eq!(events.as_array().expect("event list").len(), 1);
    let notes: Value =
        serde_json::from_reader(zip.by_name("notes.json").expect("notes")).expect("note JSON");
    assert_eq!(notes.as_array().expect("note list").len(), 1);
    assert_eq!(notes[0]["text"], "selected note");
    let report: Value =
        serde_json::from_reader(zip.by_name("report.json").expect("report")).expect("report JSON");
    assert_eq!(
        report["contestants"].as_array().expect("contestants").len(),
        1
    );
    assert_eq!(report["contestants"][0]["sticks"][0]["stick_id"], "target");
    assert!(zip.by_name("index.json").is_ok());
}

fn preview_event(
    s: &Setup,
    stick: &StickId,
    seq: u64,
    sent: OffsetDateTime,
    received: OffsetDateTime,
    kind: EventKind,
) {
    s.store
        .append_event(
            &s.org,
            Event {
                stick_id: stick.clone(),
                boot_id: "preview-boot".into(),
                seq,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: sent.into(),
                kind,
                payload: json!({"username": "fixture-owner", "fixture": "private event contents"}),
            },
            received,
            None,
            false,
        )
        .expect("event");
}

fn preview_media(s: &Setup, stick: &StickId, end: OffsetDateTime) {
    for (id, kind, started, duration_s) in [
        (
            "video",
            ck_hub::Kind::Video,
            Some(end - Duration::minutes(10)),
            Some(60),
        ),
        (
            "shot",
            ck_hub::Kind::Snapshot,
            Some(end - Duration::minutes(10)),
            None,
        ),
        ("unattributed", ck_hub::Kind::Snapshot, None, None),
        (
            "unknown-video-duration",
            ck_hub::Kind::Video,
            Some(end - Duration::minutes(10)),
            None,
        ),
        (
            "straddles",
            ck_hub::Kind::Video,
            Some(end - Duration::seconds(1)),
            Some(60),
        ),
        (
            "prior-contest",
            ck_hub::Kind::Snapshot,
            Some(end - Duration::days(1)),
            None,
        ),
    ] {
        assert!(
            s.store
                .add_recording(
                    &s.org,
                    &ck_hub::Recording {
                        id: id.into(),
                        stick_id: stick.to_string(),
                        file: format!("private-{id}"),
                        kind,
                        size: 12,
                        sha256: ck_crypto::sha256_hex(b"fixture"),
                        started_at: started,
                        duration_s,
                        next_chunk: 0,
                        created_at: end - Duration::minutes(5),
                        completed_at: None,
                        expires_at: None,
                    }
                )
                .expect("media")
        );
    }
}

#[tokio::test]
async fn contestant_preview_preserves_unbound_sightings_and_requires_a_window() {
    let Some(s) = setup(Some(Arc::new(Ends(now())))) else {
        return;
    };
    s.contest("Round", Some(ROUND));
    s.contest("NoWindow", None);
    let target = s.add_stick("target", "Round");
    s.add_stick("elsewhere", "NoWindow");
    let in_round = now() - Duration::minutes(5);
    preview_event(&s, &target, 1, in_round, in_round, EventKind::Login);
    let owner = s.cookie("owner@example.org");
    let handle = json!({"handle": "fixture-owner"});
    assert_eq!(
        preview(&s, "rcpc", "Round", Some(&owner), handle).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, data) = preview(
        &s,
        "rcpc",
        "Round",
        Some(&owner),
        json!({"stick_id": "target"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data["counts"]["roster_bindings"], 0);
    assert!(
        s.store
            .bound_handle(
                &s.org,
                &target,
                "Round",
                Round {
                    judge: JudgeKind::Codeforces,
                    round_id: ROUND
                },
                None
            )
            .expect("binding")
            .is_none()
    );
    assert_eq!(
        preview(
            &s,
            "rcpc",
            "NoWindow",
            Some(&owner),
            json!({"stick_id": "elsewhere"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn contestant_preview_refuses_a_legacy_multi_round_contest_explicitly() {
    let Some(s) = setup(Some(Arc::new(Ends(now())))) else {
        return;
    };
    s.store
        .put_contest(
            &s.org,
            &Contest {
                name: "Legacy".into(),
                default_profile_id: None,
                rounds: [ROUND, ROUND + 1]
                    .map(|round_id| Round {
                        judge: JudgeKind::Codeforces,
                        round_id,
                    })
                    .into(),
                notice_language: None,
                starts_at: None,
                ends_at: None,
            },
        )
        .expect("legacy contest");
    s.add_stick("target", "Legacy");
    let owner = s.cookie("owner@example.org");
    let (status, body) = preview(
        &s,
        "rcpc",
        "Legacy",
        Some(&owner),
        json!({"stick_id": "target"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["error"],
        "Contests with multiple judge rounds cannot be previewed."
    );
}

/// A contest, one bound stick, and an export request for it.
fn dispute_scene(s: &Setup) -> StickId {
    s.contest("Round", Some(ROUND));
    let target = s.add_stick("target", "Round");
    bind_preview(s, &target, "fixture-owner", now() - Duration::minutes(30));
    target
}

async fn export(s: &Setup, owner: &Exporter) -> (StatusCode, Value) {
    owner
        .export(s, "rcpc", json!({"handle": "fixture-owner"}))
        .await
}

fn export_blob(data: &Value) -> String {
    let url = data["url"].as_str().expect("signed link");
    url.strip_prefix("https://fixturestorage.blob.core.windows.net/recordings/")
        .and_then(|path| path.split_once('?'))
        .expect("recordings attachment")
        .0
        .to_owned()
}

fn marker_of(s: &Setup, blob: &str) -> Option<ck_hub::Recording> {
    let id = blob.rsplit('/').next().expect("export id");
    s.store.recording(&s.org, id).expect("marker read")
}

#[tokio::test]
async fn an_export_goes_after_24_hours_and_a_failed_delete_is_retried() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(now()))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    dispute_scene(&s);
    let owner = s.two_factor("owner@example.org").await;
    let (status, data) = export(&s, &owner).await;
    assert_eq!(status, StatusCode::CREATED);
    let blob = export_blob(&data);
    assert!(blob.contains("/dispute_export/"));
    assert!(marker_of(&s, &blob).is_some());
    // The export is part of the contestant's scope, so a deletion removes it with the rest.
    let cookie = owner.cookie.clone(); // two-factor is on: a plain login would need the code
    let (status, counts) = preview(
        &s,
        "rcpc",
        "Round",
        Some(&cookie),
        json!({"handle": "fixture-owner"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{counts}");
    assert_eq!(counts["counts"]["dispute_exports"], 1);

    // Relative to the marker, because every sign-in code moves the test clock on.
    let due = marker_of(&s, &blob)
        .expect("marker")
        .expires_at
        .expect("expiry");
    let until_due = (due - now()).whole_seconds();
    s.skew.store(until_due - 60, Ordering::SeqCst);
    assert_eq!(s.hub.purge_recordings().expect("purge"), 0);
    assert!(blobs.memory.get(&blob).is_some());

    // Storage refuses once: blob and marker stay, so the next round tries again.
    s.skew.store(until_due + 60, Ordering::SeqCst);
    blobs.fail_deletes.store(1, Ordering::SeqCst);
    assert_eq!(s.hub.purge_recordings().expect("purge"), 0);
    assert!(blobs.memory.get(&blob).is_some() && marker_of(&s, &blob).is_some());
    assert_eq!(s.hub.purge_recordings().expect("purge"), 1);
    assert!(blobs.memory.get(&blob).is_none() && marker_of(&s, &blob).is_none());
}

#[tokio::test]
async fn an_export_needs_a_fresh_code_and_is_logged_once_made() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(now()))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    dispute_scene(&s);
    let uri = "/api/v1/orgs/rcpc/contests/Round/contestant-dispute-export";
    let input = json!({"handle": "fixture-owner"});
    // Two-factor is off: refused even with some code, and nothing is written.
    let plain = s.cookie("owner@example.org");
    let (status, _, _) = s
        .post(uri, Some(&plain), Some("123456"), input.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let owner = s.two_factor("owner@example.org").await;
    let (status, _, _) = s.post(uri, Some(&owner.cookie), None, input.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = s
        .post(uri, Some(&owner.cookie), Some("000000"), input)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(blobs.memory.names(), Vec::<String>::new());
    let logged = |s: &Setup| {
        s.store
            .activity_of(&s.org, 100)
            .expect("log")
            .into_iter()
            .filter(|entry| entry.what.starts_with("exported the dispute evidence"))
            .collect::<Vec<_>>()
    };
    assert_eq!(logged(&s).len(), 0);

    assert_eq!(export(&s, &owner).await.0, StatusCode::CREATED);
    let entries = logged(&s);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor, owner.email);
    assert_eq!(entries[0].stick_id.as_deref(), Some("target"));
}

#[tokio::test]
async fn a_failed_export_leaves_no_blob_and_no_marker() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(now()))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    dispute_scene(&s);
    blobs.fail_blocks.store(true, Ordering::SeqCst);
    let owner = s.two_factor("owner@example.org").await;
    assert_eq!(export(&s, &owner).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(blobs.memory.names(), Vec::<String>::new());
    // The failure is in the audit log too.
    let failed = s
        .store
        .activity_of(&s.org, 100)
        .expect("log")
        .into_iter()
        .filter(|entry| {
            entry.what.starts_with("a dispute export") && entry.what.contains(" failed")
        })
        .count();
    assert_eq!(failed, 1);
    // The marker went with it: nothing is left for the purge, even after a day.
    s.skew.store(25 * 3600, Ordering::SeqCst);
    assert_eq!(s.hub.purge_recordings().expect("purge"), 0);

    // The same request from another organization's admin finds no such contestant.
    blobs.fail_blocks.store(false, Ordering::SeqCst);
    s.hub
        .create_user("other@example.org", PASSWORD)
        .expect("other owner");
    s.hub
        .create_organization("other", "Other", "other@example.org")
        .expect("other organization");
    let other = s.two_factor("other@example.org").await;
    let (status, _) = other
        .export(&s, "other", json!({"handle": "fixture-owner"}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(blobs.memory.names(), Vec::<String>::new());
}

#[cfg(feature = "cosmos-emulator")]
#[tokio::test]
async fn an_export_holds_decrypted_media_only() {
    let blobs = dispute_blobs();
    let mut kek = [0; 32];
    getrandom::fill(&mut kek).expect("test KEK");
    let kek = base64::engine::general_purpose::STANDARD.encode(kek);
    let Some(s) = setup_configured(Some(Arc::new(Ends(now()))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
            .with_emulator_session_key(ck_hub::SecretBox::from_base64(&kek).expect("key"))
    }) else {
        return;
    };
    let target = dispute_scene(&s);
    let owner = s.cookie("owner@example.org");
    let response = s
        .app
        .clone()
        .oneshot(
            Request::get("/api/v1/orgs/rcpc/data-recipient")
                .header("cookie", &owner)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("recipient");
    assert_eq!(response.status(), StatusCode::OK);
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
    let plain = b"\xff\xd8\xff\xe0 private screenshot pixels";
    let cipher = age::encrypt(&recipient, plain).expect("encrypt");
    let at = now() - Duration::minutes(30);
    let recording = ck_hub::Recording {
        id: "enc".into(),
        stick_id: target.to_string(),
        file: "enc.jpg".into(),
        kind: ck_hub::Kind::Snapshot,
        size: u64::try_from(cipher.len()).expect("size"),
        sha256: ck_crypto::sha256_hex(&cipher),
        started_at: Some(at),
        duration_s: None,
        next_chunk: 1,
        created_at: at,
        completed_at: Some(at),
        expires_at: None,
    };
    let path = recording.blob(&s.org);
    let block = ck_hub::block_id(0);
    blobs.put_block(&path, &block, &cipher).expect("block");
    blobs
        .commit(&path, &[block], "application/octet-stream")
        .expect("media");
    assert!(s.store.add_recording(&s.org, &recording).expect("row"));

    let owner = s.two_factor("owner@example.org").await;
    let (status, data) = export(&s, &owner).await;
    assert_eq!(status, StatusCode::CREATED);
    let bytes = blobs.memory.get(&export_blob(&data)).expect("ZIP");
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).expect("valid ZIP");
    let name = zip
        .file_names()
        .flatten()
        .find(|name| name.starts_with("media/"))
        .expect("media entry")
        .into_owned();
    let mut clear = Vec::new();
    zip.by_name(&name)
        .expect("photo")
        .read_to_end(&mut clear)
        .expect("photo bytes");
    assert_eq!(clear, plain);
}

/// A complete recording row of `kind` made at `at`, with its file.
fn put_file(
    s: &Setup,
    blobs: &DisputeBlobs,
    org: &str,
    stick: &StickId,
    id: &str,
    kind: ck_hub::Kind,
    at: OffsetDateTime,
) -> ck_hub::Recording {
    let recording = ck_hub::Recording {
        id: id.into(),
        stick_id: stick.to_string(),
        file: format!("{id}.log"),
        kind,
        size: 1,
        sha256: ck_crypto::sha256_hex(b"x"),
        started_at: None,
        duration_s: None,
        next_chunk: 1,
        created_at: at,
        completed_at: Some(at),
        expires_at: None,
    };
    assert!(s.store.add_recording(org, &recording).expect("row"));
    let path = recording.blob(org);
    blobs.put_block(&path, "b0", b"x").expect("block");
    blobs
        .commit(&path, &["b0".to_owned()], "application/octet-stream")
        .expect("commit");
    recording
}

#[test]
fn an_evidence_log_is_deleted_with_its_file_when_due_and_kept_otherwise() {
    use ck_hub::Kind::Log;
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(cutoff() - Duration::days(1)))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    s.contest("Spring", Some(ROUND));
    let stick = s.add_stick("stick-a", "Spring");
    let other = s
        .store
        .create_organization("other", "Other")
        .expect("org")
        .expect("new");
    let theirs = StickId::parse("stick-z").expect("id");
    let due = put_file(&s, &blobs, &s.org, &stick, "due", Log, cutoff() + PAST);
    let fresh = put_file(&s, &blobs, &s.org, &stick, "fresh", Log, cutoff() + INSIDE);
    let foreign = put_file(
        &s,
        &blobs,
        &other.id,
        &theirs,
        "foreign",
        Log,
        cutoff() + PAST,
    );
    // A stick of the organization that is not in the contest is deleted by age as well.
    s.add_stick("stick-b", "");
    let later = StickId::parse("stick-b").expect("id");
    let kept = put_file(&s, &blobs, &s.org, &later, "kept", Log, cutoff() + INSIDE);

    assert!(s.hub.run_retention().expect("run") > 0);

    let row =
        |org: &str, r: &ck_hub::Recording| s.store.recording(org, &r.id).expect("read").is_some();
    let file = |org: &str, r: &ck_hub::Recording| blobs.open(&r.blob(org)).is_ok();
    assert!(
        !row(&s.org, &due) && !file(&s.org, &due),
        "a due log goes, row and file"
    );
    for (name, org, r) in [
        ("fresh", &s.org, &fresh),
        ("kept", &s.org, &kept),
        ("foreign (another organization)", &other.id, &foreign),
    ] {
        assert!(row(org, r) && file(org, r), "{name} keeps row and file");
    }
    let (_, records) = s.hub.retention_of(&s.org).expect("records");
    assert_eq!(records[0].counts["recordings"], 1);
}

#[tokio::test]
async fn a_bad_body_does_not_use_up_the_authenticator_code() {
    let blobs = dispute_blobs();
    let Some(s) = setup_configured(Some(Arc::new(Ends(now()))), |hub| {
        hub.with_recordings(blobs.clone(), 90)
    }) else {
        return;
    };
    dispute_scene(&s);
    let uri = "/api/v1/orgs/rcpc/contests/Round/contestant-dispute-export";
    let owner = s.two_factor("owner@example.org").await;
    let code = s.fresh_code(&owner.secret);
    let (status, _, _) = s
        .post(uri, Some(&owner.cookie), Some(&code), json!({}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body, _) = s
        .post(
            uri,
            Some(&owner.cookie),
            Some(&code),
            json!({"handle": "fixture-owner"}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
