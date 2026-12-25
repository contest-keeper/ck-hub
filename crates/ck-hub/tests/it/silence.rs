//! The live silence alert (W1 1.6): a stick inside its contest window that goes quiet for 45 s
//! opens an `offline` alert, and its next heartbeat closes it.

use std::sync::{Arc, Mutex};

use crate::bodies::{heartbeat_body, heartbeat_body_with};
use crate::cosmos_fixture::TestCosmos;
use ck_hub::{Contest, Hub, JudgeSubmission, OfflineView, Registry, Round, Store};
use ck_protocol::{Event, EventKind, FIRST_PREV_HASH, StickId, Token};
use tempfile::TempDir;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const TOKEN: &str = "token-of-stick-a";
/// The stick's credential is valid from 10:00 to 15:00.
const START: &str = "2026-11-12T10:00:00Z";

struct Setup {
    dir: TempDir,
    hub: Hub,
    store: Arc<TestCosmos>,
    now: Arc<Mutex<OffsetDateTime>>,
    org: String,
}

fn at(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &Rfc3339).expect("time")
}

fn registry(dir: &TempDir) -> Registry {
    Registry::open(dir.path().join("registry.json")).expect("open")
}

fn setup_at(started: OffsetDateTime) -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    std::fs::write(
        dir.path().join("registry.json"),
        format!(
            r#"{{"sticks":[{{"stick_id":"stick-a","token":"{TOKEN}","team":"A","site":"Lab",
               "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00"}}]}}"#
        ),
    )
    .expect("registry");
    let now = Arc::new(Mutex::new(started));
    let hub = hub_on(&dir, &store, &now);
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    store
        .put_contest(
            &org,
            &Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: Vec::new(),
                notice_language: None,
                starts_at: Some(at("2026-11-12T10:00:00Z")),
                ends_at: Some(at("2026-11-12T15:00:00Z")),
            },
        )
        .expect("contest");
    Some(Setup {
        dir,
        hub,
        store,
        now,
        org,
    })
}

fn hub_on(dir: &TempDir, store: &Arc<TestCosmos>, now: &Arc<Mutex<OffsetDateTime>>) -> Hub {
    let clock = {
        let now = Arc::clone(now);
        Box::new(move || *now.lock().expect("clock"))
    };
    Hub::new(registry(dir), store.clone(), None, clock)
}

fn heartbeat(seq: u64) -> Vec<u8> {
    heartbeat_body(seq, START)
}

impl Setup {
    fn advance(&self, by: Duration) -> OffsetDateTime {
        let mut now = self.now.lock().expect("clock");
        *now += by;
        *now
    }

    #[allow(clippy::unused_self)] // called like the other steps, on the setup
    fn beat(&self, hub: &Hub, seq: u64) {
        let body = heartbeat(seq);
        let signature = ck_crypto::sign(&Token::new(TOKEN.to_owned()), &body);
        hub.accept_heartbeat(Some("stick-a"), Some(&signature), &body)
            .expect("accepted");
    }

    fn warnings(&self, hub: &Hub) -> Vec<String> {
        hub.sticks(&self.org).expect("sticks")[0].warnings.clone()
    }

    fn spans(&self, hub: &Hub) -> Vec<OfflineView> {
        hub.check_silence().expect("checked");
        hub.sticks(&self.org).expect("sticks")[0]
            .offline_spans
            .clone()
    }
}

#[test]
fn silence_in_the_window_opens_an_alert_and_the_next_heartbeat_closes_it() {
    let Some(setup) = setup_at(at("2026-11-12T10:00:00Z")) else {
        return;
    };
    let hub = &setup.hub;
    setup.advance(Duration::minutes(1));
    setup.beat(hub, 1);
    let heard = setup.advance(Duration::ZERO);

    setup.advance(Duration::seconds(45));
    assert!(setup.spans(hub).is_empty(), "45 s is not yet silence");
    setup.advance(Duration::seconds(10));
    assert_eq!(
        setup.spans(hub),
        [OfflineView {
            from: heard,
            to: None,
            hub_outage: false,
            approved: false,
        }]
    );
    // Checking again does not open a second one.
    setup.advance(Duration::minutes(3));
    assert_eq!(setup.spans(hub).len(), 1);

    let back = setup.advance(Duration::seconds(1));
    setup.beat(hub, 2);
    assert_eq!(
        setup.spans(hub),
        [OfflineView {
            from: heard,
            to: Some(back),
            hub_outage: false,
            approved: false,
        }]
    );
    assert_eq!(
        setup.store.open_offline_spans(&setup.org).expect("read"),
        []
    );
}

#[test]
fn outside_the_window_or_before_a_first_heartbeat_nothing_opens() {
    // Two minutes before the window (and the credential) ends at 15:00.
    let Some(setup) = setup_at(at("2026-11-12T14:58:00Z")) else {
        return;
    };
    let hub = &setup.hub;
    setup.advance(Duration::minutes(1));
    assert!(
        setup.spans(hub).is_empty(),
        "never heard from: not set up yet"
    );
    setup.beat(hub, 1);
    setup.advance(Duration::seconds(50));
    assert_eq!(setup.spans(hub).len(), 1);

    // The window closes while the stick is silent: the alert is closed there.
    *setup.now.lock().expect("clock") = at("2026-11-12T15:00:05Z");
    let spans = setup.spans(hub);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].to, Some(at("2026-11-12T15:00:05Z")));

    // Still silent after the window: nothing opens again.
    setup.advance(Duration::minutes(5));
    let spans = setup.spans(hub);
    assert_eq!(spans.len(), 1);
    assert!(spans[0].to.is_some());
}

#[test]
fn a_silence_the_hub_caused_is_marked_as_a_hub_outage() {
    // The stick was last heard by a Hub that then went down.
    let Some(setup) = setup_at(at("2026-11-12T11:00:00Z")) else {
        return;
    };
    setup.beat(&setup.hub, 1);
    let heard = setup.advance(Duration::ZERO);
    setup.advance(Duration::minutes(10));
    let restarted = hub_on(&setup.dir, &setup.store, &setup.now);

    // Right after the start every stick looks silent, so nothing opens yet.
    assert_eq!(setup.spans(&restarted), []);
    setup.advance(Duration::seconds(50));
    assert_eq!(
        setup.spans(&restarted),
        [OfflineView {
            from: heard,
            to: None,
            hub_outage: true,
            approved: false,
        }]
    );
}

#[test]
fn reports_that_came_through_the_queue_make_it_a_hub_outage() {
    let Some(setup) = setup_at(at("2026-11-12T11:00:00Z")) else {
        return;
    };
    let hub = &setup.hub;
    setup.advance(Duration::minutes(1));
    setup.beat(hub, 1);
    setup.advance(Duration::minutes(2));
    assert_eq!(setup.spans(hub).len(), 1);

    // The proxy could not reach the Hub and queued this heartbeat a minute into the silence.
    let queued_at = at("2026-11-12T11:02:00Z");
    let body = heartbeat(2);
    let signature = ck_crypto::sign(&Token::new(TOKEN.to_owned()), &body);
    hub.replay_heartbeat(Some("stick-a"), Some(&signature), &body, queued_at)
        .expect("kept");
    let spans = setup.spans(hub);
    assert_eq!(spans[0].to, Some(queued_at));
    assert!(spans[0].hub_outage, "{spans:?}");
}

#[test]
fn a_stick_in_its_window_is_flagged_for_a_full_queue_a_reboot_and_a_clock_far_off() {
    let Some(setup) = setup_at(at("2026-11-12T11:00:00Z")) else {
        return;
    };
    let hub = &setup.hub;
    let send = |seq: u64, change: &dyn Fn(&mut ck_protocol::Heartbeat)| {
        let body = heartbeat_body_with(seq, START, change);
        let signature = ck_crypto::sign(&Token::new(TOKEN.to_owned()), &body);
        hub.accept_heartbeat(Some("stick-a"), Some(&signature), &body)
            .expect("accepted");
    };
    send(1, &|_| {});
    assert!(setup.warnings(hub).is_empty(), "a healthy stick has none");

    setup.advance(Duration::seconds(10));
    send(2, &|h| {
        h.clock_offset_ms = Some(-300_000);
        h.queue = Some(ck_protocol::QueueState {
            full_since: Some("2026-11-12T10:59:00Z".parse().expect("time")),
            ..ck_protocol::QueueState::default()
        });
    });
    let found = setup.warnings(hub);
    assert!(
        found
            .iter()
            .any(|w| w.contains("report queue is full since 10:59 UTC"))
    );
    assert!(
        found
            .iter()
            .any(|w| w.contains("clock is 5 min 0 s behind"))
    );
    // An offset of i64::MIN, which only a hostile stick sends, must not panic.
    send(3, &|h| h.clock_offset_ms = Some(i64::MIN));
    assert!(setup.warnings(hub).iter().any(|w| w.contains("clock is")));
    // Just under two minutes is no warning.
    send(4, &|h| h.clock_offset_ms = Some(119_000));
    assert!(setup.warnings(hub).iter().all(|w| !w.contains("clock is")));
}

#[tokio::test]
async fn only_a_trusted_heartbeat_on_a_different_network_raises_a_warning() {
    use axum::{
        body::Body,
        extract::ConnectInfo,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let Some(setup) = setup_at(at("2026-11-12T11:00:00Z")) else {
        return;
    };
    let ingress_secret = ck_crypto::generate_stick_token();
    let hub = Arc::new(
        hub_on(&setup.dir, &setup.store, &setup.now)
            .with_ingress_secret(ingress_secret.expose().to_owned()),
    );
    let app = ck_hub::router(Arc::clone(&hub));
    let peer = "192.0.2.1:12345"
        .parse::<std::net::SocketAddr>()
        .expect("peer");
    for (seq, (address, trusted, flags)) in [
        ("198.51.100.10", true, 0),
        ("198.51.100.77", true, 0),
        ("192.0.2.1", true, 0),
        ("203.0.113.1", false, 0),
        ("invalid", true, 0),
        ("203.0.113.12", true, 0),
        ("203.0.113.13", true, 0),
        ("203.0.113.14", true, 1),
        ("198.51.100.42", true, 1),
    ]
    .into_iter()
    .enumerate()
    {
        setup.advance(Duration::seconds(10));
        let body = heartbeat(seq as u64 + 1);
        let signature = ck_crypto::sign(&Token::new(TOKEN.to_owned()), &body);
        let mut request = Request::post("/api/v1/heartbeat")
            .header("x-ck-stick", "stick-a")
            .header("x-ck-signature", signature)
            .header("x-ck-client-ip", address)
            .header("x-forwarded-for", "203.0.113.9")
            .extension(ConnectInfo(peer));
        if trusted {
            request = request.header("x-ck-ingress-secret", ingress_secret.expose());
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body)).expect("request"))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let warnings = setup.warnings(&hub);
        assert_eq!(
            warnings
                .iter()
                .filter(|warning| warning.contains("another network"))
                .count(),
            flags
        );
        assert!(warnings.iter().all(|warning| !warning.contains(address)));
    }
}

/// A judge that knows one round: contest 7, from 10:00 to 12:00 on 12 November 2026.
struct RoundJudge;

impl ck_hub::Judge for RoundJudge {
    fn submissions_of(
        &self,
        _contest_id: u64,
        _handle: &str,
    ) -> Result<Vec<JudgeSubmission>, ck_hub::CodeforcesError> {
        Ok(Vec::new())
    }

    fn round_of(
        &self,
        _contest_id: u64,
    ) -> Result<Option<ck_hub::RoundWindow>, ck_hub::CodeforcesError> {
        Ok(ck_hub::RoundWindow::from_seconds(
            1_794_477_600,
            2 * 60 * 60,
        ))
    }
}

#[test]
fn the_contest_view_says_when_the_judge_was_not_read_for_five_minutes() {
    use ck_hub::{JudgeKind, ParticipantsOutcome, ParticipantsRead};
    let Some(mut setup) = setup_at(at("2026-11-12T11:00:00Z")) else {
        return;
    };
    setup.hub = hub_on(&setup.dir, &setup.store, &setup.now).with_judge(Arc::new(RoundJudge));
    let view = |setup: &Setup| {
        setup
            .hub
            .contest_submissions(&setup.org, JudgeKind::Codeforces, 7)
            .expect("view")
    };
    let read = |setup: &Setup, at_: &str, outcome| {
        setup
            .store
            .put_participants_read(
                &setup.org,
                &ParticipantsRead {
                    judge: JudgeKind::Codeforces,
                    contest_id: 7,
                    last_success_at: None,
                    read_at: at(at_),
                    outcome,
                },
            )
            .expect("written");
    };
    // The round runs and nothing was ever read.
    let first = view(&setup);
    assert!(first.judge_stale && first.judge_read_at.is_none());
    // A full read four minutes ago is fresh.
    read(&setup, "2026-11-12T10:56:00Z", ParticipantsOutcome::Known);
    let fresh = view(&setup);
    assert!(!fresh.judge_stale);
    assert_eq!(fresh.judge_read_at, Some(at("2026-11-12T10:56:00Z")));
    // Six minutes later it is stale.
    setup.advance(Duration::minutes(6));
    assert!(view(&setup).judge_stale);
    // A refusal is no read.
    read(
        &setup,
        "2026-11-12T11:05:00Z",
        ParticipantsOutcome::refused("no access"),
    );
    let refused = view(&setup);
    assert!(refused.judge_stale && refused.judge_read_at.is_none());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one seeded contest checked step by step"
)]
fn roster_uses_the_round_of_the_sticks_contest_and_keeps_its_first_binding() {
    let Some(setup) = setup_at(at(START)) else {
        return;
    };
    let judge = ck_hub::JudgeKind::Vjudge;
    let round = Round { judge, round_id: 7 };
    setup
        .store
        .put_contest(
            &setup.org,
            &Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: vec![round],
                notice_language: None,
                starts_at: Some(at("2026-11-12T10:00:00Z")),
                ends_at: Some(at("2026-11-12T15:00:00Z")),
            },
        )
        .expect("contest");
    let now = setup.advance(Duration::minutes(1));
    setup.beat(&setup.hub, 1);
    let row = |id, handle: &str| JudgeSubmission {
        submission_id: Some(id),
        contest_id: 7,
        handles: vec![handle.to_owned()],
        problem_index: "A".to_owned(),
        submitted_at: now,
    };
    setup
        .store
        .add_judge_submissions(
            &setup.org,
            judge.key(),
            &[row(1, "phone"), row(2, "Decoy")],
            now,
        )
        .expect("judge rows");
    let view = || {
        setup
            .hub
            .contest_submissions(&setup.org, judge, 7)
            .expect("view")
    };
    let flags = |view: &ck_hub::ContestView| {
        view.roster_flags
            .iter()
            .flat_map(|s| s.flags.iter())
            .map(|f| f.kind)
            .collect::<Vec<_>>()
    };
    assert_eq!(flags(&view()), ["no_login"]);

    let stick = StickId::parse("stick-a").expect("stick");
    let login = |seq, seconds, handle| {
        let when = at(START) + Duration::seconds(seconds);
        assert!(
            setup
                .store
                .append_event(
                    &setup.org,
                    Event {
                        stick_id: stick.clone(),
                        boot_id: "boot".to_owned(),
                        seq,
                        prev_hash: FIRST_PREV_HASH.to_owned(),
                        sent_at: when.into(),
                        kind: EventKind::Login,
                        payload: serde_json::json!({"platform": "vjudge", "username": handle}),
                    },
                    now,
                    None,
                    false
                )
                .expect("event")
        );
    };
    login(1, 20, "Decoy");
    assert_eq!(flags(&view()), ["bound_handle_submits_elsewhere"]);
    login(2, 30, "second");
    // A buffered report can arrive with an earlier event time after the binding was kept.
    login(3, 10, "earlier");
    let view = view();
    assert_eq!(
        flags(&view),
        ["second_handle", "bound_handle_submits_elsewhere"]
    );
    assert_eq!(view.submissions_not_from_a_stick.len(), 1);
    assert_eq!(
        view.submissions_not_from_a_stick[0].roster_flag,
        Some("handle_not_on_any_stick")
    );
    let binding = setup
        .store
        .bound_handle(&setup.org, &stick, "Spring", round, None)
        .expect("read")
        .expect("binding");
    assert_eq!(binding.handle, "Decoy");
    assert_eq!(binding.at, at(START) + Duration::seconds(20));
    assert_eq!(binding.source, EventKind::Login);
    assert!(
        setup
            .warnings(&setup.hub)
            .iter()
            .any(|text| text.contains("also used"))
    );
    // An unreadable judge is shown, not mistaken for a round with nothing to flag.
    setup
        .store
        .hooks
        .fail_judge_reads
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        setup
            .warnings(&setup.hub)
            .iter()
            .any(|text| text.contains("judge could not be read"))
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "shares seeded contest data across three scopes"
)]
fn shared_judge_round_keeps_named_contest_windows_and_rosters_apart() {
    let now = at(START) + Duration::minutes(30);
    let Some(setup) = setup_at(now) else {
        return;
    };
    let judge = ck_hub::JudgeKind::Vjudge;
    let round = Round { judge, round_id: 7 };
    for (name, minutes) in [("Spring", 0), ("Autumn", 15)] {
        let start = at(START) + Duration::minutes(minutes);
        let window = ck_protocol::ContestWindow {
            start: start.into(),
            end: (start + Duration::hours(2)).into(),
        };
        setup
            .store
            .put_profile(
                &setup.org,
                ck_hub::NewProfile {
                    id: name.to_owned(),
                    name: name.to_owned(),
                    wallpaper: None,
                    settings: serde_json::json!({"contest_window": window}),
                },
                now,
            )
            .expect("profile");
        setup
            .store
            .put_contest(
                &setup.org,
                &Contest {
                    name: name.to_owned(),
                    default_profile_id: Some(name.to_owned()),
                    rounds: vec![round],
                    notice_language: None,
                    starts_at: None,
                    ends_at: None,
                },
            )
            .expect("contest");
    }
    let stick = StickId::parse("stick-a").expect("stick");
    setup
        .store
        .append_event(
            &setup.org,
            Event {
                stick_id: stick,
                boot_id: "boot".to_owned(),
                seq: 1,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: now.into(),
                kind: EventKind::Submission,
                payload: serde_json::json!({
                    "platform": "vjudge", "username": "spring", "contest_id": 7, "submission_id": 1,
                    "problem": "A"
                }),
            },
            now,
            None,
            false,
        )
        .expect("submission");
    setup
        .store
        .add_judge_submissions(
            &setup.org,
            judge.key(),
            &[JudgeSubmission {
                submission_id: Some(1),
                contest_id: 7,
                handles: vec!["spring".to_owned()],
                problem_index: "A".to_owned(),
                submitted_at: now,
            }],
            now,
        )
        .expect("judge row");

    let spring = setup
        .hub
        .contest_submissions_for(&setup.org, judge, 7, Some("Spring"))
        .expect("spring");
    let autumn = setup
        .hub
        .contest_submissions_for(&setup.org, judge, 7, Some("Autumn"))
        .expect("autumn");
    assert_eq!(spring.round.expect("spring window").start, at(START));
    assert_eq!(
        autumn.round.expect("autumn window").start,
        at(START) + Duration::minutes(15)
    );
    assert_eq!(spring.matched, 0);
    assert_eq!(spring.submissions.len(), 1);
    assert_eq!(spring.submissions[0].stick_id.as_deref(), Some("stick-a"));
    assert!(spring.submissions[0].suspect);
    assert_eq!(autumn.matched, 0);
    assert_eq!(autumn.submissions_not_from_a_stick.len(), 1);
    assert_eq!(autumn.submissions_not_from_a_stick[0].roster_flag, None);
    assert_eq!(autumn.roster_flags, Vec::new());

    let unqualified = setup
        .hub
        .contest_submissions(&setup.org, judge, 7)
        .expect("legacy round");
    assert_eq!(unqualified.matched, 0);
    assert_eq!(unqualified.submissions.len(), 1);
    assert_eq!(
        unqualified.submissions[0].stick_id.as_deref(),
        Some("stick-a")
    );
    assert!(unqualified.submissions[0].suspect);
    assert_eq!(unqualified.round, None);
    assert_eq!(unqualified.roster_flags, Vec::new());
    assert_eq!(unqualified.submissions_not_from_a_stick, Vec::new());
}
