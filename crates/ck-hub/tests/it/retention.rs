//! Retention (W7 7.2): the daily job deletes what is past the organization's retention and nothing
//! inside it, skips held contests and contests whose end is not known, and the setting is refused
//! when it is wrong or not an owner's.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use ck_hub::{
    CodeforcesError, Contest, Hub, Judge, JudgeKind, JudgeSubmission, ParticipantsOutcome,
    ParticipantsRead, PasswordCost, RefusalCounts, RefusalReason, Registry, Round, RoundWindow,
    Store, router,
};
use ck_protocol::{
    Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus, RecordingMode,
    StickId, Token,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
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
    hub: Arc<Hub>,
    store: Arc<TestCosmos>,
    app: Router,
    org: String,
}

fn setup(judge: Option<Arc<dyn Judge>>) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let clock = Box::new(now);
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
    hub.create_user("owner@example.org", PASSWORD)
        .expect("owner");
    let org = hub
        .create_organization("rcpc", "RCPC", "owner@example.org")
        .expect("organization");
    let hub = Arc::new(hub);
    Some(Setup {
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
                    rehearsal: false,
                    notice_language: None,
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
    let path = format!("/api/v1/orgs/{org}/contests/{contest}/contestant-deletion-preview");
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
        assert_eq!(preview(&s, org, "Round", auth, input).await.0, status);
    }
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
                rehearsal: false,
                notice_language: None,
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
