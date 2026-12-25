//! The same tests for every store. Cosmos DB runs only when `CK_TEST_COSMOS_ENDPOINT` and
//! `CK_TEST_COSMOS_KEY` are set (or must, with `CK_TEST_COSMOS_REQUIRED=1`) and the crate is built
//! with the `cosmos-emulator` feature, for example against the local emulator container: the
//! shared checks do not start a database of their own.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ck_hub::{
    ApprovedPause, Hole, HoleState, Hub, JudgeKind, NewEvents, NewUser, OfflineSpan,
    ParticipantsOutcome, ParticipantsRead, PasswordCost, RefusalCounts, RefusalHour, Registry,
    Removal, Role, RoleChange, SiteScope, Store, TokenPurpose,
};
use ck_protocol::{
    Event, EventHead, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, RecorderStatus,
    RecordingMode, StickId, Token,
};
use time::OffsetDateTime;

/// A prefix no earlier run used, because the events of a database are never deleted.
fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    format!("t{nanos}")
}

fn time(seconds: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds).expect("time")
}

fn heartbeat(stick: &str, boot: &str, seq: u64) -> Heartbeat {
    Heartbeat {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: boot.to_owned(),
        seq,
        sent_at: time(0).into(),
        uptime_s: 10 * seq,
        hostname: "team-a-1".to_owned(),
        image_version: "ck-os-base development".to_owned(),
        config_sha256: "0".repeat(64),
        team: "Team A".to_owned(),
        site: "Lab 1".to_owned(),
        recording: RecorderStatus {
            mode: RecordingMode::Low,
            state: RecorderState::Recording,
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

fn event(stick: &str, seq: u64, user: &str) -> Event {
    Event {
        stick_id: StickId::parse(stick).expect("id"),
        boot_id: "boot-1".to_owned(),
        seq,
        prev_hash: FIRST_PREV_HASH.to_owned(),
        sent_at: time(0).into(),
        kind: EventKind::Login,
        payload: serde_json::json!({ "username": user, "nested": { "b": 1, "a": [1, 2] } }),
    }
}

/// Each boot keeps when it was first and last heard from (boot-1 at 1 and 2, boot-2 at 4).
fn boot_spans_contract(store: &dyn Store, org: &str, a_id: &StickId) {
    let mut spans = store.boot_spans(org, a_id, time(0)).expect("read");
    spans.sort_by(|x, y| x.boot_id.cmp(&y.boot_id));
    assert_eq!(
        spans
            .iter()
            .map(|s| (s.boot_id.as_str(), s.first_seen, s.last_seen))
            .collect::<Vec<_>>(),
        vec![("boot-1", time(1), time(2)), ("boot-2", time(4), time(4))]
    );
    let late = store.boot_spans(org, a_id, time(3)).expect("read");
    assert_eq!(late.len(), 1);
    assert_eq!(late[0].boot_id, "boot-2");
}

/// Heartbeats and events: what the Cosmos DB store implements first, so it runs this alone.
fn heartbeats_and_events_contract(store: &dyn Store, org: &str, a: &str, b: &str) {
    let org = org.to_owned();
    let a_id = StickId::parse(a).expect("id");
    let (a, b) = (a.to_owned(), b.to_owned());
    // Heartbeats: the latest one is kept and they are counted, for each stick on its own.
    assert!(store.last_heartbeat(&org, &a_id).expect("read").is_none());
    store
        .put_site_list(&org, &SiteScope::StickFirewall(a.clone()), Some(&[]))
        .expect("write");
    store
        .record_heartbeat(&org, heartbeat(&a, "boot-1", 1), time(1))
        .expect("write");
    let mut capable = heartbeat(&a, "boot-1", 2);
    capable.screen_unlock = true;
    capable.event_head = Some(EventHead {
        seq: 2,
        hash: "ab".repeat(32),
    });
    store
        .record_heartbeat(&org, capable.clone(), time(2))
        .expect("write");
    store
        .record_heartbeat(&org, heartbeat(&b, "boot-9", 7), time(3))
        .expect("write");
    let seen = store
        .last_heartbeat(&org, &a_id)
        .expect("read")
        .expect("a heartbeat");
    assert_eq!(seen.heartbeat, capable);
    assert_eq!(seen.received_at, time(2));
    assert_eq!(seen.count, 2);
    let other = store
        .last_heartbeat(&org, &StickId::parse(&b).expect("id"))
        .expect("read")
        .expect("a heartbeat");
    assert_eq!((other.heartbeat.seq, other.count), (7, 1));
    // The highest sequence of every boot is remembered, also after a newer boot started.
    store
        .record_heartbeat(&org, heartbeat(&a, "boot-2", 1), time(4))
        .expect("write");
    assert_eq!(
        store
            .heartbeat_seq_of_boot(&org, &a_id, "boot-1")
            .expect("read"),
        Some(2)
    );
    assert_eq!(
        store
            .heartbeat_seq_of_boot(&org, &a_id, "boot-2")
            .expect("read"),
        Some(1)
    );
    assert_eq!(
        store
            .heartbeat_seq_of_boot(&org, &a_id, "boot-3")
            .expect("read"),
        None
    );
    boot_spans_contract(store, &org, &a_id);

    // Events: kept whole, in the order received, for each stick on its own.
    assert!(store.events(&org, &a_id).expect("read").is_empty());
    store
        .append_event(&org, event(&a, 1, "ana"), time(10), None, false)
        .expect("write");
    store
        .append_event(
            &org,
            event(&a, 2, "bob"),
            time(11),
            Some("a note".to_owned()),
            false,
        )
        .expect("write");
    store
        .append_event(&org, event(&b, 1, "cris"), time(12), None, false)
        .expect("write");
    let events = store.events(&org, &a_id).expect("read");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event, event(&a, 1, "ana"));
    assert_eq!(events[0].received_at, time(10));
    assert_eq!(events[0].integrity, None);
    assert_eq!(events[1].event, event(&a, 2, "bob"));
    assert_eq!(events[1].integrity.as_deref(), Some("a note"));
    let last = store
        .last_event_of_boot(&org, &a_id, &events[1].event.boot_id)
        .expect("read")
        .expect("an event");
    assert_eq!(last.event, event(&a, 2, "bob"));
    assert!(
        store
            .last_event_of_boot(&org, &a_id, "no-such-boot")
            .expect("read")
            .is_none()
    );
}

fn sticks_contract(store: &dyn Store, org: &str, a_id: &StickId) {
    // Sticks: added once, never replaced, and read back whole.
    let new = |token: &str| ck_hub::Stick {
        created_by_user_id: None,
        sessions: ck_hub::StickSessions::default(),
        stick_id: a_id.clone(),
        token: Token::new(token),
        credential_scope: None,
        retired_at: None,
        archived_at: None,
        delete_after: None,
        deleted_at: None,
        team: "Alpha".to_owned(),
        site: "Lab 1".to_owned(),
        contest: "Spring".to_owned(),
        machine_number: Some(4),
    };
    assert!(store.stick(a_id).expect("read").is_none());
    assert!(
        store
            .add_stick(org, new("first-secret-value-1"))
            .expect("write")
    );
    assert!(
        !store
            .add_stick(org, new("another-secret-value"))
            .expect("write"),
        "never replaced"
    );
    let (owner, kept) = store.stick(a_id).expect("read").expect("a stick");
    assert_eq!(owner, org);
    assert_eq!(kept.token, Token::new("first-secret-value-1"));
    assert_eq!(kept.credential_scope, None);
    assert_eq!(
        (kept.team.as_str(), kept.machine_number),
        ("Alpha", Some(4))
    );
    assert!(
        store
            .sticks(org)
            .expect("read")
            .iter()
            .any(|s| &s.stick_id == a_id)
    );
}

fn identity_contract(store: &dyn Store) {
    let id = unique();
    let email = format!("{id}@example.org");
    let new = |email: &str, hash: &str| NewUser {
        email: email.to_owned(),
        password_hash: hash.to_owned(),
        email_verified_at: Some(time(0)),
        created_at: time(0),
        pending: false,
    };

    // Accounts: an email is taken once, capitals do not make another one, and it reads back whole.
    assert!(store.user_by_email(&email).expect("read").is_none());
    let user = store
        .create_user(new(&email, "hash-1"))
        .expect("write")
        .expect("a new account");
    assert!(
        store
            .create_user(new(&email, "hash-2"))
            .expect("write")
            .is_none(),
        "never replaced"
    );
    assert!(
        store
            .create_user(new(&email.to_uppercase(), "hash-3"))
            .expect("write")
            .is_none(),
        "capitals do not matter"
    );
    let kept = store
        .user_by_email(&email.to_ascii_uppercase())
        .expect("read")
        .expect("a user");
    assert_eq!(
        (kept.id.as_str(), kept.password_hash.as_str()),
        (user.id.as_str(), "hash-1")
    );
    assert_eq!(
        store.user(&user.id).expect("read").expect("a user").email,
        email
    );
    assert!(store.user("no-such-id").expect("read").is_none());

    // Organizations: a slug is taken once.
    let slug = format!("{id}-org");
    let org = store
        .create_organization(&slug, "Test organization")
        .expect("write")
        .expect("a new organization");
    assert!(
        store
            .create_organization(&slug, "Other")
            .expect("write")
            .is_none()
    );
    assert_eq!(
        store.organization_by_slug(&slug).expect("read"),
        Some(org.clone())
    );
    assert_eq!(
        store.ensure_organization(&slug, "ignored").expect("write"),
        org
    );
    assert!(
        store
            .organization_by_slug("no-such-slug")
            .expect("read")
            .is_none()
    );

    // Memberships: one role per user and organization, never replaced here.
    assert_eq!(store.membership(&org.id, &user.id).expect("read"), None);
    assert!(
        store
            .add_member(&org.id, &user.id, Role::Admin)
            .expect("write")
    );
    assert!(
        !store
            .add_member(&org.id, &user.id, Role::Viewer)
            .expect("write"),
        "the role is not replaced"
    );
    assert_eq!(
        store.membership(&org.id, &user.id).expect("read"),
        Some(Role::Admin)
    );
    let all = store.memberships(&user.id).expect("read");
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].organization.clone(), all[0].role),
        (org, Role::Admin)
    );

    sessions_contract(store, &id, &user.id);
    verification_contract(store);
    invitations_contract(store);
}

fn concurrent_heartbeats_in(store: &dyn Store, org: &str) {
    let id = unique();
    let barrier = std::sync::Barrier::new(4);
    let record = || {
        barrier.wait();
        store
            .record_heartbeat(org, heartbeat(&id, "boot-1", 1), time(0))
            .expect("record")
    };
    let outcomes = std::thread::scope(|thread| {
        let jobs: Vec<_> = (0..4).map(|_| thread.spawn(record)).collect();
        jobs.into_iter()
            .map(|job| job.join().expect("thread"))
            .collect::<Vec<_>>()
    });
    assert_eq!(outcomes.iter().filter(|value| value.is_none()).count(), 1);
    assert!(outcomes.iter().flatten().all(|&seq| seq == 1));
    assert_eq!(
        store
            .record_heartbeat(org, heartbeat(&id, "boot-2", 1), time(1))
            .expect("new boot"),
        None
    );
    assert_eq!(
        store
            .record_heartbeat(org, heartbeat(&id, "boot-1", 1), time(2))
            .expect("safe repeat"),
        Some(1)
    );
    let stick = StickId::parse(&id).expect("id");
    let seen = store
        .last_heartbeat(org, &stick)
        .expect("read")
        .expect("heartbeat");
    assert_eq!(seen.heartbeat.boot_id, "boot-2");
    assert_eq!(seen.received_at, time(1));
    assert_eq!(seen.count, 2);
}

fn retirement_contract(store: &dyn Store, org: &str, existing: &StickId) {
    let other = store
        .ensure_organization(&unique(), "Unrelated organization")
        .expect("organization");
    let (_, kept) = store
        .stick(existing)
        .expect("read")
        .expect("existing stick");
    assert_eq!(kept.retired_at, None);
    assert!(
        !store
            .retire_stick(&other.id, existing, Some(&kept), time(40))
            .expect("wrong-organization retirement")
    );
    assert!(
        store
            .retire_stick(org, existing, None, time(41))
            .expect("retirement")
    );
    assert!(
        store
            .retire_stick(org, existing, None, time(42))
            .expect("retry")
    );
    let (_, retired) = store.stick(existing).expect("read").expect("retired stick");
    assert_eq!(retired.retired_at, Some(time(41)));
    assert_eq!(retired.team, kept.team);
    assert_eq!(store.events(org, existing).expect("events").len(), 2);
    assert!(
        store
            .last_heartbeat(org, existing)
            .expect("heartbeat")
            .is_some()
    );

    let mut file = kept;
    let file_id = StickId::parse(&format!("{}-file", unique())).expect("id");
    file.stick_id = file_id.clone();
    assert!(store.stick(&file_id).expect("read").is_none());
    assert!(
        store
            .retire_stick(org, &file_id, Some(&file), time(43))
            .expect("file retirement")
    );
    assert!(
        store
            .retire_stick(org, &file_id, None, time(44))
            .expect("retry without file")
    );
    let (owner, retired) = store
        .stick(&file_id)
        .expect("read")
        .expect("retired file stick");
    assert_eq!(owner, org);
    assert_eq!(retired.retired_at, Some(time(43)));
    assert_eq!(retired.machine_number, file.machine_number);
}

/// What Cosmos refuses in a document id (`/`, `\`, `?`, `#`) must not stop an address, or a boot id a
/// stick names, from being stored and found again.
/// An address of exactly `length` characters, made unique by `id` and filled with `fill`.
fn address_of(length: usize, id: &str, fill: &str) -> String {
    let tail = "@example.org";
    let head = format!("{id}-{fill}");
    let pad = length - head.chars().count() - tail.len();
    format!("{head}{}{tail}", fill.repeat(pad))
}

fn hostile_ids_contract(store: &dyn Store) {
    let id = unique();
    // A name too long to be an id anywhere is simply not found, as on the memory store.
    assert!(
        store
            .user_by_email(&"x".repeat(60_000))
            .expect("a long name is not a failure")
            .is_none()
    );
    let addresses = [
        format!("{id}-a/b@example.org"),
        format!("{id}-a\\b@example.org"),
        format!("{id}-a?b@example.org"),
        format!("{id}-a#b@example.org"),
        format!("{id}-a\u{7}b@example.org"),
        format!("{id}-<img/src=x/onerror=alert(1)>&\"'@example.org"),
        format!("{id}-a%2Fb@example.org"),
        format!("{id}-a%b@example.org"),
        format!("{id}-ordinary@example.org"),
        // `email:` and the address is at most 255 characters up to an address of 249: a longer one
        // is kept under a hash, and an escape that makes the id longer counts too.
        address_of(249, &id, "a"),
        address_of(250, &id, "a"),
        address_of(254, &id, "a"),
        address_of(254, &id, "b"),
        address_of(250, &id, "é"),
        address_of(249, &id, "/"),
    ];
    let mut ids = Vec::new();
    for email in &addresses {
        let user = store
            .create_user(NewUser {
                email: email.clone(),
                password_hash: "hash".to_owned(),
                email_verified_at: None,
                created_at: time(10),
                pending: false,
            })
            .expect("write")
            .unwrap_or_else(|| panic!("{email} is a new account"));
        let found = store
            .user_by_email(&email.to_ascii_uppercase())
            .expect("read")
            .unwrap_or_else(|| panic!("{email} is found again"));
        assert_eq!(found.id, user.id, "{email}");
        // The same address again is taken, and the lookalike addresses are not it.
        assert!(
            store
                .create_user(NewUser {
                    email: email.clone(),
                    password_hash: "hash".to_owned(),
                    email_verified_at: None,
                    created_at: time(11),
                    pending: false,
                })
                .expect("write")
                .is_none()
        );
        ids.push(user.id);
    }
    ids.sort();
    ids.dedup();
    assert_eq!(
        ids.len(),
        addresses.len(),
        "each address is its own account"
    );
    hostile_boot_and_lookup_ids_contract(store, &id);
}

/// The new events of the organization, and of the stick, are found by the time they were stored.
fn events_since_contract(store: &dyn Store, org: &str, stick: &StickId) {
    let all = store.events_since(org, stick, None).expect("read");
    assert_eq!(all.len(), 6);
    assert!(all.windows(2).all(|pair| pair[0].ord < pair[1].ord));
    let newest = all
        .iter()
        .filter_map(|kept| kept.stored_us)
        .max()
        .expect("a time");
    assert_eq!(
        store
            .sticks_with_events_since(org, 0)
            .expect("read")
            .get(stick),
        Some(&NewEvents { newest, count: 6 })
    );
    // The window counts only the events stored after its start.
    assert_eq!(
        store
            .sticks_with_events_since(org, newest - 1)
            .expect("read")
            .get(stick)
            .map(|news| news.count),
        Some(1)
    );
    assert!(
        store
            .sticks_with_events_since(org, newest)
            .expect("read")
            .is_empty()
    );
    assert!(
        store
            .events_since(org, stick, Some(newest))
            .expect("read")
            .is_empty()
    );
    let last = all
        .iter()
        .find(|kept| kept.stored_us == Some(newest))
        .expect("an event");
    let from_before = store
        .events_since(org, stick, Some(newest - 1))
        .expect("read");
    assert!(from_before.iter().any(|kept| kept.ord == last.ord));
}

/// A boot id comes from the stick, and a command, recording or profile name from a request: all may
/// hold the characters Cosmos refuses in an id.
fn hostile_boot_and_lookup_ids_contract(store: &dyn Store, id: &str) {
    let org = store
        .create_organization(&format!("{id}-ids"), "ids")
        .expect("write")
        .expect("a new organization");
    let stick = StickId::parse("stick-a").expect("id");
    for (n, boot) in [
        "boot/1", "boot\\1", "boot?1", "boot#1", "boot%2F1", "boot%2f1",
    ]
    .into_iter()
    .enumerate()
    {
        let seq = n as u64 + 1;
        store
            .record_heartbeat(&org.id, heartbeat("stick-a", boot, seq), time(5))
            .unwrap_or_else(|error| panic!("{boot}: {error:?}"));
        assert_eq!(
            store
                .heartbeat_seq_of_boot(&org.id, &stick, boot)
                .expect("read"),
            Some(seq),
            "{boot}"
        );
        assert!(
            store
                .boot_spans(&org.id, &stick, time(0))
                .expect("read")
                .iter()
                .any(|span| span.boot_id == boot),
            "{boot} is listed"
        );
        let mut stored = event("stick-a", 1, "ana");
        boot.clone_into(&mut stored.boot_id);
        assert!(
            store
                .append_event(&org.id, stored, time(6), None, false)
                .unwrap_or_else(|error| panic!("{boot}: {error:?}")),
            "{boot}"
        );
    }
    assert_eq!(store.events(&org.id, &stick).expect("read").len(), 6);
    // The reads of the whole organization agree with the reads of the stick.
    let mut one = store.boot_spans(&org.id, &stick, time(0)).expect("read");
    let mut all = store
        .boot_spans_of_sticks(&org.id, time(0))
        .expect("read")
        .remove(&stick)
        .expect("the stick's boots");
    one.sort_by(|a, b| a.boot_id.cmp(&b.boot_id));
    all.sort_by(|a, b| a.boot_id.cmp(&b.boot_id));
    assert_eq!(one, all);
    events_since_contract(store, &org.id, &stick);
    assert_eq!(
        store
            .last_heartbeats(&org.id)
            .expect("read")
            .get(&stick)
            .map(|seen| seen.count),
        store
            .last_heartbeat(&org.id, &stick)
            .expect("read")
            .map(|seen| seen.count)
    );

    // A name taken from a request or a stick's report is looked up without an error.
    for name in ["a/b", "a\\b", "a?b", "a#b", "a%2Fb"] {
        assert!(
            store.command(&org.id, name).expect("read").is_none(),
            "{name}"
        );
        assert!(
            store.recording(&org.id, name).expect("read").is_none(),
            "{name}"
        );
        assert!(
            store.profile(&org.id, name).expect("read").is_none(),
            "{name}"
        );
    }
}

fn verification_contract(store: &dyn Store) {
    let id = unique();
    let made = |email: &str, verified: Option<OffsetDateTime>| {
        store
            .create_user(NewUser {
                email: email.to_owned(),
                password_hash: "hash".to_owned(),
                email_verified_at: verified,
                created_at: time(10),
                pending: false,
            })
            .expect("write")
            .expect("a new account")
    };
    let fresh = made(&format!("{id}-fresh@example.org"), None);
    let vouched = made(&format!("{id}-vouched@example.org"), Some(time(5)));
    assert_eq!(fresh.email_verified_at, None);
    assert_eq!(vouched.email_verified_at, Some(time(5)));

    store
        .mark_email_verified(&fresh.id, time(20))
        .expect("write");
    assert_eq!(
        store
            .user(&fresh.id)
            .expect("read")
            .expect("user")
            .email_verified_at,
        Some(time(20))
    );

    email_tokens_contract(store, &id, &fresh.id);
    passwords_and_cleanup_contract(store, &id, &fresh, &vouched.id);
}

fn email_tokens_contract(store: &dyn Store, id: &str, user: &str) {
    let token = |name: &str| format!("{id}-{name}");
    let fresh = &user;
    // A token is used once, only for its purpose, and not after it ended.
    store
        .put_email_token(&token("verify"), fresh, TokenPurpose::Verify, time(100))
        .expect("write");
    assert_eq!(
        store
            .take_email_token(&token("verify"), TokenPurpose::Reset, time(50))
            .expect("read"),
        None
    );
    assert_eq!(
        store
            .take_email_token(&token("verify"), TokenPurpose::Verify, time(50))
            .expect("read"),
        Some((*fresh).to_owned())
    );
    assert_eq!(
        store
            .take_email_token(&token("verify"), TokenPurpose::Verify, time(50))
            .expect("read"),
        None
    );
    store
        .put_email_token(&token("late"), fresh, TokenPurpose::Reset, time(100))
        .expect("write");
    assert_eq!(
        store
            .take_email_token(&token("late"), TokenPurpose::Reset, time(100))
            .expect("read"),
        None
    );

    // A new token of a purpose replaces the account's earlier one.
    store
        .put_email_token(&token("one"), fresh, TokenPurpose::Reset, time(500))
        .expect("write");
    store
        .put_email_token(&token("two"), fresh, TokenPurpose::Reset, time(500))
        .expect("write");
    assert_eq!(
        store
            .take_email_token(&token("one"), TokenPurpose::Reset, time(1))
            .expect("read"),
        None
    );
    assert_eq!(
        store
            .take_email_token(&token("two"), TokenPurpose::Reset, time(1))
            .expect("read"),
        Some((*fresh).to_owned())
    );
}

fn passwords_and_cleanup_contract(
    store: &dyn Store,
    id: &str,
    fresh: &ck_hub::User,
    vouched: &str,
) {
    let token = |name: &str| format!("{id}-{name}");
    let made = |email: &str| {
        store
            .create_user(NewUser {
                email: email.to_owned(),
                password_hash: "hash".to_owned(),
                email_verified_at: None,
                created_at: time(10),
                pending: false,
            })
            .expect("write")
            .expect("a new account")
    };
    // Passwords change, and every session of the account can be ended at once.
    store
        .set_password_hash(&fresh.id, "new-hash")
        .expect("write");
    assert_eq!(
        store
            .user(&fresh.id)
            .expect("read")
            .expect("user")
            .password_hash,
        "new-hash"
    );
    for (name, owner) in [
        ("s1", &fresh.id),
        ("s2", &fresh.id),
        ("s3", &vouched.to_owned()),
    ] {
        store
            .create_session(&token(name), owner, time(900))
            .expect("write");
    }
    store.delete_sessions_of(&fresh.id).expect("write");
    assert!(store.session(&token("s1")).expect("read").is_none());
    assert!(store.session(&token("s2")).expect("read").is_none());
    assert!(store.session(&token("s3")).expect("read").is_some());

    // Expired tokens are removed. Unconfirmed accounts older than the limit are removed with their
    // tokens; confirmed ones stay.
    let stale = made(&format!("{id}-stale@example.org"));
    store
        .put_email_token(&token("old"), &stale.id, TokenPurpose::Verify, time(30))
        .expect("write");
    store.delete_expired_email_tokens(time(40)).expect("write");
    assert_eq!(
        store
            .take_email_token(&token("old"), TokenPurpose::Verify, time(1))
            .expect("read"),
        None
    );
    store
        .delete_unverified_users_before(time(11))
        .expect("write");
    assert!(store.user(&stale.id).expect("read").is_none());
    assert!(store.user(vouched).expect("read").is_some());
    assert!(
        store.user(&fresh.id).expect("read").is_some(),
        "confirmed in the meantime"
    );
}

fn sessions_contract(store: &dyn Store, id: &str, user_id: &str) {
    // Sessions: found by their hash until they are deleted; deleting twice is fine.
    let session = format!("{id}-session");
    assert!(store.session(&session).expect("read").is_none());
    store
        .create_session(&session, user_id, time(100))
        .expect("write");
    assert_eq!(
        store.session(&session).expect("read"),
        Some((user_id.to_owned(), time(100)))
    );
    store.delete_session(&session).expect("delete");
    store.delete_session(&session).expect("delete again");
    assert!(store.session(&session).expect("read").is_none());

    // Expired sessions are removed; the ones still running stay.
    let (old, current) = (format!("{id}-old"), format!("{id}-current"));
    store
        .create_session(&old, user_id, time(50))
        .expect("write");
    store
        .create_session(&current, user_id, time(500))
        .expect("write");
    store.delete_expired_sessions(time(100)).expect("delete");
    assert!(store.session(&old).expect("read").is_none());
    assert!(store.session(&current).expect("read").is_some());
    store.delete_session(&current).expect("delete");
}

/// Organization two never sees what organization one stored, whichever way it asks.
fn organizations_are_kept_apart(store: &dyn Store) {
    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
    };
    let (one, two) = (make("one"), make("two"));
    let stick = format!("{id}-s");
    let stick_id = StickId::parse(&stick).expect("id");
    let new = ck_hub::Stick {
        created_by_user_id: None,
        sessions: ck_hub::StickSessions::default(),
        stick_id: stick_id.clone(),
        token: Token::new("a-secret-of-some-length"),
        credential_scope: None,
        retired_at: None,
        archived_at: None,
        delete_after: None,
        deleted_at: None,
        team: "Alpha".to_owned(),
        site: "Lab 1".to_owned(),
        contest: "Spring".to_owned(),
        machine_number: None,
    };

    assert!(store.add_stick(&one.id, new.clone()).expect("write"));
    assert!(
        !store.add_stick(&two.id, new).expect("write"),
        "a stick id is taken for every organization"
    );
    let (owner, _) = store.stick(&stick_id).expect("read").expect("a stick");
    assert_eq!(owner, one.id, "the lookup names the organization");
    assert_eq!(store.sticks(&one.id).expect("read").len(), 1);
    assert!(store.sticks(&two.id).expect("read").is_empty());
    heartbeats_and_events_are_kept_apart(store, &one.id, &two.id, &stick);
}

/// The part of `organizations_are_kept_apart` that needs no sticks list: what one organization
/// records, the other does not see.
fn heartbeats_and_events_are_kept_apart(store: &dyn Store, one: &str, two: &str, stick: &str) {
    let stick_id = StickId::parse(stick).expect("id");
    store
        .record_heartbeat(one, heartbeat(stick, "boot-1", 1), time(1))
        .expect("write");
    store
        .append_event(one, event(stick, 1, "ana"), time(2), None, false)
        .expect("write");

    assert!(
        store
            .last_heartbeat(one, &stick_id)
            .expect("read")
            .is_some()
    );
    assert!(
        store
            .last_heartbeat(two, &stick_id)
            .expect("read")
            .is_none()
    );
    assert_eq!(
        store
            .heartbeat_seq_of_boot(two, &stick_id, "boot-1")
            .expect("read"),
        None
    );
    assert_eq!(store.events(one, &stick_id).expect("read").len(), 1);
    assert!(store.events(two, &stick_id).expect("read").is_empty());
    assert!(
        store
            .last_event_of_boot(two, &stick_id, "boot-1")
            .expect("read")
            .is_none()
    );
}

/// A ranking row has no id: it is kept once, by what it says.
fn ranking_rows_are_kept_once(store: &dyn Store, org: &str, first: &ck_hub::JudgeSubmission) {
    let ranked = ck_hub::JudgeSubmission {
        submission_id: None,
        contest_id: 1901,
        ..first.clone()
    };
    let later = ck_hub::JudgeSubmission {
        submitted_at: time(90),
        ..ranked.clone()
    };
    let rows = [ranked.clone(), later.clone()];
    for new in [2, 0] {
        let added = store.add_judge_submissions(org, "vjudge", &rows, time(5));
        assert_eq!(added.expect("write"), new);
    }
    assert_eq!(
        store.judge_submissions(org, "vjudge", 1901).expect("read"),
        vec![ranked, later]
    );
}

/// Judge submissions are kept once, per organization, and the stick side of the matching can be
/// read back.
fn judge_contract(store: &dyn Store) {
    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
            .id
    };
    let (org, other) = (make("judge"), make("elsewhere"));
    let first = ck_hub::JudgeSubmission {
        submission_id: Some(10),
        contest_id: 1900,
        handles: vec!["tourist".to_owned()],
        problem_index: "A".to_owned(),
        submitted_at: time(0),
    };
    let second = ck_hub::JudgeSubmission {
        submission_id: Some(20),
        submitted_at: time(60),
        ..first.clone()
    };

    let added = store
        .add_judge_submissions(
            &org,
            "codeforces",
            &[second.clone(), first.clone()],
            time(5),
        )
        .expect("write");
    assert_eq!(added, 2);
    let again = store
        .add_judge_submissions(&org, "codeforces", std::slice::from_ref(&first), time(9))
        .expect("write");
    assert_eq!(again, 0, "a submission seen again changes nothing");
    ranking_rows_are_kept_once(store, &org, &first);

    let kept = store
        .judge_submissions(&org, "codeforces", 1900)
        .expect("read");
    assert_eq!(kept, vec![first.clone(), second]);
    assert_eq!(
        store
            .judge_submissions(&org, "codeforces", 1)
            .expect("read"),
        Vec::new()
    );
    assert_eq!(
        store
            .judge_submissions(&org, "kilonova", 1900)
            .expect("read"),
        Vec::new()
    );
    assert_eq!(
        store
            .judge_submissions(&other, "codeforces", 1900)
            .expect("read"),
        Vec::new()
    );

    // What sticks said: two sticks' Codeforces submits come back in the order received; a login,
    // another judge's submit and another organization's submit do not.
    let submit = |stick: &str, seq: u64, judge: &str| Event {
        kind: EventKind::Submission,
        payload: serde_json::json!({
            "judge": judge, "handle": "tourist", "contest_id": 1900,
            "problem_index": "A", "submission_id": 10,
        }),
        ..event(stick, seq, "x")
    };
    let (a, b) = (format!("{id}-ja"), format!("{id}-jb"));
    store
        .append_event(&org, submit(&a, 1, "codeforces"), time(20), None, false)
        .expect("write");
    store
        .append_event(&org, event(&a, 2, "login"), time(21), None, false)
        .expect("write");
    store
        .append_event(&org, submit(&b, 1, "kilonova"), time(22), None, false)
        .expect("write");
    store
        .append_event(&org, submit(&b, 2, "codeforces"), time(23), None, false)
        .expect("write");
    let elsewhere = format!("{id}-jc");
    store
        .append_event(
            &other,
            submit(&elsewhere, 1, "codeforces"),
            time(24),
            None,
            false,
        )
        .expect("write");

    let seen = store.submission_events(&org).expect("read");
    let keys: Vec<(String, u64)> = seen.iter().map(|e| (e.key.0.clone(), e.key.2)).collect();
    assert_eq!(keys, vec![(a, 1), (b, 2)]);
    assert_eq!(seen[0].submission_id, Some(10));
}

/// Profiles are kept per organization; saving again replaces the one row, and the picture's bytes
/// come back as they went in.
fn profiles_contract(store: &dyn Store) {
    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
    };
    let (one, two) = (make("one"), make("two"));
    let new = |name: &str, wallpaper: Option<(&str, &[u8])>| ck_hub::NewProfile {
        id: "p-1".to_owned(),
        name: name.to_owned(),
        settings: serde_json::json!({ "contest": name }),
        wallpaper: wallpaper.map(|(name, data)| ck_hub::Wallpaper {
            name: name.to_owned(),
            data: data.to_vec(),
        }),
    };

    store
        .put_profile(
            &one.id,
            new("First", Some(("w.png", &[0, 1, 255]))),
            time(0),
        )
        .expect("write");
    store
        .put_profile(&one.id, new("Second", None), time(5))
        .expect("write");
    let listed = store.profiles(&one.id).expect("read");
    assert_eq!(listed.len(), 1, "saving again replaces");
    assert_eq!(
        (listed[0].name.as_str(), listed[0].updated_at),
        ("Second", time(5))
    );
    assert!(
        store
            .profile_wallpaper(&one.id, "p-1")
            .expect("read")
            .is_none()
    );

    store
        .put_profile(
            &one.id,
            new("Second", Some(("w.png", &[0, 1, 255]))),
            time(6),
        )
        .expect("write");
    let kept = store
        .profile(&one.id, "p-1")
        .expect("read")
        .expect("a profile");
    assert_eq!(kept.settings, serde_json::json!({ "contest": "Second" }));
    assert_eq!(kept.wallpaper_name.as_deref(), Some("w.png"));
    let wallpaper = store
        .profile_wallpaper(&one.id, "p-1")
        .expect("read")
        .expect("a picture");
    assert_eq!(wallpaper.data, vec![0, 1, 255]);

    assert_eq!(store.profiles(&two.id).expect("read"), Vec::new());
    assert!(store.profile(&two.id, "p-1").expect("read").is_none());
    assert!(
        store
            .profile_wallpaper(&two.id, "p-1")
            .expect("read")
            .is_none()
    );
    assert!(!store.delete_profile(&two.id, "p-1").expect("write"));
    store
        .put_profile(&two.id, new("Theirs", None), time(7))
        .expect("write");
    assert_eq!(
        store
            .profile(&one.id, "p-1")
            .expect("read")
            .expect("kept")
            .name,
        "Second"
    );

    assert!(store.delete_profile(&one.id, "p-1").expect("write"));
    assert!(store.profile(&one.id, "p-1").expect("read").is_none());
    assert!(store.profile(&two.id, "p-1").expect("read").is_some());
}

/// Contests are kept per organization, by name; saving again replaces.
#[allow(clippy::too_many_lines)]
fn contests_contract(store: &dyn Store) {
    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
            .id
    };
    let (one, two) = (make("one"), make("two"));
    let contest = |name: &str, profile: Option<&str>| ck_hub::Contest {
        name: name.to_owned(),
        default_profile_id: profile.map(str::to_owned),
        rounds: Vec::new(),
        notice_language: None,
        starts_at: None,
        ends_at: None,
    };

    store
        .put_contest(&one, &contest("beta/2", None))
        .expect("write");
    store
        .put_contest(&one, &contest("Alpha", Some("p-1")))
        .expect("write");
    store
        .put_contest(&one, &contest("Alpha", Some("p-2")))
        .expect("write");
    let kept = store.contests(&one).expect("read");
    assert_eq!(
        kept,
        vec![contest("Alpha", Some("p-2")), contest("beta/2", None)],
        "one per name, sorted without regard to case"
    );
    store
        .put_contest(&one, &contest("Zed", None))
        .expect("write");
    store.delete_contest(&one, "Zed").expect("remove");
    assert_eq!(store.contests(&two).expect("read"), Vec::new());
    // The notice language is kept with the contest, replaced by a save and cleared by `None`.
    let romanian = ck_hub::Contest {
        notice_language: Some("ro".to_owned()),
        ..contest("Alpha", Some("p-2"))
    };
    store.put_contest(&one, &romanian).expect("write");
    assert_eq!(store.contests(&one).expect("read")[0], romanian);
    store
        .put_contest(&one, &contest("Alpha", Some("p-2")))
        .expect("write");
    assert_eq!(store.contests(&one).expect("read")[0].notice_language, None);
    // Typed start and end times round-trip to microsecond precision and are cleared by `None`.
    let start = OffsetDateTime::from_unix_timestamp(1_794_477_600).expect("start");
    let end = OffsetDateTime::from_unix_timestamp(1_794_484_800).expect("end");
    let timed = ck_hub::Contest {
        starts_at: Some(start),
        ends_at: Some(end),
        ..contest("Alpha", Some("p-2"))
    };
    store.put_contest(&one, &timed).expect("write");
    assert_eq!(store.contests(&one).expect("read")[0], timed);
    store
        .put_contest(&one, &contest("Alpha", Some("p-2")))
        .expect("write");
    let cleared = &store.contests(&one).expect("read")[0];
    assert_eq!(cleared.starts_at, None);
    assert_eq!(cleared.ends_at, None);
    // A name is kept under its bytes in hexadecimal, which is an id of 255 characters at 123 bytes:
    // a longer name (up to 200 characters) is kept under a hash instead.
    for name in ["x".repeat(123), "y".repeat(124), "é".repeat(200)] {
        let long = contest(&name, Some("p-long"));
        store.put_contest(&two, &long).expect("a long name is kept");
        store.put_contest(&two, &long).expect("and replaced");
        assert_eq!(
            store
                .contests(&two)
                .expect("read")
                .iter()
                .filter(|c| c.name == name)
                .count(),
            1,
            "{} bytes",
            name.len()
        );
        assert_eq!(
            store
                .contest_password(&two, &name, "LONGPW23")
                .expect("write"),
            "LONGPW23"
        );
        assert!(
            store.delete_contest(&two, &name).expect("write"),
            "{} bytes",
            name.len()
        );
    }
    assert_eq!(store.contests(&two).expect("read"), Vec::new());
    let password = |org: &str, fresh: &str| store.contest_password(org, "Alpha", fresh);
    assert_eq!(password(&one, "FIRST234").expect("write"), "FIRST234");
    assert_eq!(password(&one, "SECOND23").expect("read"), "FIRST234");
    assert_eq!(password(&two, "OTHER234").expect("write"), "OTHER234");
    store
        .put_contest(&one, &contest("Alpha", Some("p-2")))
        .expect("write");
    assert_eq!(password(&one, "SECOND23").expect("read"), "FIRST234");
    assert!(!store.delete_contest(&two, "Alpha").expect("write"));
    assert!(store.delete_contest(&one, "Alpha").expect("write"));
    assert!(!store.delete_contest(&one, "Alpha").expect("write"));
    assert_eq!(
        password(&one, "SECOND23").expect("write"),
        "SECOND23",
        "the password goes with its contest"
    );
    assert_eq!(
        store.contests(&one).expect("read"),
        vec![contest("beta/2", None)]
    );
    // The longest name whose contest id fits Cosmos DB (1022 of 1023 bytes): its password id must fit too.
    let long = "界".repeat(169);
    store
        .put_contest(&one, &contest(&long, None))
        .expect("write");
    assert_eq!(
        store
            .contest_password(&one, &long, "LONGNAME")
            .expect("write"),
        "LONGNAME"
    );
    assert!(store.delete_contest(&one, &long).expect("write"));
}

/// A picture over Cosmos DB's 2 MB document limit (the Hub allows 5 MB) comes back whole, and a
/// smaller one replaces it.
#[cfg(feature = "cosmos-emulator")]
fn big_wallpaper_contract(store: &dyn Store, organization: &str) {
    let picture = |name: &str, data: Vec<u8>| ck_hub::NewProfile {
        id: "big".to_owned(),
        name: "Big".to_owned(),
        settings: serde_json::json!({}),
        wallpaper: Some(ck_hub::Wallpaper {
            name: name.to_owned(),
            data,
        }),
    };
    let data: Vec<u8> = (0..5 * 1024 * 1024_u32).map(|n| (n % 251) as u8).collect();
    store
        .put_profile(organization, picture("a.png", data.clone()), time(1))
        .expect("write");
    let kept = store
        .profile_wallpaper(organization, "big")
        .expect("read")
        .expect("a picture");
    assert!(
        kept.data == data,
        "the 5 MB picture comes back as it went in"
    );
    store
        .put_profile(organization, picture("b.png", vec![7; 10]), time(2))
        .expect("write");
    let kept = store
        .profile_wallpaper(organization, "big")
        .expect("read")
        .expect("a picture");
    assert_eq!((kept.name.as_str(), kept.data), ("b.png", vec![7; 10]));
    assert!(store.delete_profile(organization, "big").expect("write"));
    assert!(
        store
            .profile_wallpaper(organization, "big")
            .expect("read")
            .is_none()
    );
}

#[allow(clippy::too_many_lines)]
fn recordings_contract(store: &dyn Store) {
    use ck_hub::{Kind, Recording};

    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
    };
    let (one, two) = (make("one"), make("two"));
    let stick = StickId::parse("stick-a").expect("id");
    let recording = |name: &str, at: i64| Recording {
        id: format!("{id}{name}"),
        stick_id: "stick-a".to_owned(),
        file: format!("{name}.mkv"),
        kind: Kind::Video,
        size: 9_000_000,
        sha256: "a".repeat(64),
        started_at: Some(time(at)),
        duration_s: Some(600),
        next_chunk: 0,
        created_at: time(at),
        completed_at: None,
        expires_at: None,
    };

    let first = recording("first", 10);
    assert!(store.add_recording(&one.id, &first).expect("write"));
    // The same file name of the same stick is the same recording.
    let mut again = recording("again", 11);
    again.file.clone_from(&first.file);
    assert!(!store.add_recording(&one.id, &again).expect("write"));
    assert!(
        store
            .add_recording(&one.id, &recording("second", 20))
            .expect("write")
    );
    // Another organization cannot see these.
    assert_eq!(
        store.recording(&two.id, &first.id).expect("read"),
        None,
        "another organization sees nothing"
    );
    assert_eq!(
        store.recording(&one.id, &first.id).expect("read"),
        Some(first.clone())
    );

    let listed = store.recordings_of(&one.id, &stick, 10).expect("read");
    let names: Vec<&str> = listed.iter().map(|r| r.file.as_str()).collect();
    assert_eq!(names, ["second.mkv", "first.mkv"], "newest first");

    assert_eq!(
        store
            .recording_of_file(&one.id, &stick, "second.mkv")
            .expect("read")
            .map(|r| r.id),
        Some(format!("{id}second"))
    );
    let totals = |org: &str| store.upload_totals(org, &stick).expect("read");
    assert_eq!(
        totals(&one.id),
        (2, listed.iter().map(|r| r.size).sum::<u64>())
    );
    assert_eq!(totals(&two.id), (0, 0), "another organization sees nothing");

    // Chunks go in order, and only once each.
    assert!(
        !store
            .advance_recording(&one.id, &first.id, 1)
            .expect("write")
    );
    assert!(
        store
            .advance_recording(&one.id, &first.id, 0)
            .expect("write")
    );
    assert!(
        !store
            .advance_recording(&one.id, &first.id, 0)
            .expect("write")
    );
    assert!(
        store
            .advance_recording(&one.id, &first.id, 1)
            .expect("write")
    );
    assert!(
        !store
            .advance_recording(&two.id, &first.id, 2)
            .expect("write")
    );
    assert_eq!(
        store
            .recording(&one.id, &first.id)
            .expect("read")
            .expect("kept")
            .next_chunk,
        2
    );

    // Completing happens once and sets the expiry.
    assert!(
        store
            .complete_recording(&one.id, &first.id, time(30), time(100))
            .expect("write")
    );
    assert!(
        !store
            .complete_recording(&one.id, &first.id, time(31), time(999))
            .expect("write")
    );
    assert!(
        !store
            .advance_recording(&one.id, &first.id, 2)
            .expect("write")
    );
    let done = store
        .recording(&one.id, &first.id)
        .expect("read")
        .expect("kept");
    assert_eq!(done.completed_at, Some(time(30)));
    assert_eq!(done.expires_at, Some(time(100)));
    assert_eq!(
        store
            .last_recording_upload(&one.id, &stick)
            .expect("last upload"),
        Some(time(30)),
        "newer but unfinished recordings do not change the last upload"
    );
    assert_eq!(
        store
            .last_recording_upload(&two.id, &stick)
            .expect("last upload"),
        None
    );

    // Due: a complete one past its expiry, and an unfinished one older than the cutoff.
    let due = |now: i64, cutoff: i64| {
        store
            .due_recordings(&one.id, time(now), time(cutoff))
            .expect("read")
            .into_iter()
            .map(|r| r.file)
            .collect::<Vec<_>>()
    };
    assert!(due(50, 5).is_empty(), "nothing has expired yet");
    assert_eq!(due(101, 5), ["first.mkv"]);
    assert_eq!(due(101, 25), ["first.mkv", "second.mkv"]);
    assert!(
        store
            .due_recordings(&two.id, time(101), time(25))
            .expect("read")
            .iter()
            .all(|r| r.id != first.id)
    );

    store.delete_recording(&two.id, &first.id).expect("write");
    assert!(store.recording(&one.id, &first.id).expect("read").is_some());
    store.delete_recording(&one.id, &first.id).expect("write");
    assert_eq!(store.recording(&one.id, &first.id).expect("read"), None);
}

fn allowed_sites_contract(store: &dyn Store) {
    let id = unique();
    let make = |name: &str| {
        store
            .ensure_organization(&format!("{id}-{name}"), name)
            .expect("organization")
            .id
    };
    let (one, two) = (make("sites-one"), make("sites-two"));
    // The same text as a contest name and as a stick id is two lists.
    let contest = SiteScope::Contest(format!("{id} / ? #"));
    let stick = SiteScope::Stick(format!("{id} / ? #"));
    let list = vec!["a.example.org".to_owned(), "b.example.org".to_owned()];
    store
        .put_site_list(&one, &contest, Some(&list))
        .expect("write");
    store
        .put_site_list(&one, &stick, Some(&list[..1]))
        .expect("write");
    assert_eq!(
        store.site_list(&one, &contest).expect("read"),
        Some(list.clone())
    );
    assert_eq!(
        store.site_list(&one, &stick).expect("read"),
        Some(list[..1].to_vec())
    );
    assert_eq!(store.site_list(&two, &contest).expect("read"), None);
    assert_eq!(store.site_lists(&one).expect("read").len(), 2);
    assert_eq!(store.site_lists(&two).expect("read"), []);
    store
        .put_site_list(&one, &contest, Some(&list[1..]))
        .expect("replace");
    assert_eq!(
        store.site_list(&one, &contest).expect("read"),
        Some(list[1..].to_vec())
    );
    store.put_site_list(&one, &contest, None).expect("remove");
    store
        .put_site_list(&one, &contest, None)
        .expect("remove again");
    assert_eq!(store.site_lists(&one).expect("read").len(), 1);
    // An empty firewall list is a list (it blocks everything), not the lack of one.
    for whole in [
        SiteScope::ContestFirewall(format!("{id} / ? #")),
        SiteScope::StickFirewall(format!("{id} / ? #")),
    ] {
        store.put_site_list(&one, &whole, Some(&[])).expect("write");
        assert_eq!(
            store.site_list(&one, &whole).expect("read"),
            Some(Vec::new())
        );
        assert!(
            store
                .site_lists(&one)
                .expect("read")
                .contains(&(whole.clone(), Vec::new()))
        );
        store.put_site_list(&one, &whole, None).expect("remove");
        assert_eq!(store.site_list(&one, &whole).expect("read"), None);
    }
}

fn activity_contract(store: &dyn Store) {
    let (one, two) = (unique(), unique());
    let entry = |id: &str, at: i64| ck_hub::Activity {
        id: format!("{one}-{id}"),
        at: time(at),
        actor: "admin@example.org".to_owned(),
        what: id.to_owned(),
        stick_id: None,
        batch: None,
        batch_size: 0,
        result: None,
    };
    for (id, at) in [("old", 10), ("new", 30), ("middle", 20)] {
        store.add_activity(&one, entry(id, at)).expect("kept");
    }
    let said = |organization: &str, limit: u32| -> Vec<String> {
        let list = store.activity_of(organization, limit).expect("read");
        list.into_iter().map(|e| e.what).collect()
    };
    assert_eq!(said(&one, 10), ["new", "middle", "old"]);
    assert_eq!(said(&one, 1), ["new"]);
    assert_eq!(said(&two, 10).len(), 0);
    store.delete_activity_before(&two, time(99)).expect("done");
    store.delete_activity_before(&one, time(20)).expect("done");
    assert_eq!(said(&one, 10), ["new", "middle"]);
}

#[allow(clippy::too_many_lines)]
fn commands_contract(store: &dyn Store) {
    use ck_hub::{CommandState, StoredCommand};
    use ck_protocol::{AckResult, Action, Command, CommandAck, Refusal};

    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
    };
    let (one, two) = (make("one"), make("two"));
    let stick = StickId::parse("stick-a").expect("id");
    let other = StickId::parse("stick-b").expect("id");
    let token = Token::new("secret");
    let command = |name: &str, at: i64, ends: i64| StoredCommand {
        signed: ck_crypto::sign_command(
            &token,
            Command {
                id: format!("{id}{name}"),
                stick_id: stick.clone(),
                issued_at: time(at).into(),
                expires_at: time(ends).into(),
                action: Action::Message {
                    text: "hello".to_owned(),
                },
            },
        ),
        sent_by_user_id: "u-1".to_owned(),
        sent_by_email: "owner@example.org".to_owned(),
        state: CommandState::Queued,
        refusal: None,
        created_at: time(at),
        delivered_at: None,
        finished_at: None,
        batch: None,
        batch_size: 0,
    };
    let ack = |name: &str, result: AckResult, refusal: Option<Refusal>| CommandAck {
        command_id: format!("{id}{name}"),
        result,
        refusal,
    };

    // Commands queued at the same instant (a batch, with a clock that has not moved) come back in
    // the order they were queued, not in the order of their ids.
    let three = make("three");
    for name in ["z1", "y2", "x3", "w4", "v5"] {
        store
            .queue_command(&three.id, command(name, 40, 500))
            .expect("write");
    }
    let queued: Vec<String> = store
        .pending_commands(&three.id, &stick, time(41))
        .expect("read")
        .iter()
        .map(|c| c.id().strip_prefix(&id).expect("ours").to_owned())
        .collect();
    assert_eq!(queued, ["z1", "y2", "x3", "w4", "v5"]);
    // A command created earlier but queued later still comes first, as its time says.
    store
        .queue_command(&three.id, command("early", 30, 500))
        .expect("write");
    let queued: Vec<String> = store
        .pending_commands(&three.id, &stick, time(41))
        .expect("read")
        .iter()
        .map(|c| c.id().strip_prefix(&id).expect("ours").to_owned())
        .collect();
    assert_eq!(queued, ["early", "z1", "y2", "x3", "w4", "v5"]);

    store
        .queue_command(&one.id, command("a", 0, 300))
        .expect("write");
    store
        .queue_command(&one.id, command("b", 10, 20))
        .expect("write");

    // Open and not expired: both at 15 s, only the first at 25 s.
    let open = store
        .pending_commands(&one.id, &stick, time(15))
        .expect("read");
    assert_eq!(open.len(), 2);
    assert_eq!(open[0].id(), format!("{id}a"));
    assert_eq!(open[0].state, CommandState::Queued);
    assert_eq!(
        open[0].signed,
        command("a", 0, 300).signed,
        "kept exactly as signed"
    );
    assert_eq!(
        store
            .pending_commands(&one.id, &stick, time(25))
            .expect("read")
            .len(),
        1
    );
    assert_eq!(
        store
            .pending_commands(&one.id, &other, time(15))
            .expect("read"),
        Vec::new()
    );
    assert_eq!(
        store
            .pending_commands(&two.id, &stick, time(15))
            .expect("read"),
        Vec::new()
    );

    store
        .mark_commands_delivered(&one.id, &[format!("{id}a")], time(16))
        .expect("write");
    let delivered = store
        .command(&one.id, &format!("{id}a"))
        .expect("read")
        .expect("kept");
    assert_eq!(delivered.state, CommandState::Delivered);
    assert_eq!(delivered.delivered_at, Some(time(16)));
    // Marking again, or from another organization, changes nothing.
    store
        .mark_commands_delivered(&one.id, &[format!("{id}a")], time(99))
        .expect("write");
    store
        .mark_commands_delivered(&two.id, &[format!("{id}b")], time(99))
        .expect("write");
    assert_eq!(
        store
            .command(&one.id, &format!("{id}a"))
            .expect("read")
            .expect("kept")
            .delivered_at,
        Some(time(16))
    );
    assert_eq!(
        store
            .command(&one.id, &format!("{id}b"))
            .expect("read")
            .expect("kept")
            .state,
        CommandState::Queued
    );

    // Only the stick the command is for, in its own organization, can settle it, and once.
    assert!(
        !store
            .record_command_ack(&one.id, &other, &ack("a", AckResult::Ok, None), time(20))
            .expect("write")
    );
    assert!(
        !store
            .record_command_ack(&two.id, &stick, &ack("a", AckResult::Ok, None), time(20))
            .expect("write")
    );
    assert!(
        !store
            .record_command_ack(&one.id, &stick, &ack("nope", AckResult::Ok, None), time(20))
            .expect("write")
    );
    assert!(
        store
            .record_command_ack(&one.id, &stick, &ack("a", AckResult::Ok, None), time(21))
            .expect("write")
    );
    assert!(
        !store
            .record_command_ack(
                &one.id,
                &stick,
                &ack("a", AckResult::Failed, None),
                time(22)
            )
            .expect("write")
    );
    let done = store
        .command(&one.id, &format!("{id}a"))
        .expect("read")
        .expect("kept");
    assert_eq!(done.state, CommandState::Done);
    assert_eq!(done.finished_at, Some(time(21)));

    assert!(
        store
            .record_command_ack(
                &one.id,
                &stick,
                &ack("b", AckResult::Refused, Some(Refusal::Replayed)),
                time(23)
            )
            .expect("write")
    );
    let refused = store
        .command(&one.id, &format!("{id}b"))
        .expect("read")
        .expect("kept");
    assert_eq!(
        (refused.state, refused.refusal),
        (CommandState::Refused, Some(Refusal::Replayed))
    );
    assert_eq!(
        store
            .pending_commands(&one.id, &stick, time(15))
            .expect("read"),
        Vec::new()
    );

    // The history is newest first, limited, and private to the organization.
    let history = store.commands_of(&one.id, &stick, 10).expect("read");
    assert_eq!(
        history.iter().map(StoredCommand::id).collect::<Vec<_>>(),
        [format!("{id}b"), format!("{id}a")]
    );
    assert_eq!(
        store.commands_of(&one.id, &stick, 1).expect("read").len(),
        1
    );
    // A newer command of another kind takes no place among the messages.
    let mut lock = command("lock", 12, 20);
    lock.signed.command.action = Action::LockScreen;
    store.queue_command(&one.id, lock).expect("write");
    let messages = store.messages_of(&one.id, &stick, 1).expect("read");
    assert_eq!(
        messages.iter().map(StoredCommand::id).collect::<Vec<_>>(),
        [format!("{id}b")]
    );
    assert_eq!(
        store.commands_of(&two.id, &stick, 10).expect("read"),
        Vec::new()
    );
    assert!(
        store
            .command(&two.id, &format!("{id}a"))
            .expect("read")
            .is_none()
    );

    // Old history is removed, and only the organization's own.
    store
        .queue_command(&two.id, command("c", 0, 300))
        .expect("write");
    store
        .delete_commands_before(&one.id, time(5))
        .expect("write");
    assert!(
        store
            .command(&one.id, &format!("{id}a"))
            .expect("read")
            .is_none()
    );
    assert!(
        store
            .command(&one.id, &format!("{id}b"))
            .expect("read")
            .is_some()
    );
    assert!(
        store
            .command(&two.id, &format!("{id}c"))
            .expect("read")
            .is_some()
    );
}

#[allow(clippy::too_many_lines)]
fn enrolment_contract(store: &dyn Store) {
    use ck_hub::{NewEnrolmentCode, Redemption};

    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
    };
    let (one, two) = (make("one"), make("two"));
    let code = |name: &str, ends: i64| NewEnrolmentCode {
        code_hash: format!("{id}{name}"),
        created_by_user_id: "u-1".to_owned(),
        team: "Team Q".to_owned(),
        site: "Lab".to_owned(),
        contest: "Final".to_owned(),
        machine_number: Some(4),
        created_at: time(0),
        expires_at: time(ends),
        credential_scope: None,
        hardware: None,
        stick_id: None,
    };
    // Sticks are never deleted from a database, so ids from an earlier run must not come again.
    let base = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos()
        % 0xF00_0000;
    let stick = |n: u32| StickId::parse(&format!("{:08x}", base + u128::from(n))).expect("id");
    let token = Token::new("a-fresh-secret-for-the-stick");
    let redeem = |hash: &str, at: i64, who: &StickId| {
        store
            .redeem_enrolment_code(&format!("{id}{hash}"), time(at), who, &token)
            .expect("write")
    };

    store
        .add_enrolment_code(&one.id, code("a", 600))
        .expect("write");
    store
        .add_enrolment_code(&two.id, code("b", 600))
        .expect("write");
    store
        .add_enrolment_code(&one.id, code("old", 60))
        .expect("write");

    // Unknown, expired: nothing happens.
    assert_eq!(redeem("nope", 10, &stick(1)), Redemption::Invalid);
    assert_eq!(redeem("old", 61, &stick(1)), Redemption::Invalid);
    assert!(store.stick(&stick(1)).expect("read").is_none());

    // A good code registers the stick in the code's own organization, with what it was made for.
    let Redemption::Done(done) = redeem("a", 10, &stick(2)) else {
        panic!("a valid code is redeemed");
    };
    assert_eq!(done.organization, one.id);
    assert_eq!(
        (
            done.team.as_str(),
            done.site.as_str(),
            done.contest.as_str(),
            done.machine_number
        ),
        ("Team Q", "Lab", "Final", Some(4))
    );
    let (org, kept) = store.stick(&stick(2)).expect("read").expect("registered");
    assert_eq!(
        (org, kept.team, kept.machine_number),
        (one.id.clone(), "Team Q".to_owned(), Some(4))
    );
    assert_eq!(kept.token.expose(), "a-fresh-secret-for-the-stick");

    // Once only.
    assert_eq!(redeem("a", 11, &stick(3)), Redemption::Invalid);

    // A taken stick id does not use the code up.
    assert_eq!(redeem("b", 10, &stick(2)), Redemption::IdTaken);
    let Redemption::Done(other) = redeem("b", 12, &stick(4)) else {
        panic!("the code was not used up");
    };
    assert_eq!(other.organization, two.id);

    // Two sticks racing for one code: exactly one gets it.
    store
        .add_enrolment_code(&one.id, code("race", 600))
        .expect("write");
    let results: Vec<Redemption> = std::thread::scope(|scope| {
        let handles: Vec<_> = (10..14)
            .map(|n| scope.spawn(move || redeem("race", 20, &stick(n))))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .collect()
    });
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Redemption::Done(_)))
            .count(),
        1,
        "{results:?}"
    );

    // Old codes are removed, and only the organization's own.
    store
        .add_enrolment_code(&one.id, code("c", 600))
        .expect("write");
    store
        .add_enrolment_code(&two.id, code("d", 600))
        .expect("write");
    store
        .delete_enrolment_codes_before(&one.id, time(1))
        .expect("write");
    assert_eq!(redeem("c", 30, &stick(20)), Redemption::Invalid);
    assert!(matches!(redeem("d", 30, &stick(21)), Redemption::Done(_)));
}

fn scoped_enrolment_contract(store: &dyn Store) {
    use ck_hub::{CredentialScope, NewEnrolmentCode, Redemption};

    let id = unique();
    let org = store
        .create_organization(&id, "Scoped contest")
        .expect("write")
        .expect("organization");
    let scope = CredentialScope {
        contest_id: "2042".to_owned(),
        valid_from: time(20),
        valid_until: time(300),
    };
    let code = NewEnrolmentCode {
        code_hash: id.clone(),
        created_by_user_id: "u-1".to_owned(),
        team: String::new(),
        site: String::new(),
        contest: "Final".to_owned(),
        machine_number: None,
        created_at: time(0),
        expires_at: time(600),
        credential_scope: Some(scope.clone()),
        hardware: None,
        stick_id: None,
    };
    assert!(store.add_enrolment_code(&org.id, code).expect("mint"));
    let stick = StickId::parse(&id).expect("stick ID");
    let outcome = store
        .redeem_enrolment_code(&id, time(1), &stick, &Token::new("fixture-secret-token"))
        .expect("redeem");
    assert!(matches!(outcome, Redemption::Done(_)));
    let (_, registered) = store.stick(&stick).expect("read").expect("registered");
    assert_eq!(registered.credential_scope, Some(scope));
}

fn preregistered_enrolment_contract(store: &dyn Store) {
    use ck_hub::{NewEnrolmentCode, Redemption};

    let code = unique();
    let org = store
        .create_organization(&code, "Pre-registered contest")
        .expect("write")
        .expect("organization");
    let stick = StickId::parse(&format!("{code}-pre")).expect("stick ID");
    let token = Token::new("claimed-client-token-for-preregistered");
    let make_code = |hash: &str, stick_id: Option<StickId>| NewEnrolmentCode {
        code_hash: hash.to_owned(),
        created_by_user_id: "u-1".to_owned(),
        team: "Team Pre".to_owned(),
        site: "Hall 1".to_owned(),
        contest: "Final".to_owned(),
        machine_number: Some(8),
        created_at: time(0),
        expires_at: time(600),
        credential_scope: None,
        hardware: None,
        stick_id,
    };
    assert!(
        store
            .add_enrolment_code(&org.id, make_code(&code, Some(stick.clone())))
            .expect("mint")
    );
    // Same stick_id cannot be pre-registered a second time.
    assert!(
        !store
            .add_enrolment_code(
                &org.id,
                make_code(&format!("{code}-2"), Some(stick.clone()))
            )
            .expect("conflict")
    );
    let (_, stored) = store.stick(&stick).expect("read").expect("pre-registered");
    assert_eq!(stored.token.expose(), "");
    // Legacy redeem and wrong stick_id claim are refused without activating.
    assert_eq!(
        store
            .redeem_enrolment_code(&code, time(10), &stick, &token)
            .expect("redeem"),
        Redemption::Invalid
    );
    let other = StickId::parse(&format!("{code}-other")).expect("other");
    assert_eq!(
        store
            .claim_enrolment_code(&code, time(10), &other, &token)
            .expect("claim"),
        Redemption::Invalid
    );
    assert!(matches!(
        store
            .claim_enrolment_code(&code, time(10), &stick, &token)
            .expect("claim"),
        Redemption::Done(_)
    ));
    let (_, activated) = store.stick(&stick).expect("read").expect("activated");
    assert_eq!(activated.token, token);

    // Retiring a never-activated pre-registered stick tombstones it immediately.
    let ghost = StickId::parse(&format!("{code}-ghost")).expect("ghost");
    assert!(
        store
            .add_enrolment_code(
                &org.id,
                make_code(&format!("{code}-g"), Some(ghost.clone()))
            )
            .expect("mint")
    );
    assert!(
        store
            .retire_stick(&org.id, &ghost, None, time(20))
            .expect("retire ghost")
    );
    let (_, tomb) = store.stick(&ghost).expect("read").expect("tombstone");
    assert!(tomb.deleted_at.is_some());

    preregistered_deletion_contract(store);
}

fn preregistered_deletion_contract(store: &dyn Store) {
    use ck_hub::{NewEnrolmentCode, Redemption};

    let code = unique();
    let org = store
        .create_organization(&code, "Pre-registered deletion")
        .expect("write")
        .expect("organization");
    let token = Token::new("claimed-client-token-for-preregistered");
    let make_code = |hash: &str, stick_id: Option<StickId>| NewEnrolmentCode {
        code_hash: hash.to_owned(),
        created_by_user_id: "u-1".to_owned(),
        team: "Team Pre".to_owned(),
        site: "Hall 1".to_owned(),
        contest: "Final".to_owned(),
        machine_number: Some(8),
        created_at: time(0),
        expires_at: time(600),
        credential_scope: None,
        hardware: None,
        stick_id,
    };

    // Deleting an unactivated pre-registered stick invalidates its unused reserved code so it
    // cannot be reclaimed with the original stick ID or a fresh unrestricted stick ID.
    let unactivated = StickId::parse(&format!("{code}-unactivated")).expect("unactivated");
    let unactivated_code = format!("{code}-u");
    assert!(
        store
            .add_enrolment_code(
                &org.id,
                make_code(&unactivated_code, Some(unactivated.clone()))
            )
            .expect("mint")
    );
    assert!(
        store
            .archive_stick(&org.id, &unactivated, None, time(21), time(100))
            .expect("archive unactivated")
    );
    assert!(
        store
            .delete_stick(&org.id, &unactivated, time(22))
            .expect("delete unactivated")
    );
    assert_eq!(
        store
            .claim_enrolment_code(&unactivated_code, time(23), &unactivated, &token)
            .expect("claim original"),
        Redemption::Invalid
    );
    let fresh = StickId::parse(&format!("{code}-fresh")).expect("fresh");
    assert_eq!(
        store
            .claim_enrolment_code(&unactivated_code, time(23), &fresh, &token)
            .expect("claim fresh"),
        Redemption::Invalid
    );
    assert_eq!(
        store
            .redeem_enrolment_code(&unactivated_code, time(23), &fresh, &token)
            .expect("redeem fresh"),
        Redemption::Invalid
    );

    // Deleting an activated pre-registered stick keeps its already-used code refused as well.
    let activated = StickId::parse(&format!("{code}-activated")).expect("activated");
    let activated_code = format!("{code}-a");
    assert!(
        store
            .add_enrolment_code(&org.id, make_code(&activated_code, Some(activated.clone())))
            .expect("mint activated")
    );
    assert!(matches!(
        store
            .claim_enrolment_code(&activated_code, time(23), &activated, &token)
            .expect("claim activated"),
        Redemption::Done(_)
    ));
    assert!(
        store
            .archive_stick(&org.id, &activated, None, time(24), time(100))
            .expect("archive activated")
    );
    assert!(
        store
            .delete_stick(&org.id, &activated, time(25))
            .expect("delete activated")
    );
    assert_eq!(
        store
            .claim_enrolment_code(&activated_code, time(26), &activated, &token)
            .expect("reclaim activated"),
        Redemption::Invalid
    );
    assert_eq!(
        store
            .claim_enrolment_code(&activated_code, time(26), &fresh, &token)
            .expect("reclaim activated as fresh"),
        Redemption::Invalid
    );
}

fn recoverable_enrolment_contract(store: &dyn Store) {
    use ck_hub::{CredentialScope, NewEnrolmentCode, Redemption};

    let code = unique();
    let org = store
        .create_organization(&code, "Recoverable contest")
        .expect("write")
        .expect("new organization");
    let credential_scope = CredentialScope {
        contest_id: "2042".to_owned(),
        valid_from: time(60),
        valid_until: time(90_000),
    };
    store
        .add_enrolment_code(
            &org.id,
            NewEnrolmentCode {
                code_hash: code.clone(),
                created_by_user_id: "u-1".to_owned(),
                team: "Team Q".to_owned(),
                site: String::new(),
                contest: "Final".to_owned(),
                machine_number: Some(4),
                created_at: time(0),
                expires_at: time(86_400),
                credential_scope: Some(credential_scope.clone()),
                hardware: None,
                stick_id: None,
            },
        )
        .expect("mint");
    let stick = StickId::parse(&code).expect("stick ID");
    let token = Token::new("fresh-and-persisted-client-token");
    let claim = |at: i64, who: &StickId, key: &Token| {
        store
            .claim_enrolment_code(&code, time(at), who, key)
            .expect("claim")
    };

    // Simultaneous exact retries all acknowledge the single registration.
    std::thread::scope(|scope| {
        let same_proof = || claim(86_300, &stick, &token);
        let peers: Vec<_> = (0..3).map(|_| scope.spawn(same_proof)).collect();
        for peer in peers {
            assert!(matches!(peer.join().expect("thread"), Redemption::Done(_)));
        }
    });
    let registered = store.sticks(&org.id).expect("registered");
    assert_eq!(registered.len(), 1);
    assert_eq!(registered[0].credential_scope, Some(credential_scope));
    assert_eq!(registered[0].machine_number, Some(4));

    // An earlier request can reach the code row after a concurrent retry claims it.
    assert!(matches!(claim(86_299, &stick, &token), Redemption::Done(_)));

    // A new mint's pruning must not shorten the older code's recovery period.
    store
        .delete_enrolment_codes_before(&org.id, time(20))
        .expect("prune");
    assert!(matches!(claim(86_420, &stick, &token), Redemption::Done(_)));
    assert_eq!(
        claim(
            86_420,
            &stick,
            &Token::new("different-persisted-client-token")
        ),
        Redemption::Invalid
    );
    assert!(
        store
            .retire_stick(&org.id, &stick, None, time(86_430))
            .expect("retire")
    );
    assert_eq!(claim(86_431, &stick, &token), Redemption::Invalid);
}

fn hardware_contract(store: &dyn Store) {
    use ck_hub::Hardware;

    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
            .id
    };
    let (one, two) = (make("one"), make("two"));
    let disk = Hardware {
        fingerprint: "ab".repeat(32),
        serial_hint: "1234".to_owned(),
    };
    let stick = |n: &str| StickId::parse(&format!("{id}-{n}")).expect("id");

    // Every write of a disk counts, for its own organization only.
    assert_eq!(
        store
            .record_hardware_write(&one, &disk, None, time(1))
            .expect("write"),
        1
    );
    assert_eq!(
        store
            .record_hardware_write(&one, &disk, Some(&stick("a")), time(2))
            .expect("write"),
        2
    );
    assert_eq!(
        store
            .record_hardware_write(&two, &disk, None, time(3))
            .expect("write"),
        1
    );
    let rows = store.hardware(&one).expect("read");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].write_count, 2);
    assert_eq!(
        (rows[0].first_written_at, rows[0].last_written_at),
        (time(1), time(2))
    );
    assert_eq!(rows[0].current_stick_id, Some(stick("a")));
    // A write that names no stick keeps the current one.
    assert_eq!(
        store
            .record_hardware_write(&one, &disk, None, time(4))
            .expect("write"),
        3
    );
    assert_eq!(
        store.hardware(&one).expect("read")[0].current_stick_id,
        Some(stick("a"))
    );

    // A code minted for a disk counts nothing by itself: a write that never happened (a cancelled
    // prompt, a failed disk) must not show as a rewrite. The stick that trades the code is the
    // write, and becomes the disk's current stick.
    let code = ck_hub::NewEnrolmentCode {
        code_hash: format!("{id}-code"),
        created_by_user_id: "u-1".to_owned(),
        team: "Team".to_owned(),
        site: "Lab".to_owned(),
        contest: "Final".to_owned(),
        machine_number: Some(1),
        created_at: time(0),
        expires_at: time(1000),
        credential_scope: None,
        hardware: Some(disk.clone()),
        stick_id: None,
    };
    store.add_enrolment_code(&one, code).expect("write");
    assert_eq!(store.hardware(&one).expect("read")[0].write_count, 3);
    // A database keeps every stick id for good, so an id from an earlier run must not come again.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    let enrolled = StickId::parse(&format!("{:08x}", nanos % 0xF00_0000)).expect("id");
    let token = Token::new("a-fresh-secret-for-the-stick");
    let done = store
        .redeem_enrolment_code(&format!("{id}-code"), time(5), &enrolled, &token)
        .expect("write");
    assert!(matches!(done, ck_hub::Redemption::Done(_)), "{done:?}");
    let row = &store.hardware(&one).expect("read")[0];
    assert_eq!(row.write_count, 4);
    assert_eq!(row.last_written_at, time(5));
    assert_eq!(row.current_stick_id, Some(enrolled.clone()));

    // The count outlives the stick: deleting it keeps the disk's row.
    assert!(
        store
            .archive_stick(&one, &enrolled, None, time(6), time(100))
            .expect("write")
    );
    assert!(store.delete_stick(&one, &enrolled, time(7)).expect("write"));
    assert_eq!(store.hardware(&one).expect("read")[0].write_count, 4);
    assert_eq!(store.hardware(&two).expect("read")[0].write_count, 1);
}

fn refusals_contract(store: &dyn Store) {
    let id = unique();
    let (one, two) = (format!("{id}-one"), format!("{id}-two"));
    let stick = StickId::parse(&format!("{id}-a")).expect("id");
    let hour = |n: i64| time(n * 3600);
    let counts = |bad_signature: u64, queued: u64| RefusalCounts {
        bad_signature,
        queued,
        ..RefusalCounts::default()
    };
    store
        .add_refusals(&one, &stick, hour(2), counts(1, 0))
        .expect("write");
    store
        .add_refusals(&one, &stick, hour(2), counts(2, 1))
        .expect("added to the same hour");
    store
        .add_refusals(&one, &stick, hour(1), counts(0, 4))
        .expect("write");
    store
        .add_refusals(&two, &stick, hour(2), counts(9, 9))
        .expect("another organization");

    let found = store.refusals(&one, &stick, hour(1)).expect("read");
    assert_eq!(
        found,
        vec![
            RefusalHour {
                hour: hour(1),
                counts: counts(0, 4)
            },
            RefusalHour {
                hour: hour(2),
                counts: counts(3, 1)
            },
        ]
    );
    let later = store.refusals(&one, &stick, hour(2)).expect("read");
    assert_eq!(later.len(), 1);

    store.delete_refusals_before(&one, hour(2)).expect("delete");
    let kept = store.refusals(&one, &stick, hour(0)).expect("read");
    assert_eq!(
        kept.iter().map(|row| row.hour).collect::<Vec<_>>(),
        [hour(2)]
    );
    assert_eq!(
        store.refusals(&two, &stick, hour(0)).expect("read").len(),
        1,
        "another organization keeps its counts"
    );
}

fn participants_read_contract(store: &dyn Store) {
    let id = unique();
    let (one, two) = (format!("{id}-one"), format!("{id}-two"));
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Codeforces, 7)
            .expect("read"),
        None
    );
    let refused = ParticipantsRead {
        judge: JudgeKind::Codeforces,
        contest_id: 7,
        last_success_at: None,
        read_at: time(1),
        outcome: ParticipantsOutcome::refused("contestId: You have no access to this contest"),
    };
    store.put_participants_read(&one, &refused).expect("write");
    let known = ParticipantsRead {
        read_at: time(2),
        outcome: ParticipantsOutcome::Known,
        ..refused.clone()
    };
    // The same contest on the other judge, and in another organization, are kept apart.
    let other_judge = ParticipantsRead {
        judge: JudgeKind::Vjudge,
        ..refused.clone()
    };
    store
        .put_participants_read(&one, &other_judge)
        .expect("write");
    store.put_participants_read(&two, &known).expect("write");
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Codeforces, 7)
            .expect("read"),
        Some(refused)
    );

    store.put_participants_read(&one, &known).expect("replaced");
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Codeforces, 7)
            .expect("read"),
        Some(known.clone())
    );
    let refused_after_success = ParticipantsRead {
        read_at: time(4),
        last_success_at: None,
        outcome: ParticipantsOutcome::refused("a later refusal"),
        ..known.clone()
    };
    store
        .put_participants_read(&one, &refused_after_success)
        .expect("refusal kept");
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Codeforces, 7)
            .expect("read")
            .expect("present")
            .last_success(),
        Some(known.read_at)
    );
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Vjudge, 7)
            .expect("read"),
        Some(other_judge)
    );
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Codeforces, 8)
            .expect("read"),
        None
    );

    // A refusal built without `refused` is kept safe all the same.
    let leaky = ParticipantsRead {
        judge: JudgeKind::Codeforces,
        contest_id: 9,
        last_success_at: None,
        read_at: time(3),
        outcome: ParticipantsOutcome::Refused {
            reason: "failed contest.standings?contestId=9&apiKey=k".to_owned(),
        },
    };
    store.put_participants_read(&one, &leaky).expect("write");
    assert_eq!(
        store
            .participants_read(&one, JudgeKind::Codeforces, 9)
            .expect("read")
            .map(|read| read.outcome),
        Some(ParticipantsOutcome::refused("the judge refused"))
    );
}

fn holes_contract(store: &dyn Store) {
    let id = unique();
    let (one, two) = (format!("{id}-one"), format!("{id}-two"));
    let stick = StickId::parse(&format!("{id}-a")).expect("id");
    // The longest boot id a stick may send.
    let long_boot = "b".repeat(64);
    let hole = |boot: &str, from: u64, to: u64| Hole {
        stick_id: stick.clone(),
        boot_id: boot.to_owned(),
        found_from: from,
        from_seq: from,
        to_seq: to,
        attempts: 0,
        last_asked: time(10),
        state: HoleState::Open,
    };
    let first = hole("boot-1", 5, 9);
    assert!(store.add_hole(&one, &first).expect("write"));
    assert!(
        !store.add_hole(&one, &hole("boot-1", 5, 7)).expect("write"),
        "one hole per stick, boot and start"
    );
    assert!(
        store
            .add_hole(&one, &hole(&long_boot, 2, 2))
            .expect("write")
    );
    // A boot that extends another sorts after it, whatever the ids do.
    for (boot, from) in [("boot-1-x", 1), ("boot-1", 20)] {
        assert!(
            store
                .add_hole(&one, &hole(boot, from, from))
                .expect("write")
        );
    }
    assert!(store.add_hole(&two, &first).expect("another organization"));

    let asked = Hole {
        from_seq: 6,
        attempts: 1,
        last_asked: time(80),
        ..first.clone()
    };
    assert!(store.replace_hole(&one, &first, &asked).expect("write"));
    assert!(
        !store.replace_hole(&one, &first, &asked).expect("write"),
        "a writer that read the old one loses"
    );
    let lost = Hole {
        state: HoleState::Lost,
        ..asked.clone()
    };
    assert!(store.replace_hole(&one, &asked, &lost).expect("write"));

    assert_eq!(
        store.holes(&one, &stick, false).expect("read"),
        [
            hole(&long_boot, 2, 2),
            lost,
            hole("boot-1", 20, 20),
            hole("boot-1-x", 1, 1)
        ]
    );
    assert_eq!(
        store.holes(&one, &stick, true).expect("read"),
        [
            hole(&long_boot, 2, 2),
            hole("boot-1", 20, 20),
            hole("boot-1-x", 1, 1)
        ],
        "only the open ones"
    );
    assert_eq!(store.holes(&two, &stick, true).expect("read"), [first]);
    let other = StickId::parse(&format!("{id}-b")).expect("id");
    assert_eq!(store.holes(&one, &other, false).expect("read"), []);
}

fn event_of_boot_contract(store: &dyn Store) {
    let id = unique();
    let (org, stick) = (format!("{id}-org"), format!("{id}-a"));
    let stick_id = StickId::parse(&stick).expect("id");
    let kept = event(&stick, 3, "alice");
    store
        .append_event(&org, kept.clone(), time(5), None, false)
        .expect("write");
    let found = store
        .event_of_boot(&org, &stick_id, "boot-1", 3)
        .expect("read")
        .expect("kept");
    assert_eq!((found.event, found.received_at), (kept, time(5)));
    for (boot, seq) in [("boot-1", 2), ("boot-2", 3)] {
        assert!(
            store
                .event_of_boot(&org, &stick_id, boot, seq)
                .expect("read")
                .is_none()
        );
    }
    assert!(
        store
            .event_of_boot(&format!("{id}-other"), &stick_id, "boot-1", 3)
            .expect("read")
            .is_none(),
        "another organization's partition"
    );
}

fn pause_contract(store: &dyn Store) {
    let id = unique();
    let (one, two) = (format!("{id}-one"), format!("{id}-two"));
    let (a, b) = (
        StickId::parse(&format!("{id}-a")).expect("id"),
        StickId::parse(&format!("{id}-b")).expect("id"),
    );
    let pause = |stick: &StickId, from: i64, until: i64| ApprovedPause {
        stick_id: stick.clone(),
        from: time(from),
        until: time(until),
        ended_at: None,
        reason: Some("bathroom".to_owned()),
        by_email: "owner@example.org".to_owned(),
    };
    assert!(store.add_pause(&one, &pause(&a, 10, 100)).expect("write"));
    assert!(
        !store.add_pause(&one, &pause(&a, 10, 200)).expect("write"),
        "one pause per stick and start"
    );
    assert!(store.add_pause(&one, &pause(&b, 10, 100)).expect("write"));
    assert!(
        store
            .add_pause(&two, &pause(&a, 10, 100))
            .expect("another organization")
    );

    // Ending one stick's pause changes neither the other stick's nor another organization's.
    assert!(!store.end_pause(&one, &a, time(5)).expect("not yet running"));
    assert!(store.end_pause(&one, &a, time(40)).expect("write"));
    assert!(!store.end_pause(&one, &a, time(50)).expect("already ended"));
    let all = store.pauses(&one, time(0)).expect("read");
    let of = |stick: &StickId| all.iter().find(|p| p.stick_id == *stick).expect("pause");
    assert_eq!(of(&a).end(), time(40));
    assert!(of(&a).covers(time(39)) && !of(&a).covers(time(40)));
    assert_eq!(of(&b).end(), time(100));
    let other = store.pauses(&two, time(0)).expect("read");
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].end(), time(100));
    // Only the pauses that are not over before `since`.
    assert_eq!(store.pauses(&one, time(150)).expect("read"), []);
    // `a` was planned until 100 but ended at 40: at 50 it is over, `b` is not.
    let at_50 = store.pauses(&one, time(50)).expect("read");
    assert_eq!(at_50.len(), 1);
    assert_eq!(at_50[0].stick_id, b);
}

fn offline_contract(store: &dyn Store) {
    let id = unique();
    let (one, two) = (format!("{id}-one"), format!("{id}-two"));
    let stick = StickId::parse(&format!("{id}-a")).expect("id");
    let span = |from: i64| OfflineSpan {
        stick_id: stick.clone(),
        from: time(from),
        to: None,
        hub_outage: false,
    };
    assert!(store.open_offline(&one, &span(10)).expect("write"));
    assert!(
        !store.open_offline(&one, &span(20)).expect("write"),
        "one open silence per stick"
    );
    assert!(
        store
            .open_offline(&two, &span(10))
            .expect("another organization")
    );
    assert_eq!(store.open_offline_spans(&one).expect("read"), [span(10)]);

    let closed = store
        .close_offline(&one, &stick, time(70), true)
        .expect("write")
        .expect("it was open");
    assert_eq!((closed.to, closed.hub_outage), (Some(time(70)), true));
    assert_eq!(
        store
            .close_offline(&one, &stick, time(80), false)
            .expect("write"),
        None,
        "nothing open any more"
    );
    assert_eq!(store.open_offline_spans(&one).expect("read"), []);

    assert!(store.open_offline(&one, &span(100)).expect("a new one"));
    // Another stick of the same organization is in the answer too: the caller groups them.
    let other = StickId::parse(&format!("{id}-b")).expect("id");
    assert!(
        store
            .open_offline(
                &one,
                &OfflineSpan {
                    stick_id: other.clone(),
                    ..span(50)
                }
            )
            .expect("write")
    );
    let all = store.offline_spans(&one, time(0)).expect("read");
    assert!(all.iter().any(|s| s.stick_id == other));
    assert!(
        store
            .close_offline(&one, &other, time(60), false)
            .expect("write")
            .is_some()
    );
    let shown: Vec<_> = all.into_iter().filter(|s| s.stick_id == stick).collect();
    assert_eq!(
        shown.iter().map(|s| (s.from, s.to)).collect::<Vec<_>>(),
        [(time(100), None), (time(10), Some(time(70)))],
        "newest first"
    );
    // An open one is shown however old it is; a closed one only from `since`.
    assert_eq!(
        store
            .offline_spans(&one, time(200))
            .expect("read")
            .iter()
            .filter(|s| s.stick_id == stick)
            .count(),
        1
    );

    store
        .delete_offline_before(&one, time(200))
        .expect("delete");
    let kept: Vec<_> = store
        .offline_spans(&one, time(0))
        .expect("read")
        .into_iter()
        .filter(|s| s.stick_id == stick)
        .collect();
    assert_eq!(kept.len(), 1, "the open one stays");
    assert_eq!(store.open_offline_spans(&two).expect("read").len(), 1);
}

fn expected_config_contract(store: &dyn Store) {
    let id = unique();
    let make = |tag: &str| {
        store
            .create_organization(&format!("{id}-{tag}"), tag)
            .expect("write")
            .expect("a new organization")
            .id
    };
    let (one, two) = (make("one"), make("two"));
    let stick = StickId::parse(&format!("{id}-a")).expect("id");
    let first = "ab".repeat(32);
    let second = "cd".repeat(32);

    assert_eq!(store.expected_configs(&one).expect("read"), Vec::new());
    store
        .record_expected_config(&one, &stick, &first, time(1))
        .expect("write");
    assert_eq!(
        store.expected_configs(&one).expect("read"),
        vec![(stick.clone(), first.clone())]
    );
    // Another organization has its own, and writing again replaces the hash.
    assert_eq!(store.expected_configs(&two).expect("read"), Vec::new());
    store
        .record_expected_config(&one, &stick, &second, time(2))
        .expect("write");
    assert_eq!(
        store.expected_configs(&one).expect("read"),
        vec![(stick.clone(), second)]
    );

    // Deleting an archived stick deletes what was recorded for it.
    let new = ck_hub::Stick {
        created_by_user_id: None,
        sessions: ck_hub::StickSessions::default(),
        stick_id: stick.clone(),
        token: Token::new("a-secret-token-of-the-stick"),
        credential_scope: None,
        retired_at: None,
        archived_at: None,
        delete_after: None,
        deleted_at: None,
        team: String::new(),
        site: String::new(),
        contest: String::new(),
        machine_number: None,
    };
    assert!(store.add_stick(&one, new).expect("write"));
    assert!(
        store
            .archive_stick(&one, &stick, None, time(3), time(9))
            .expect("write")
    );
    assert!(store.delete_stick(&one, &stick, time(4)).expect("write"));
    assert_eq!(store.expected_configs(&one).expect("read"), Vec::new());
}

#[allow(clippy::too_many_lines)]
/// `with_commands` is false for a store that has not moved commands and recordings yet.
fn archive_contract(store: &dyn Store, with_commands: bool) {
    use ck_hub::{CommandState, Kind, Recording, StoredCommand};
    use ck_protocol::{Action, Command};

    let id = unique();
    let org = store
        .create_organization(&format!("{id}-archive"), "Archive")
        .expect("write")
        .expect("a new organization")
        .id;
    let other_org = store
        .create_organization(&format!("{id}-other"), "Other")
        .expect("write")
        .expect("a new organization")
        .id;
    let a = format!("{id}-a");
    let b = format!("{id}-b");
    let a_id = StickId::parse(&a).expect("id");
    let b_id = StickId::parse(&b).expect("id");
    let stick = |stick_id: &StickId| ck_hub::Stick {
        created_by_user_id: None,
        sessions: ck_hub::StickSessions::default(),
        stick_id: stick_id.clone(),
        token: Token::new("a-secret-token-of-the-stick"),
        credential_scope: None,
        retired_at: None,
        archived_at: None,
        delete_after: None,
        deleted_at: None,
        team: "Alpha".to_owned(),
        site: "Lab 1".to_owned(),
        contest: "Spring".to_owned(),
        machine_number: Some(4),
    };
    assert!(store.add_stick(&org, stick(&a_id)).expect("write"));
    assert!(store.add_stick(&org, stick(&b_id)).expect("write"));

    // Everything a stick reports and is sent.
    for id in [&a, &b] {
        store
            .put_site_list(
                &org,
                &SiteScope::Stick(id.clone()),
                Some(&["a.example.org".to_owned()]),
            )
            .expect("write");
        store
            .put_site_list(&org, &SiteScope::StickFirewall(id.clone()), Some(&[]))
            .expect("write");
    }
    store
        .record_heartbeat(&org, heartbeat(&a, "boot-1", 1), time(1))
        .expect("write");
    store
        .append_event(&org, event(&a, 1, "ana"), time(2), None, false)
        .expect("write");
    store
        .record_heartbeat(&org, heartbeat(&b, "boot-1", 1), time(1))
        .expect("write");
    store
        .append_event(&org, event(&b, 1, "bob"), time(2), None, false)
        .expect("write");
    let token = Token::new("a-secret-token-of-the-stick");
    if with_commands {
        let command = StoredCommand {
            signed: ck_crypto::sign_command(
                &token,
                Command {
                    id: format!("{id}-command"),
                    stick_id: a_id.clone(),
                    issued_at: time(3).into(),
                    expires_at: time(900).into(),
                    action: Action::Message {
                        text: "hello".to_owned(),
                    },
                },
            ),
            sent_by_user_id: "u-1".to_owned(),
            sent_by_email: "owner@example.org".to_owned(),
            state: CommandState::Queued,
            refusal: None,
            created_at: time(3),
            delivered_at: None,
            finished_at: None,
            batch: None,
            batch_size: 0,
        };
        store.queue_command(&org, command).expect("write");
        let recording = Recording {
            id: format!("{id}-rec"),
            stick_id: a.clone(),
            file: "screen.mkv".to_owned(),
            kind: Kind::Video,
            size: 9_000_000,
            sha256: "a".repeat(64),
            started_at: Some(time(3)),
            duration_s: Some(600),
            next_chunk: 0,
            created_at: time(3),
            completed_at: None,
            expires_at: None,
        };
        assert!(store.add_recording(&org, &recording).expect("write"));
    }

    // Archiving needs the stick to exist in the organization, and keeps the first time.
    let after = time(100);
    assert!(
        !store
            .archive_stick(
                &org,
                &StickId::parse(&format!("{id}-none")).expect("id"),
                None,
                time(10),
                after
            )
            .expect("write")
    );
    assert!(
        !store
            .archive_stick(&other_org, &a_id, None, time(10), after)
            .expect("write"),
        "another organization cannot archive the stick"
    );
    assert!(
        store
            .archive_stick(&org, &a_id, None, time(10), after)
            .expect("write")
    );
    assert!(
        store
            .archive_stick(&org, &a_id, None, time(20), time(5000))
            .expect("write")
    );
    let (_, kept) = store.stick(&a_id).expect("read").expect("stick");
    assert_eq!(
        (kept.archived_at, kept.delete_after),
        (Some(time(10)), Some(after))
    );
    // Nothing is due before the time, and only the archived stick after it.
    assert_eq!(
        store.sticks_due_for_deletion(&org, time(99)).expect("read"),
        Vec::new()
    );
    assert_eq!(
        store
            .sticks_due_for_deletion(&org, time(100))
            .expect("read"),
        vec![a_id.clone()]
    );

    // Restoring undoes archiving. A stick that is not archived cannot be deleted.
    assert!(!store.restore_stick(&other_org, &a_id).expect("write"));
    assert!(store.restore_stick(&org, &a_id).expect("write"));
    assert!(!store.restore_stick(&org, &a_id).expect("write"));
    let (_, kept) = store.stick(&a_id).expect("read").expect("stick");
    assert_eq!((kept.archived_at, kept.delete_after), (None, None));
    assert!(!store.delete_stick(&org, &a_id, time(200)).expect("write"));
    assert_eq!(store.events(&org, &a_id).expect("read").len(), 1);

    // Deleting removes everything but a tombstone, in its own organization only.
    assert!(
        store
            .archive_stick(&org, &a_id, None, time(10), after)
            .expect("write")
    );
    assert!(
        !store
            .delete_stick(&other_org, &a_id, time(200))
            .expect("write")
    );
    assert!(store.delete_stick(&org, &a_id, time(200)).expect("write"));
    assert!(!store.delete_stick(&org, &a_id, time(300)).expect("write"));
    assert!(store.last_heartbeat(&org, &a_id).expect("read").is_none());
    assert!(
        store
            .heartbeat_seq_of_boot(&org, &a_id, "boot-1")
            .expect("read")
            .is_none()
    );
    assert!(store.events(&org, &a_id).expect("read").is_empty());
    // Only the other stick's lists are left.
    let left = store.site_lists(&org).expect("read");
    assert_eq!(left.len(), 2, "{left:?}");
    for kept in [
        (
            SiteScope::Stick(b.clone()),
            vec!["a.example.org".to_owned()],
        ),
        (SiteScope::StickFirewall(b.clone()), Vec::new()),
    ] {
        assert!(left.contains(&kept), "{left:?}");
    }
    if with_commands {
        assert_eq!(
            store.commands_of(&org, &a_id, 10).expect("read"),
            Vec::new()
        );
        assert_eq!(
            store.recordings_of(&org, &a_id, 10).expect("read"),
            Vec::new()
        );
    }
    let (_, tomb) = store.stick(&a_id).expect("read").expect("tombstone");
    assert_eq!(tomb.deleted_at, Some(time(200)));
    assert!(tomb.retired_at.is_some() && tomb.token != token);
    assert_eq!((tomb.team.as_str(), tomb.contest.as_str()), ("", ""));
    // The id stays taken, and a deleted stick cannot be archived or restored again.
    assert!(!store.add_stick(&org, stick(&a_id)).expect("write"));
    assert!(
        !store
            .archive_stick(&org, &a_id, None, time(300), time(900))
            .expect("write")
    );
    assert!(!store.restore_stick(&org, &a_id).expect("write"));

    // The other stick is untouched.
    assert_eq!(store.events(&org, &b_id).expect("read").len(), 1);
    assert!(store.last_heartbeat(&org, &b_id).expect("read").is_some());
}

/// Two owners who leave at the same moment must not leave the organization without an owner.
fn last_owner_contract(store: Arc<dyn Store>) {
    let hub = Arc::new(
        Hub::new(
            Registry::empty(),
            store,
            None,
            Box::new(OffsetDateTime::now_utc),
        )
        .with_password_cost(PasswordCost {
            memory_kib: 8,
            passes: 1,
        }),
    );
    for round in 0..25 {
        let tag = format!("{}{round}", unique());
        let (a, b) = (format!("a{tag}@example.org"), format!("b{tag}@example.org"));
        let slug = format!("org{tag}");
        let (a_id, b_id) = (
            hub.create_user(&a, "correct horse battery").expect("a").id,
            hub.create_user(&b, "correct horse battery").expect("b").id,
        );
        hub.create_organization(&slug, "Org", &a).expect("org");
        hub.add_member(&slug, &b, Role::Owner).expect("b owner");
        let sessions: Vec<String> = [&a, &b]
            .iter()
            .map(|email| hub.login(email, "correct horse battery").expect("login").0)
            .collect();
        let gate = Arc::new(std::sync::Barrier::new(2));
        let answers: Vec<Result<(), ck_hub::MemberError>> = std::thread::scope(|scope| {
            let leave = |session: String, who: String| {
                let (hub, slug, gate) = (Arc::clone(&hub), slug.clone(), Arc::clone(&gate));
                scope.spawn(move || {
                    gate.wait();
                    hub.remove_member(&session, &slug, &who)
                })
            };
            let first = leave(sessions[0].clone(), a_id.clone());
            let second = leave(sessions[1].clone(), b_id.clone());
            vec![first.join().expect("a"), second.join().expect("b")]
        });
        let left = answers.iter().filter(|answer| answer.is_ok()).count();
        assert_eq!(left, 1, "round {round}: exactly one owner may leave");
        assert!(
            answers.contains(&Err(ck_hub::MemberError::LastOwner)),
            "round {round}: the other is told it is the last owner"
        );

        // Two owners lowering each other, or one lowering the other while leaving: one owner stays
        // (the second call may be refused before it reaches the store).
        for removal in [false, true] {
            let slug = format!("race{removal}{tag}");
            hub.create_organization(&slug, "Org", &a).expect("org");
            hub.add_member(&slug, &b, Role::Owner).expect("b owner");
            let gate = Arc::new(std::sync::Barrier::new(2));
            let answers: Vec<Result<(), ck_hub::MemberError>> = std::thread::scope(|scope| {
                let act = |session: String, who: String, leave: bool| {
                    let (hub, slug, gate) = (Arc::clone(&hub), slug.clone(), Arc::clone(&gate));
                    scope.spawn(move || {
                        gate.wait();
                        if leave {
                            hub.remove_member(&session, &slug, &who)
                        } else {
                            hub.set_member_role(&session, &slug, &who, Role::Viewer)
                        }
                    })
                };
                let first = act(sessions[0].clone(), b_id.clone(), false);
                let second = act(
                    sessions[usize::from(!removal)].clone(),
                    a_id.clone(),
                    removal,
                );
                vec![first.join().expect("a"), second.join().expect("b")]
            });
            assert_eq!(
                answers.iter().filter(|answer| answer.is_ok()).count(),
                1,
                "round {round}, removal {removal}: exactly one succeeds"
            );
            let stayed = &sessions[usize::from(answers[0].is_err())];
            let owners = hub
                .members_of(stayed, &slug)
                .expect("members")
                .iter()
                .filter(|member| member.role == Role::Owner)
                .count();
            assert_eq!(
                owners, 1,
                "round {round}, removal {removal}: one owner stays"
            );
        }
    }
}

fn repeat_event_contract_in(store: &dyn Store, org: &str) {
    let stick = StickId::parse("stick-repeat").expect("id");
    let mut first = event("stick-repeat", 1, "ana");
    first.boot_id = unique();
    assert!(
        store
            .append_event(org, first.clone(), time(0), None, false)
            .expect("first")
    );
    assert!(
        !store
            .append_event(org, first, time(1), None, false)
            .expect("repeat")
    );
    assert_eq!(store.events(org, &stick).expect("read").len(), 1);
    assert_eq!(store.event_count(org, &stick).expect("count"), 1);
}

/// The count the Hub holds against its per-stick event budget adds up the boots of one stick, and
/// leaves out the events of another stick and of another organization.
fn event_count_contract(store: &dyn Store) {
    let org = store
        .ensure_organization(&unique(), "Count")
        .expect("organization")
        .id;
    let other_org = store
        .ensure_organization(&unique(), "Other count")
        .expect("organization")
        .id;
    let stick = StickId::parse("stick-count").expect("id");
    let (boot_a, boot_b) = (unique(), unique());
    for (organization, name, boot, seq) in [
        (&org, "stick-count", &boot_a, 1),
        (&org, "stick-count", &boot_a, 2),
        (&org, "stick-count", &boot_b, 1),
        (&org, "stick-near", &boot_a, 1),
        (&other_org, "stick-count", &boot_a, 1),
    ] {
        let mut sent = event(name, seq, "ana");
        sent.boot_id.clone_from(boot);
        assert!(
            store
                .append_event(organization, sent, time(0), None, false)
                .expect("append")
        );
    }
    assert_eq!(store.event_count(&org, &stick).expect("count"), 3);
}

fn late_arrival_contract_in(store: &dyn Store, org: &str) {
    let id = unique();
    let stick = StickId::parse(&id).expect("id");
    for (seq, received) in [(2, 20), (1, 10)] {
        store
            .append_event(org, event(&id, seq, "ana"), time(received), None, false)
            .expect("kept");
    }
    let order: Vec<u64> = store
        .events(org, &stick)
        .expect("read")
        .iter()
        .map(|stored| stored.event.seq)
        .collect();
    assert_eq!(order, [1, 2]);
    let last = store
        .last_event_of_boot(org, &stick, "boot-1")
        .expect("read")
        .expect("an event");
    assert_eq!(last.event.seq, 2);

    // A later boot reports first, then the queue brings the earlier boot.
    for (boot, received) in [("second", 20), ("first", 10)] {
        let heartbeat = heartbeat(&id, boot, 1);
        let refused = store
            .record_heartbeat(org, heartbeat, time(received))
            .expect("recorded");
        assert_eq!(refused, None);
    }
    let seen = store
        .last_heartbeat(org, &stick)
        .expect("read")
        .expect("a heartbeat");
    assert_eq!(seen.heartbeat.boot_id, "second");
    assert_eq!(seen.received_at, time(20));
    assert_eq!(seen.count, 2);

    // A newer heartbeat with an earlier time widens the span and never turns it round.
    store
        .record_heartbeat(org, heartbeat(&id, "second", 2), time(15))
        .expect("recorded");
    let span = store
        .boot_spans(org, &stick, time(0))
        .expect("spans")
        .into_iter()
        .find(|span| span.boot_id == "second")
        .expect("the boot");
    assert_eq!((span.first_seen, span.last_seen), (time(15), time(20)));

    for at in [5, 30] {
        store
            .saw_boot(org, &stick, "second", time(at))
            .expect("seen");
    }
    let span = store
        .boot_spans(org, &stick, time(0))
        .expect("spans")
        .into_iter()
        .find(|span| span.boot_id == "second")
        .expect("the boot");
    assert_eq!((span.first_seen, span.last_seen), (time(5), time(30)));
}

/// The local Cosmos DB emulator, or `None` (with a reason on stderr) to skip. With
/// `CK_TEST_COSMOS_REQUIRED=1` a missing endpoint fails the test instead, so CI cannot pass
/// silently. For example `CK_TEST_COSMOS_ENDPOINT=http://127.0.0.1:8081/` with the emulator's
/// well-known key in `CK_TEST_COSMOS_KEY`.
#[cfg(feature = "cosmos-emulator")]
fn cosmos_store() -> Option<ck_hub::CosmosStore> {
    let (Ok(endpoint), Ok(key)) = (
        std::env::var("CK_TEST_COSMOS_ENDPOINT"),
        std::env::var("CK_TEST_COSMOS_KEY"),
    ) else {
        assert!(
            std::env::var("CK_TEST_COSMOS_REQUIRED").as_deref() != Ok("1"),
            "CK_TEST_COSMOS_REQUIRED=1 but CK_TEST_COSMOS_ENDPOINT or CK_TEST_COSMOS_KEY is not set"
        );
        eprintln!(
            "skipped: set CK_TEST_COSMOS_ENDPOINT and CK_TEST_COSMOS_KEY to run against Cosmos DB"
        );
        return None;
    };
    let region = "West Europe";
    ck_hub::CosmosStore::create_emulator_container(&endpoint, &key, region, "ckhub-test", "hub")
        .expect("create");
    Some(
        ck_hub::CosmosStore::connect(
            &endpoint,
            region,
            "ckhub-test",
            "hub",
            ck_hub::CosmosAuth::Key(key),
        )
        .expect("connect"),
    )
}

/// The groups the Cosmos DB store has moved so far; each group joins this list when it moves.
#[cfg(feature = "cosmos-emulator")]
#[test]
fn the_cosmos_store_keeps_the_moved_part_of_its_contract() {
    let Some(store) = cosmos_store() else { return };
    // What the readiness probe reads: an id nobody writes, which must still count as an answer.
    store.ping().expect("the database answers");
    let id = unique();
    // The partition is the organization id; Cosmos DB needs no organization row for it yet.
    let org = format!("{id}-org");
    heartbeats_and_events_contract(&store, &org, &format!("{id}-a"), &format!("{id}-b"));
    let a_id = StickId::parse(&format!("{id}-a")).expect("id");
    sticks_contract(&store, &org, &a_id);
    retirement_contract(&store, &org, &a_id);
    enrolment_contract(&store);
    scoped_enrolment_contract(&store);
    preregistered_enrolment_contract(&store);
    recoverable_enrolment_contract(&store);
    hardware_contract(&store);
    expected_config_contract(&store);
    refusals_contract(&store);
    participants_read_contract(&store);
    offline_contract(&store);
    pause_contract(&store);
    holes_contract(&store);
    event_of_boot_contract(&store);
    // The commands and recordings part of the archive contract waits for their group.
    archive_contract(&store, true);
    late_arrival_contract_in(&store, &format!("{id}-late"));
    repeat_event_contract_in(&store, &format!("{id}-repeat"));
    event_count_contract(&store);
    concurrent_heartbeats_in(&store, &format!("{id}-race"));
    identity_contract(&store);
    hostile_ids_contract(&store);
    profiles_contract(&store);
    big_wallpaper_contract(&store, &format!("{id}-wall"));
    contests_contract(&store);
    activity_contract(&store);
    allowed_sites_contract(&store);
    judge_contract(&store);
    organizations_are_kept_apart(&store);
    heartbeats_and_events_are_kept_apart(
        &store,
        &format!("{id}-one"),
        &format!("{id}-two"),
        &format!("{id}-apart"),
    );
    commands_contract(&store);
    recordings_contract(&store);
    last_owner_contract(Arc::new(cosmos_store().expect("a second connection")));
}

// One long scenario on purpose: its steps share the same organization and people.
#[allow(clippy::too_many_lines)]
fn invitations_contract(store: &dyn Store) {
    let id = unique();
    let org = store
        .create_organization(&format!("{id}-invite"), "Invite")
        .expect("write")
        .expect("a new organization")
        .id;
    let person = |name: &str| {
        store
            .create_user(NewUser {
                email: format!("{id}-{name}@example.org"),
                password_hash: "hash".to_owned(),
                email_verified_at: Some(time(0)),
                created_at: time(0),
                pending: name == "cy",
            })
            .expect("write")
            .expect("a new account")
    };
    let (ana, bo, cy) = (person("ana"), person("bo"), person("cy"));
    let waits = |id: &str| {
        let waiting = store.pending_users().expect("read");
        waiting.iter().any(|user| user.id == id)
    };
    assert!(waits(&cy.id) && !waits(&bo.id));
    store.approve_user(&cy.id).expect("write");
    assert!(!waits(&cy.id));
    let invited = format!("{id}-asked@example.org");
    store
        .put_invitation(
            &org,
            &invited,
            Role::Viewer,
            &format!("{id}-asked"),
            None,
            time(10),
        )
        .expect("write");
    let open = |at| {
        store
            .open_invitations_for(&invited.to_uppercase(), at)
            .expect("read")
            .len()
    };
    assert_eq!((open(time(9)), open(time(10))), (1, 0));
    store
        .take_invitation(&format!("{id}-asked"), time(0))
        .expect("write");
    assert_eq!(open(time(0)), 0);
    let hash = |name: &str| format!("{id}-hash-{name}");

    // One open invitation per organization and address, capitals aside: inviting again replaces it.
    let first = store
        .put_invitation(
            &org,
            &bo.email,
            Role::Viewer,
            &hash("one"),
            Some(&ana.id),
            time(100),
        )
        .expect("write");
    let second = store
        .put_invitation(
            &org,
            &bo.email.to_uppercase(),
            Role::Admin,
            &hash("two"),
            None,
            time(200),
        )
        .expect("write");
    assert_ne!(first.id, second.id);
    assert_eq!(second.role, Role::Admin);
    assert_eq!(second.invited_by, None);
    assert_eq!(
        store.invitation_for_token(&hash("one")).expect("read"),
        None,
        "replaced"
    );
    assert_eq!(
        store.invitation_for_token(&hash("two")).expect("read"),
        Some(second.clone())
    );
    assert_eq!(
        store.invitations_of(&org).expect("read"),
        vec![second.clone()]
    );

    // Taking uses it up, and only gives it back before it ended.
    assert_eq!(
        store
            .take_invitation(&hash("two"), time(150))
            .expect("write"),
        Some(second.clone())
    );
    assert_eq!(
        store
            .take_invitation(&hash("two"), time(150))
            .expect("write"),
        None
    );
    store
        .put_invitation(
            &org,
            &cy.email,
            Role::Viewer,
            &hash("late"),
            None,
            time(100),
        )
        .expect("write");
    assert_eq!(
        store
            .take_invitation(&hash("late"), time(100))
            .expect("write"),
        None
    );
    assert_eq!(
        store.invitation_for_token(&hash("late")).expect("read"),
        None,
        "gone either way"
    );

    // Listed by address, revoked by id within the organization only.
    let kept = store
        .put_invitation(
            &org,
            &cy.email,
            Role::Viewer,
            &hash("cy"),
            Some(&ana.id),
            time(300),
        )
        .expect("write");
    let other_org = store
        .create_organization(&format!("{id}-other"), "Other")
        .expect("write")
        .expect("a new organization")
        .id;
    assert!(
        !store
            .delete_invitation(&other_org, &kept.id)
            .expect("write")
    );
    assert!(store.delete_invitation(&org, &kept.id).expect("write"));
    assert!(!store.delete_invitation(&org, &kept.id).expect("write"));
    store
        .put_invitation(&org, &cy.email, Role::Viewer, &hash("old"), None, time(10))
        .expect("write");
    store.delete_expired_invitations(time(50)).expect("write");
    assert_eq!(store.invitations_of(&org).expect("read"), []);

    // Members: listed by email, removed once, owners counted.
    assert!(store.add_member(&org, &ana.id, Role::Owner).expect("write"));
    assert!(store.add_member(&org, &cy.id, Role::Viewer).expect("write"));
    assert!(store.add_member(&org, &bo.id, Role::Admin).expect("write"));
    let listed = store.members_of(&org).expect("read");
    assert_eq!(
        listed
            .iter()
            .map(|m| (m.email.clone(), m.role))
            .collect::<Vec<_>>(),
        vec![
            (ana.email.clone(), Role::Owner),
            (bo.email.clone(), Role::Admin),
            (cy.email.clone(), Role::Viewer),
        ]
    );
    assert_eq!(
        store.remove_member(&org, &ana.id).expect("write"),
        Removal::LastOwner
    );
    assert_eq!(
        store.remove_member(&org, &cy.id).expect("write"),
        Removal::Removed
    );
    assert_eq!(
        store.remove_member(&org, &cy.id).expect("write"),
        Removal::NotMember
    );
    assert_eq!(store.members_of(&org).expect("read").len(), 2);
    assert_eq!(
        store
            .set_member_role(&org, &ana.id, Role::Admin)
            .expect("write"),
        RoleChange::LastOwner
    );
    assert_eq!(
        store
            .set_member_role(&org, &bo.id, Role::Owner)
            .expect("write"),
        RoleChange::Changed
    );
    assert_eq!(
        store
            .set_member_role(&org, &ana.id, Role::Viewer)
            .expect("write"),
        RoleChange::Changed
    );
    assert_eq!(
        store
            .set_member_role(&org, &cy.id, Role::Admin)
            .expect("write"),
        RoleChange::NotMember
    );
    assert_eq!(
        store
            .members_of(&org)
            .expect("read")
            .iter()
            .map(|m| m.role)
            .collect::<Vec<_>>(),
        vec![Role::Viewer, Role::Owner]
    );

    // Staff flag, and the list of organizations.
    assert!(
        !store
            .user(&ana.id)
            .expect("read")
            .expect("user")
            .is_platform_staff
    );
    store.set_staff(&ana.id, true).expect("write");
    assert!(
        store
            .user(&ana.id)
            .expect("read")
            .expect("user")
            .is_platform_staff
    );
    store.set_staff(&ana.id, false).expect("write");
    assert!(
        !store
            .user(&ana.id)
            .expect("read")
            .expect("user")
            .is_platform_staff
    );
    let slugs: Vec<String> = store
        .organizations()
        .expect("read")
        .into_iter()
        .map(|o| o.slug)
        .collect();
    assert!(slugs.contains(&format!("{id}-invite")) && slugs.contains(&format!("{id}-other")));
}
