//! Approved pauses (W5c 5c.2): silence and reboots inside a pause an organiser approved are not
//! raised against the stick, silence outside it is, and another stick is unaffected.

use std::sync::{Arc, Mutex};

use crate::bodies::heartbeat_body_with;
use crate::cosmos_fixture::TestCosmos;
use ck_hub::{Account, Hub, PasswordCost, PauseError, Registry, Store};
use ck_protocol::{Action, Event, EventKind, FIRST_PREV_HASH, StickId, Token};
use tempfile::TempDir;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const PASSWORD: &str = "correct horse battery";
const START: &str = "2026-11-12T10:00:00Z";

struct Setup {
    _dir: TempDir,
    hub: Hub,
    store: Arc<TestCosmos>,
    now: Arc<Mutex<OffsetDateTime>>,
    org: String,
    organiser: Account,
}

fn at(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &Rfc3339).expect("time")
}

fn setup() -> Option<Setup> {
    let store = Arc::new(TestCosmos::new()?);
    let dir = TempDir::new().expect("temp dir");
    let stick = |id: &str| {
        format!(
            r#"{{"stick_id":"{id}","token":"token-of-{id}","team":"A","site":"Lab",
               "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00"}}"#
        )
    };
    std::fs::write(
        dir.path().join("registry.json"),
        format!(
            r#"{{"sticks":[{},{}]}}"#,
            stick("stick-a"),
            stick("stick-b")
        ),
    )
    .expect("registry");
    let now = Arc::new(Mutex::new(at("2026-11-12T10:00:00Z")));
    let clock = {
        let now = Arc::clone(&now);
        Box::new(move || *now.lock().expect("clock"))
    };
    let hub = Hub::new(
        Registry::open(dir.path().join("registry.json")).expect("open"),
        store.clone(),
        None,
        clock,
    )
    .with_password_cost(PasswordCost {
        memory_kib: 8,
        passes: 1,
    });
    let org = store
        .ensure_organization("default", "Default")
        .expect("organization")
        .id;
    store
        .put_contest(
            &org,
            &ck_hub::Contest {
                name: "Spring".to_owned(),
                default_profile_id: None,
                rounds: Vec::new(),
                notice_language: None,
                starts_at: Some(at("2026-11-12T10:00:00Z")),
                ends_at: Some(at("2026-11-12T15:00:00Z")),
            },
        )
        .expect("contest");
    hub.create_user("owner@example.org", PASSWORD)
        .expect("user");
    hub.create_organization("other", "Other", "owner@example.org")
        .expect("another organization");
    let (_, organiser) = hub.login("owner@example.org", PASSWORD).expect("login");
    Some(Setup {
        _dir: dir,
        hub,
        store,
        now,
        org,
        organiser,
    })
}

impl Setup {
    fn advance(&self, by: Duration) -> OffsetDateTime {
        let mut now = self.now.lock().expect("clock");
        *now += by;
        *now
    }

    /// A heartbeat of `stick` that lists the `pause` capability.
    fn beat(&self, stick: &str, seq: u64, boot: &str) {
        let body = heartbeat_body_with(seq, START, |heartbeat| {
            heartbeat.stick_id = StickId::parse(stick).expect("id");
            boot.clone_into(&mut heartbeat.boot_id);
            heartbeat.capabilities = vec!["pause".to_owned()];
        });
        let signature = ck_crypto::sign(&Token::new(format!("token-of-{stick}")), &body);
        self.hub
            .accept_heartbeat(Some(stick), Some(&signature), &body)
            .expect("accepted");
    }

    /// The first event of `boot`: a Boot report.
    fn boot_event(&self, stick: &str, boot: &str) {
        let body = Event {
            stick_id: StickId::parse(stick).expect("id"),
            boot_id: boot.to_owned(),
            seq: 1,
            prev_hash: FIRST_PREV_HASH.to_owned(),
            sent_at: (*self.now.lock().expect("clock")).into(),
            kind: EventKind::Boot,
            payload: serde_json::json!({
                "image_version": "1.2.0",
                "protection": { "secure_boot": true, "verity": true, "signed_uki": true, "boot_mode": "uefi" },
                "fingerprint_sha256": "a".repeat(64),
                "clean_shutdown": false
            }),
        }
        .canonical_bytes();
        let signature = ck_crypto::sign(&Token::new(format!("token-of-{stick}")), &body);
        self.hub
            .accept_event(Some(stick), Some(&signature), &body)
            .expect("accepted");
    }

    fn paused_until(&self, stick: &str) -> Option<OffsetDateTime> {
        self.hub
            .sticks(&self.org)
            .expect("sticks")
            .into_iter()
            .find(|s| s.stick_id == stick)
            .expect("stick")
            .paused_until
    }

    fn open_alerts(&self) -> Vec<String> {
        self.hub.check_silence().expect("checked");
        self.hub
            .sticks(&self.org)
            .expect("sticks")
            .into_iter()
            .filter(|stick| stick.offline_spans.iter().any(|span| span.to.is_none()))
            .map(|stick| stick.stick_id)
            .collect()
    }
}

#[test]
fn silence_inside_a_pause_is_not_alerted_and_after_it_is_and_another_stick_is_unaffected() {
    let Some(setup) = setup() else { return };
    setup.advance(Duration::minutes(1));
    setup.beat("stick-a", 1, "boot-1");
    setup.beat("stick-b", 1, "boot-1");
    // Right after the Hub starts every stick looks silent: wait that out with a heartbeat first.
    setup.advance(Duration::seconds(30));
    setup.beat("stick-a", 2, "boot-1");
    setup.beat("stick-b", 2, "boot-1");

    let outcome = setup
        .hub
        .start_pause(&setup.org, &setup.organiser, "stick-a", 10, None)
        .expect("pause");
    assert!(
        matches!(
            outcome.command.as_ref().map(|c| &c.action),
            Some(Action::Pause { minutes: 10, .. })
        ),
        "the stick that lists `pause` is told: {outcome:?}"
    );

    // Both sticks go silent. Inside the pause only the one that was not paused is alerted.
    setup.advance(Duration::minutes(5));
    assert_eq!(setup.open_alerts(), ["stick-b"]);

    // The pause ends at 10 minutes: the stick that is still silent is alerted from then on.
    setup.advance(Duration::minutes(5));
    assert_eq!(setup.open_alerts(), ["stick-a", "stick-b"]);

    // The alert starts where the pause ends, not at the last heartbeat inside it, and it is not
    // shown as approved: only the silence inside the pause was.
    let spans = setup.hub.sticks(&setup.org).expect("sticks");
    let span = &spans
        .iter()
        .find(|stick| stick.stick_id == "stick-a")
        .expect("stick")
        .offline_spans[0];
    assert_eq!(span.from, outcome.until);
    assert!(!span.approved);
}

#[test]
fn a_pause_the_organiser_ended_early_stops_covering() {
    let Some(setup) = setup() else { return };
    setup.advance(Duration::minutes(1));
    setup.beat("stick-a", 1, "boot-1");
    setup
        .hub
        .start_pause(&setup.org, &setup.organiser, "stick-a", 30, None)
        .expect("pause");
    assert!(matches!(
        setup
            .hub
            .start_pause(&setup.org, &setup.organiser, "stick-a", 5, None),
        Err(PauseError::BadRequest(_))
    ));

    let ended = setup
        .hub
        .end_pause(&setup.org, &setup.organiser, "stick-a")
        .expect("end");
    assert!(matches!(
        ended.command.map(|c| c.action),
        Some(Action::Resume)
    ));
    // Not paused any more: a second end is refused, and silence counts again.
    assert!(matches!(
        setup.hub.end_pause(&setup.org, &setup.organiser, "stick-a"),
        Err(PauseError::BadRequest(_))
    ));
    setup.advance(Duration::minutes(2));
    assert_eq!(setup.open_alerts(), ["stick-a"]);
}

#[test]
fn a_pause_is_kept_for_a_stick_that_cannot_be_told_and_another_organization_cannot_start_one() {
    let Some(setup) = setup() else { return };
    // No heartbeat yet: the stick has not said it can pause, so the command is refused, the span
    // is approved anyway (a power cut is not a lock).
    let outcome = setup
        .hub
        .start_pause(&setup.org, &setup.organiser, "stick-a", 10, None)
        .expect("pause");
    assert!(outcome.command.is_none());
    assert!(outcome.not_sent.is_some());
    assert_eq!(
        setup
            .store
            .pauses(&setup.org, at(START))
            .expect("read")
            .len(),
        1
    );

    assert!(matches!(
        setup
            .hub
            .start_pause("other", &setup.organiser, "stick-a", 10, None),
        Err(PauseError::NotFound)
    ));
    // What the stick would refuse is not approved either.
    assert!(matches!(
        setup
            .hub
            .start_pause(&setup.org, &setup.organiser, "stick-b", 0, None),
        Err(PauseError::BadRequest(_))
    ));
    assert_eq!(
        setup
            .store
            .pauses(&setup.org, at(START))
            .expect("read")
            .len(),
        1
    );
}

#[test]
fn a_reboot_ends_the_approved_pause_so_the_silence_after_it_is_alerted() {
    let Some(setup) = setup() else { return };
    setup.advance(Duration::minutes(1));
    setup.beat("stick-a", 1, "boot-1");
    setup.advance(Duration::seconds(30));
    setup.beat("stick-a", 2, "boot-1");
    let outcome = setup
        .hub
        .start_pause(&setup.org, &setup.organiser, "stick-a", 10, None)
        .expect("pause");
    assert!(setup.paused_until("stick-a").is_some());

    // The stick loses power and boots again: its pause (kept in tmpfs) is gone.
    setup.advance(Duration::minutes(2));
    setup.boot_event("stick-a", "boot-2");
    setup.beat("stick-a", 1, "boot-2");
    assert_eq!(setup.paused_until("stick-a"), None);

    // Silent again well before the planned end: alerted, as it would be without a pause.
    setup.advance(Duration::minutes(5));
    assert!(setup.now.lock().expect("clock").lt(&outcome.until));
    assert_eq!(setup.open_alerts(), ["stick-a"]);
}

#[test]
fn a_pause_of_two_hours_is_approved() {
    let Some(setup) = setup() else { return };
    setup.advance(Duration::minutes(1));
    setup.beat("stick-a", 1, "boot-1");
    let outcome = setup
        .hub
        .start_pause(&setup.org, &setup.organiser, "stick-a", 120, None)
        .expect("pause");
    assert_eq!(outcome.until - outcome.from, Duration::minutes(120));
}

#[test]
fn a_pause_is_kept_and_an_ended_pause_stays_ended_when_the_command_cannot_be_stored() {
    let Some(setup) = setup() else { return };
    setup.advance(Duration::minutes(1));
    setup.beat("stick-a", 1, "boot-1");
    // Nothing fits in the command store: the stick can pause, but the command cannot be kept.
    *setup.store.hooks.command_room.lock().expect("room") = Some(0);
    let started = setup
        .hub
        .start_pause(&setup.org, &setup.organiser, "stick-a", 10, None)
        .expect("a store failure of the command is an answer, not an error");
    assert!(started.command.is_none());
    // The store's own words: a refusal for any other reason would not say this.
    let full = "the test store is full";
    assert!(
        started
            .not_sent
            .as_deref()
            .is_some_and(|t| t.contains(full)),
        "{started:?}"
    );
    assert!(setup.paused_until("stick-a").is_some(), "the pause stays");

    let ended = setup
        .hub
        .end_pause(&setup.org, &setup.organiser, "stick-a")
        .expect("the same on the way out");
    assert!(ended.command.is_none());
    assert!(
        ended.not_sent.as_deref().is_some_and(|t| t.contains(full)),
        "{ended:?}"
    );
    assert!(setup.paused_until("stick-a").is_none(), "the pause is over");
}
