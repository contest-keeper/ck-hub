//! A Cosmos DB store for a test: its own container on the local emulator, made for the test and
//! removed with it, so tests do not see each other's data and the fixed organization slug and
//! e-mail addresses of the tests can stay.
//!
//! The Cosmos store blocks on a runtime of its own, which panics inside an async task, and a test
//! calls the Hub straight from one. [`TestCosmos`] therefore runs every call (and the creation and
//! drop) on a thread of its own, which has no runtime around it. Production code is unchanged.
//!
//! `impl Store` below lists the trait's required methods, so a new one fails to compile here. A new
//! method with a default body would not be delegated: add it to the list by hand.
//!
//! Without `CK_TEST_COSMOS_ENDPOINT` and `CK_TEST_COSMOS_KEY` a test is skipped, with a line on
//! stderr, unless `CK_TEST_COSMOS_REQUIRED=1`, which CI sets: then it fails.

use ::time::OffsetDateTime;
use ck_hub::*;
use ck_hub::{DocFile, DocUpload};
use ck_protocol::{CommandAck, Event, EventKind, Heartbeat, StickId, Token};

/// The methods of `Store`, written once: `store_methods!(name)` calls `name! { .. }` with them.
macro_rules! store_methods {
    ($callback:ident) => {
        $callback! {
        fn commit_stick_sessions(&self, organization: &str, stick: &Stick, next: &StickSessions) -> Result<bool, StoreError>;
        fn saw_boot(&self, organization: &str, stick: &StickId, boot: &str, at: OffsetDateTime) -> Result<(), StoreError>;
        fn record_heartbeat_from(&self, organization: &str, heartbeat: Heartbeat, received_at: OffsetDateTime, network: Option<std::net::IpAddr>, queued: bool) -> Result<Option<u64>, StoreError>;
        fn heartbeat_networks(&self, organization: &str, stick: &StickId, start: OffsetDateTime, end: OffsetDateTime) -> Result<Vec<std::net::IpAddr>, StoreError>;
        fn last_heartbeat(&self, organization: &str, stick: &StickId) -> Result<Option<SeenHeartbeat>, StoreError>;
        fn last_heartbeats(&self, organization: &str) -> Result<std::collections::HashMap<StickId, SeenHeartbeat>, StoreError>;
        fn holes_of_sticks(&self, organization: &str) -> Result<std::collections::HashMap<StickId, Vec<Hole>>, StoreError>;
        fn boot_spans_of_sticks(&self, organization: &str, heard_since: OffsetDateTime) -> Result<std::collections::HashMap<StickId, Vec<BootSpan>>, StoreError>;
        fn boot_spans(&self, organization: &str, stick: &StickId, heard_since: OffsetDateTime) -> Result<Vec<BootSpan>, StoreError>;
        fn heartbeat_seq_of_boot(&self, organization: &str, stick: &StickId, boot: &str) -> Result<Option<u64>, StoreError>;
        fn append_event(&self, organization: &str, event: Event, received_at: OffsetDateTime, integrity: Option<String>, online_keyed: bool) -> Result<bool, StoreError>;
        fn last_event_of_boot(&self, organization: &str, stick: &StickId, boot: &str) -> Result<Option<StoredEvent>, StoreError>;
        fn device_events(&self, organization: &str, stick: &StickId) -> Result<Vec<StoredEvent>, StoreError>;
        fn events_of_kinds(&self, organization: &str, stick: &StickId, kinds: &[EventKind]) -> Result<Vec<StoredEvent>, StoreError>;
        fn boot_first_seen(&self, organization: &str, stick: &StickId) -> Result<std::collections::HashMap<String, OffsetDateTime>, StoreError>;
        fn roster_events(&self, organization: &str, stick: &StickId) -> Result<Vec<StoredEvent>, StoreError>;
        fn bound_handle(&self, organization: &str, stick: &StickId, contest: &str, round: Round, first: Option<&BoundHandle>) -> Result<Option<BoundHandle>, StoreError>;
        fn stick_fold(&self, organization: &str, stick: &StickId) -> Result<Option<String>, StoreError>;
        fn put_stick_fold(&self, organization: &str, stick: &StickId, fold: &str) -> Result<(), StoreError>;
        fn delete_stick_fold(&self, organization: &str, stick: &StickId) -> Result<(), StoreError>;
        fn event_cursor(&self, organization: &str, stick: &StickId) -> Result<EventCursor, StoreError>;
        fn add_judge_submissions(&self, organization: &str, judge: &str, submissions: &[JudgeSubmission], received_at: OffsetDateTime) -> Result<usize, StoreError>;
        fn judge_revision(&self, organization: &str) -> Result<u64, StoreError>;
        fn add_contest_note(&self, organization: &str, contest: &str, note: &OrganizerNote) -> Result<(), StoreError>;
        fn contest_notes_of(&self, organization: &str, contest: &str, limit: u32) -> Result<Vec<OrganizerNote>, StoreError>;
        fn remove_organizer_note(&self, organization: &str, note: &str) -> Result<(), StoreError>;
        fn organizer_notes_of(&self, organization: &str, stick: &StickId, limit: u32) -> Result<Vec<OrganizerNote>, StoreError>;
        fn put_participants_read(&self, organization: &str, read: &ParticipantsRead) -> Result<(), StoreError>;
        fn participants_read(&self, organization: &str, judge: JudgeKind, contest_id: u64) -> Result<Option<ParticipantsRead>, StoreError>;
        fn submission_events(&self, organization: &str) -> Result<Vec<SubmitEvent>, StoreError>;
        fn create_user(&self, user: NewUser) -> Result<Option<User>, StoreError>;
        fn user_by_email(&self, email: &str) -> Result<Option<User>, StoreError>;
        fn user(&self, id: &str) -> Result<Option<User>, StoreError>;
        fn create_organization_with_data_key(&self, slug: &str, name: &str, data_key: Option<&ck_hub::OrganizationDataKey>) -> Result<Option<Organization>, StoreError>;
        fn organization_data_key(&self, organization: &str) -> Result<Option<ck_hub::OrganizationDataKey>, StoreError>;
        fn set_organization_data_key_if_missing(&self, organization: &str, key: &ck_hub::OrganizationDataKey) -> Result<ck_hub::OrganizationDataKey, StoreError>;
        fn ensure_organization(&self, slug: &str, name: &str) -> Result<Organization, StoreError>;
        fn organization_by_slug(&self, slug: &str) -> Result<Option<Organization>, StoreError>;
        fn add_member(&self, organization_id: &str, user_id: &str, role: Role) -> Result<bool, StoreError>;
        fn membership(&self, organization_id: &str, user_id: &str) -> Result<Option<Role>, StoreError>;
        fn memberships(&self, user_id: &str) -> Result<Vec<Membership>, StoreError>;
        fn create_session(&self, token_hash: &str, user_id: &str, expires_at: OffsetDateTime) -> Result<(), StoreError>;
        fn session(&self, token_hash: &str) -> Result<Option<(String, OffsetDateTime)>, StoreError>;
        fn delete_session(&self, token_hash: &str) -> Result<(), StoreError>;
        fn delete_expired_sessions(&self, now: OffsetDateTime) -> Result<(), StoreError>;
        fn mark_email_verified(&self, user_id: &str, at: OffsetDateTime) -> Result<(), StoreError>;
        fn set_password_hash(&self, user_id: &str, password_hash: &str) -> Result<(), StoreError>;
        fn delete_sessions_of(&self, user_id: &str) -> Result<(), StoreError>;
        fn put_email_token(&self, token_hash: &str, user_id: &str, purpose: TokenPurpose, expires_at: OffsetDateTime) -> Result<(), StoreError>;
        fn take_email_token(&self, token_hash: &str, purpose: TokenPurpose, now: OffsetDateTime) -> Result<Option<String>, StoreError>;
        fn delete_expired_email_tokens(&self, now: OffsetDateTime) -> Result<(), StoreError>;
        fn delete_unverified_users_before(&self, before: OffsetDateTime) -> Result<(), StoreError>;
        fn delete_stale_pending_users_before(&self, before: OffsetDateTime, now: OffsetDateTime) -> Result<(), StoreError>;
        fn put_invitation(&self, organization_id: &str, email: &str, role: Role, token_hash: &str, invited_by: Option<&str>, expires_at: OffsetDateTime) -> Result<Invitation, StoreError>;
        fn invitation_for_token(&self, token_hash: &str) -> Result<Option<Invitation>, StoreError>;
        fn take_invitation(&self, token_hash: &str, now: OffsetDateTime) -> Result<Option<Invitation>, StoreError>;
        fn invitations_of(&self, organization_id: &str) -> Result<Vec<Invitation>, StoreError>;
        fn delete_invitation(&self, organization_id: &str, id: &str) -> Result<bool, StoreError>;
        fn delete_expired_invitations(&self, now: OffsetDateTime) -> Result<(), StoreError>;
        fn members_of(&self, organization_id: &str) -> Result<Vec<Member>, StoreError>;
        fn remove_member(&self, organization_id: &str, user_id: &str) -> Result<Removal, StoreError>;
        fn set_member_role(&self, organization_id: &str, user_id: &str, role: Role) -> Result<RoleChange, StoreError>;
        fn set_staff(&self, user_id: &str, staff: bool) -> Result<(), StoreError>;
        fn approve_user(&self, user_id: &str) -> Result<(), StoreError>;
        fn set_totp(&self, user_id: &str, sealed: Option<&str>) -> Result<(), StoreError>;
        fn pending_users(&self) -> Result<Vec<User>, StoreError>;
        fn open_invitations_for(&self, email: &str, now: OffsetDateTime) -> Result<Vec<Invitation>, StoreError>;
        fn organizations(&self) -> Result<Vec<Organization>, StoreError>;
        fn add_stick(&self, organization: &str, stick: Stick) -> Result<bool, StoreError>;
        fn retire_stick(&self, organization: &str, id: &StickId, file: Option<&Stick>, now: OffsetDateTime) -> Result<bool, StoreError>;
        fn record_hardware_write(&self, organization: &str, hardware: &Hardware, stick: Option<&StickId>, now: OffsetDateTime) -> Result<u32, StoreError>;
        fn hardware(&self, organization: &str) -> Result<Vec<StickHardware>, StoreError>;
        fn record_expected_config(&self, organization: &str, stick: &StickId, sha256: &str, now: OffsetDateTime) -> Result<(), StoreError>;
        fn expected_configs(&self, organization: &str) -> Result<Vec<(StickId, String)>, StoreError>;
        fn archive_stick(&self, organization: &str, id: &StickId, file: Option<&Stick>, now: OffsetDateTime, delete_after: OffsetDateTime) -> Result<bool, StoreError>;
        fn restore_stick(&self, organization: &str, id: &StickId) -> Result<bool, StoreError>;
        fn sticks_due_for_deletion(&self, organization: &str, now: OffsetDateTime) -> Result<Vec<StickId>, StoreError>;
        fn delete_stick(&self, organization: &str, id: &StickId, now: OffsetDateTime) -> Result<bool, StoreError>;
        fn add_refusals(&self, organization: &str, stick: &StickId, hour: OffsetDateTime, counts: RefusalCounts) -> Result<(), StoreError>;
        fn refusals(&self, organization: &str, stick: &StickId, since: OffsetDateTime) -> Result<Vec<RefusalHour>, StoreError>;
        fn delete_refusals_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
        fn stick(&self, id: &StickId) -> Result<Option<(String, Stick)>, StoreError>;
        fn sticks(&self, organization: &str) -> Result<Vec<Stick>, StoreError>;
        fn put_profile(&self, organization: &str, profile: NewProfile, now: OffsetDateTime) -> Result<(), StoreError>;
        fn profiles(&self, organization: &str) -> Result<Vec<ProfileSummary>, StoreError>;
        fn profile(&self, organization: &str, id: &str) -> Result<Option<Profile>, StoreError>;
        fn profile_wallpaper(&self, organization: &str, id: &str) -> Result<Option<Wallpaper>, StoreError>;
        fn delete_profile(&self, organization: &str, id: &str) -> Result<bool, StoreError>;
        fn doc_upload(&self, org: &str, id: &str) -> Result<Option<DocUpload>, StoreError>;
        fn doc_uploads(&self, org: &str) -> Result<Vec<DocUpload>, StoreError>;
        fn reserve_doc(&self, org: &str, upload: &DocUpload) -> Result<Option<DocUpload>, StoreError>;
        fn publish_doc(&self, org: &str, upload: &DocUpload, sha: &str) -> Result<Option<DocUpload>, StoreError>;
        fn forget_doc(&self, org: &str, upload: &DocUpload) -> Result<bool, StoreError>;
        fn contest_docs(&self, org: &str, contest: &str) -> Result<Option<Vec<DocFile>>, StoreError>;
        fn save_contest_docs(&self, org: &str, contest: &str, files: &[DocFile]) -> Result<bool, StoreError>;

        fn contest_names(&self, org: &str, contest: &str) -> Result<Vec<RosterName>, StoreError>;
        fn save_contest_names(&self, org: &str, contest: &str, names: &[RosterName]) -> Result<bool, StoreError>;

        fn put_contest(&self, organization: &str, contest: &Contest) -> Result<(), StoreError>;
        fn contest(&self, organization: &str, name: &str) -> Result<Option<Contest>, StoreError>;
        fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError>;
        fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError>;
        fn contest_password(&self, organization: &str, name: &str, fresh: &str) -> Result<String, StoreError>;
        fn put_site_list(&self, organization: &str, scope: &SiteScope, sites: Option<&[String]>) -> Result<(), StoreError>;
        fn site_list(&self, organization: &str, scope: &SiteScope) -> Result<Option<Vec<String>>, StoreError>;
        fn site_lists(&self, organization: &str) -> Result<Vec<(SiteScope, Vec<String>)>, StoreError>;
        fn add_terms_acceptance(&self, organization: &str, entry: &TermsAcceptance) -> Result<(), StoreError>;
        fn terms_acceptances(&self, organization: &str) -> Result<Vec<TermsAcceptance>, StoreError>;
        fn activity_of(&self, organization: &str, limit: u32) -> Result<Vec<Activity>, StoreError>;
        fn delete_activity_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
        fn pending_commands(&self, organization: &str, stick: &StickId, now: OffsetDateTime) -> Result<Vec<StoredCommand>, StoreError>;
        fn mark_commands_delivered(&self, organization: &str, ids: &[String], now: OffsetDateTime) -> Result<(), StoreError>;
        fn record_command_ack(&self, organization: &str, stick: &StickId, ack: &CommandAck, now: OffsetDateTime) -> Result<bool, StoreError>;
        fn commands_of(&self, organization: &str, stick: &StickId, limit: u32) -> Result<Vec<StoredCommand>, StoreError>;
        fn messages_of(&self, organization: &str, stick: &StickId, limit: u32) -> Result<Vec<StoredCommand>, StoreError>;
        fn command(&self, organization: &str, id: &str) -> Result<Option<StoredCommand>, StoreError>;
        fn delete_commands_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
        fn add_enrolment_code(&self, organization: &str, code: NewEnrolmentCode) -> Result<bool, StoreError>;
        fn redeem_enrolment_code(&self, code_hash: &str, now: OffsetDateTime, stick: &StickId, token: &Token) -> Result<Redemption, StoreError>;
        fn claim_enrolment_code(&self, code_hash: &str, now: OffsetDateTime, stick: &StickId, token: &Token) -> Result<Redemption, StoreError>;
        fn delete_enrolment_codes_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
        fn add_recording(&self, organization: &str, recording: &Recording) -> Result<bool, StoreError>;
        fn recording(&self, organization: &str, id: &str) -> Result<Option<Recording>, StoreError>;
        fn recordings_of(&self, organization: &str, stick: &StickId, limit: u32) -> Result<Vec<Recording>, StoreError>;
        fn recording_of_file(&self, organization: &str, stick: &StickId, file: &str) -> Result<Option<Recording>, StoreError>;
        fn upload_totals(&self, organization: &str, stick: &StickId) -> Result<(u64, u64), StoreError>;
        fn evidence_recordings_of(&self, organization: &str, stick: &StickId, limit: u32) -> Result<Vec<Recording>, StoreError>;
        fn last_recording_upload(&self, organization: &str, stick: &StickId) -> Result<Option<OffsetDateTime>, StoreError>;
        fn advance_recording(&self, organization: &str, id: &str, index: u32) -> Result<bool, StoreError>;
        fn complete_recording(&self, organization: &str, id: &str, now: OffsetDateTime, expires_at: OffsetDateTime) -> Result<bool, StoreError>;
        fn due_recordings(&self, organization: &str, now: OffsetDateTime, abandoned_before: OffsetDateTime) -> Result<Vec<Recording>, StoreError>;
        fn delete_recording(&self, organization: &str, id: &str) -> Result<(), StoreError>;
        fn replace_recording(&self, organization: &str, old_id: &str, new_id: &str, now: OffsetDateTime, expires_at: OffsetDateTime) -> Result<bool, StoreError>;
        fn open_offline(&self, organization: &str, span: &OfflineSpan) -> Result<bool, StoreError>;
        fn close_offline(&self, organization: &str, stick: &StickId, to: OffsetDateTime, hub_outage: bool) -> Result<Option<OfflineSpan>, StoreError>;
        fn offline_spans(&self, organization: &str, since: OffsetDateTime) -> Result<Vec<OfflineSpan>, StoreError>;
        fn open_offline_spans(&self, organization: &str) -> Result<Vec<OfflineSpan>, StoreError>;
        fn add_pause(&self, organization: &str, pause: &ApprovedPause) -> Result<bool, StoreError>;
        fn end_pause(&self, organization: &str, stick: &StickId, at: OffsetDateTime) -> Result<bool, StoreError>;
        fn pauses(&self, organization: &str, since: OffsetDateTime) -> Result<Vec<ApprovedPause>, StoreError>;
        fn delete_offline_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
        fn add_hole(&self, organization: &str, hole: &Hole) -> Result<bool, StoreError>;
        fn replace_hole(&self, organization: &str, seen: &Hole, hole: &Hole) -> Result<bool, StoreError>;
        fn holes(&self, organization: &str, stick: &StickId, open_only: bool) -> Result<Vec<Hole>, StoreError>;
        fn event_of_boot(&self, organization: &str, stick: &StickId, boot: &str, seq: u64) -> Result<Option<StoredEvent>, StoreError>;
        fn privacy_notice(&self, organization: &str) -> Result<Option<String>, StoreError>;
        fn put_privacy_notice(&self, organization: &str, text: Option<&str>) -> Result<(), StoreError>;
        fn retention(&self, organization: &str) -> Result<RetentionSettings, StoreError>;
        fn put_retention(&self, organization: &str, settings: &RetentionSettings) -> Result<(), StoreError>;
        fn contestant_docs(&self, organization: &str, stick: &StickId, window: ck_hub::RoundWindow, who: &ck_hub::ContestantKey<'_>) -> Result<Vec<ScopedDoc>, StoreError>;
        fn delete_contestant_doc(&self, organization: &str, doc: &ScopedDoc) -> Result<bool, StoreError>;
        fn delete_roster_binding(&self, organization: &str, stick: &StickId, contest: &str, round: Round) -> Result<bool, StoreError>;
        fn delete_stick_data_before(&self, organization: &str, stick: &StickId, before: OffsetDateTime, limit: usize) -> Result<Counts, StoreError>;
        fn judge_rounds(&self, organization: &str) -> Result<Vec<(JudgeKind, u64)>, StoreError>;
        fn delete_judge_data_before(&self, organization: &str, judge: JudgeKind, contest_id: u64, before: OffsetDateTime, limit: usize) -> Result<Counts, StoreError>;
        fn add_deletion_record(&self, organization: &str, record: &DeletionRecord) -> Result<(), StoreError>;
        fn deletion_records(&self, organization: &str, limit: u32) -> Result<Vec<DeletionRecord>, StoreError>;
        }
    };
}

/// What a test can switch or read on a [`TestCosmos`], in place of the hooks the in-memory store had.
#[derive(Default)]
#[allow(dead_code)]
pub struct Hooks {
    /// How many calls reached the store (each is one or more Cosmos requests).
    pub store_calls: std::sync::atomic::AtomicUsize,
    /// How many times `events` was called.
    pub event_reads: std::sync::atomic::AtomicUsize,
    /// How many event documents `events` and `events_since` returned.
    pub event_docs: std::sync::atomic::AtomicUsize,
    /// While set, `judge_submissions` fails.
    pub fail_judge_reads: std::sync::atomic::AtomicBool,
    /// While set, `sticks_with_events_since` fails.
    pub fail_new_events: std::sync::atomic::AtomicBool,
    /// While set, `events_since` fails.
    pub fail_event_reads: std::sync::atomic::AtomicBool,
    /// `Some(n)`: `queue_command` fails once `n` commands have been queued through this store.
    pub command_room: std::sync::Mutex<Option<usize>>,
    /// While set, `add_organizer_note` fails.
    pub fail_note_writes: std::sync::atomic::AtomicBool,
    /// While set, `add_activity` fails.
    pub fail_activity: std::sync::atomic::AtomicBool,
    /// While set, `ping` fails.
    pub fail_ping: std::sync::atomic::AtomicBool,
    /// How many times `ping` was called.
    pub pings: std::sync::atomic::AtomicUsize,
    queued_commands: std::sync::atomic::AtomicUsize,
    extra_events: std::sync::atomic::AtomicU64,
}

/// Without the `cosmos-emulator` feature there is no way to make a container: no test store, so
/// every test that needs one is skipped.
#[cfg(not(feature = "cosmos-emulator"))]
#[allow(dead_code)]
pub struct TestCosmos {
    pub hooks: Hooks,
    never: std::convert::Infallible,
}

#[cfg(not(feature = "cosmos-emulator"))]
impl TestCosmos {
    #[allow(clippy::unnecessary_wraps)]
    pub fn new() -> Option<Self> {
        assert!(
            std::env::var("CK_TEST_COSMOS_REQUIRED").as_deref() != Ok("1"),
            "CK_TEST_COSMOS_REQUIRED=1 but the cosmos-emulator feature is off"
        );
        eprintln!("skipped: build with --features cosmos-emulator to run against Cosmos DB");
        None
    }

    pub fn pretend_events(&self, _more: u64) {
        match self.never {}
    }
}

#[cfg(feature = "cosmos-emulator")]
mod emulator {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const REGION: &str = "West Europe";
    const DATABASE: &str = "ckhub-test";

    static COUNTER: AtomicU32 = AtomicU32::new(0);
    static STARTED: std::sync::LazyLock<u128> = std::sync::LazyLock::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_micros())
    });

    /// How many tests may hold a container at once (`CK_TEST_COSMOS_PARALLEL`, default 4), so a
    /// run of hundreds of tests does not bury the emulator.
    static GATE: (std::sync::Mutex<usize>, std::sync::Condvar) =
        (std::sync::Mutex::new(0), std::sync::Condvar::new());

    fn limit() -> usize {
        std::env::var("CK_TEST_COSMOS_PARALLEL")
            .ok()
            .and_then(|text| text.parse().ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(4)
    }

    /// A place among the tests that use the emulator at the same time; given back on drop.
    struct Permit;

    impl Permit {
        fn take() -> Self {
            let (taken, freed) = &GATE;
            let mut taken = taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while *taken >= limit() {
                taken = freed
                    .wait(taken)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            *taken += 1;
            Self
        }
    }

    impl Drop for Permit {
        fn drop(&mut self) {
            let (taken, freed) = &GATE;
            *taken
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) -= 1;
            freed.notify_one();
        }
    }

    /// A test that cannot get its container fails when `CK_TEST_COSMOS_REQUIRED=1` and is skipped,
    /// with a line on stderr, otherwise.
    fn skip_or_fail(required: bool, what: &str, error: &StoreError) {
        assert!(!required, "{what}: {error:?}");
        eprintln!("skipped: {what}: {error:?}");
    }

    /// Tries `work` again, with a growing pause: a busy emulator refuses a connection now and then,
    /// and that must not fail a test. A required run waits up to a minute; an optional one, where
    /// the emulator may simply not be running, gives up after a few seconds. `None` when it did.
    fn retrying<T>(
        what: &str,
        required: bool,
        mut work: impl FnMut() -> Result<T, StoreError>,
    ) -> Option<T> {
        let patience = std::time::Duration::from_secs(if required { 60 } else { 3 });
        let give_up = std::time::Instant::now() + patience;
        let mut pause = std::time::Duration::from_millis(250);
        loop {
            match work() {
                Ok(done) => return Some(done),
                Err(error) if std::time::Instant::now() >= give_up => {
                    skip_or_fail(required, what, &error);
                    return None;
                }
                Err(_) => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(std::time::Duration::from_secs(5));
                }
            }
        }
    }

    pub struct TestCosmos {
        store: Option<CosmosStore>,
        endpoint: String,
        key: String,
        container: String,
        /// What a test switches or reads.
        pub hooks: Hooks,
        /// Last, so it is given back after the container is removed.
        _permit: Permit,
    }

    impl TestCosmos {
        /// A store on a new container of the emulator, or `None` (the test is skipped) without one.
        pub fn new() -> Option<Self> {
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
            // The start time keeps a name from a killed run (same process id) from being reused
            // with the data it left behind.
            let container = format!(
                "t{}-{}-{}",
                std::process::id(),
                *STARTED,
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let required = std::env::var("CK_TEST_COSMOS_REQUIRED").as_deref() == Ok("1");
            let permit = Permit::take();
            let store = on_a_thread(|| {
                retrying("create a container and connect", required, || {
                    // Making it again after a 409 is harmless, so the pair is tried as a whole.
                    CosmosStore::create_emulator_container(
                        &endpoint, &key, REGION, DATABASE, &container,
                    )?;
                    CosmosStore::connect(
                        &endpoint,
                        REGION,
                        DATABASE,
                        &container,
                        CosmosAuth::Key(key.clone()),
                    )
                })
            });
            let Some(store) = store else {
                // The container may have been made before the connection failed.
                on_a_thread(|| {
                    let _ = CosmosStore::delete_emulator_container(
                        &endpoint, &key, REGION, DATABASE, &container,
                    );
                });
                return None;
            };
            Some(Self {
                store: Some(store),
                endpoint,
                key,
                container,
                hooks: Hooks::default(),
                _permit: permit,
            })
        }

        /// Makes `event_count` report `more` events beyond those stored, for a limit that is too
        /// large to fill for real (a test must not append 200 000 events to a database).
        pub fn pretend_events(&self, more: u64) {
            self.hooks.extra_events.store(more, Ordering::Relaxed);
        }

        fn call<R: Send>(&self, work: impl FnOnce(&CosmosStore) -> R + Send) -> R {
            let store = self.store.as_ref().expect("the store");
            self.hooks.store_calls.fetch_add(1, Ordering::Relaxed);
            on_a_thread(|| work(store))
        }
    }

    impl Drop for TestCosmos {
        fn drop(&mut self) {
            let store = self.store.take();
            // A problem in the clean-up must not abort a test that is already failing.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                on_a_thread(|| {
                    drop(store);
                    // A container left behind only costs space on a local emulator.
                    if let Err(error) = CosmosStore::delete_emulator_container(
                        &self.endpoint,
                        &self.key,
                        REGION,
                        DATABASE,
                        &self.container,
                    ) {
                        eprintln!("container {} not removed: {error}", self.container);
                    }
                });
            }));
        }
    }

    /// Runs `work` on a new thread and waits for it; a panic in it is raised here.
    fn on_a_thread<R: Send>(work: impl FnOnce() -> R + Send) -> R {
        std::thread::scope(|scope| match scope.spawn(work).join() {
            Ok(done) => done,
            Err(panic) => std::panic::resume_unwind(panic),
        })
    }

    macro_rules! delegate {
        ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
            $(fn $name(&self $(, $arg: $ty)*) -> $ret {
                self.call(|store| store.$name($($arg),*))
            })*
        };
    }

    impl Store for TestCosmos {
        store_methods!(delegate);

        fn events(
            &self,
            organization: &str,
            stick: &StickId,
        ) -> Result<Vec<StoredEvent>, StoreError> {
            self.hooks.event_reads.fetch_add(1, Ordering::Relaxed);
            let found = self.call(|store| store.events(organization, stick))?;
            self.hooks
                .event_docs
                .fetch_add(found.len(), Ordering::Relaxed);
            Ok(found)
        }

        fn events_since(
            &self,
            organization: &str,
            stick: &StickId,
            stored_after: Option<i64>,
        ) -> Result<Vec<KeptEvent>, StoreError> {
            if self.hooks.fail_event_reads.load(Ordering::Relaxed) {
                return Err(StoreError("event read failed".to_owned()));
            }
            self.hooks.event_reads.fetch_add(1, Ordering::Relaxed);
            let found = self.call(|store| store.events_since(organization, stick, stored_after))?;
            self.hooks
                .event_docs
                .fetch_add(found.len(), Ordering::Relaxed);
            Ok(found)
        }

        fn sticks_with_events_since(
            &self,
            organization: &str,
            stored_after: i64,
        ) -> Result<std::collections::HashMap<StickId, NewEvents>, StoreError> {
            if self.hooks.fail_new_events.load(Ordering::Relaxed) {
                return Err(StoreError("new events query failed".to_owned()));
            }
            self.call(|store| store.sticks_with_events_since(organization, stored_after))
        }

        fn add_activity(&self, organization: &str, entry: Activity) -> Result<(), StoreError> {
            if self.hooks.fail_activity.load(Ordering::Relaxed) {
                return Err(StoreError("activity store write failed".to_owned()));
            }
            self.call(|store| store.add_activity(organization, entry))
        }

        fn judge_submissions(
            &self,
            organization: &str,
            judge: &str,
            contest_id: u64,
        ) -> Result<Vec<JudgeSubmission>, StoreError> {
            if self.hooks.fail_judge_reads.load(Ordering::Relaxed) {
                return Err(StoreError("judge store read failed".to_owned()));
            }
            self.call(|store| store.judge_submissions(organization, judge, contest_id))
        }

        fn add_organizer_note(
            &self,
            organization: &str,
            stick: &StickId,
            note: &OrganizerNote,
        ) -> Result<(), StoreError> {
            if self.hooks.fail_note_writes.load(Ordering::Relaxed) {
                return Err(StoreError("note write failed".to_owned()));
            }
            self.call(|store| store.add_organizer_note(organization, stick, note))
        }

        fn queue_command(
            &self,
            organization: &str,
            command: StoredCommand,
        ) -> Result<(), StoreError> {
            let room = *self.hooks.command_room.lock().expect("room");
            if room.is_some_and(|room| self.hooks.queued_commands.load(Ordering::Relaxed) >= room) {
                return Err(StoreError("the test store is full".to_owned()));
            }
            self.call(|store| store.queue_command(organization, command))?;
            self.hooks.queued_commands.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn ping(&self) -> Result<(), StoreError> {
            self.hooks.pings.fetch_add(1, Ordering::Relaxed);
            if self.hooks.fail_ping.load(Ordering::Relaxed) {
                return Err(StoreError("the test store is down".to_owned()));
            }
            self.call(CosmosStore::ping)
        }

        fn event_count(&self, organization: &str, stick: &StickId) -> Result<u64, StoreError> {
            let stored = self.call(|store| store.event_count(organization, stick))?;
            Ok(stored + self.hooks.extra_events.load(Ordering::Relaxed))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn an_emulator_that_is_not_there_skips_an_optional_run() {
            skip_or_fail(false, "connect", &StoreError("refused".to_owned()));
        }

        #[test]
        #[should_panic(expected = "connect")]
        fn an_emulator_that_is_not_there_fails_a_required_run() {
            skip_or_fail(true, "connect", &StoreError("refused".to_owned()));
        }

        #[test]
        fn an_optional_run_gives_up_and_a_working_call_is_returned() {
            let mut calls = 0;
            let never = retrying("never", false, || -> Result<(), StoreError> {
                calls += 1;
                Err(StoreError("refused".to_owned()))
            });
            assert!(never.is_none() && calls >= 2);
            assert_eq!(retrying("fine", true, || Ok(7)), Some(7));
        }
    }
}

#[cfg(feature = "cosmos-emulator")]
pub use emulator::TestCosmos;

#[cfg(not(feature = "cosmos-emulator"))]
macro_rules! never {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(#[allow(unused_variables)]
        fn $name(&self $(, $arg: $ty)*) -> $ret {
            match self.never {}
        })*
    };
}

#[cfg(not(feature = "cosmos-emulator"))]
impl Store for TestCosmos {
    store_methods!(never);

    fn event_count(&self, _organization: &str, _stick: &StickId) -> Result<u64, StoreError> {
        match self.never {}
    }

    fn add_activity(&self, _organization: &str, _entry: Activity) -> Result<(), StoreError> {
        match self.never {}
    }

    fn ping(&self) -> Result<(), StoreError> {
        match self.never {}
    }

    fn events(
        &self,
        _organization: &str,
        _stick: &StickId,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        match self.never {}
    }

    fn events_since(
        &self,
        _organization: &str,
        _stick: &StickId,
        _stored_after: Option<i64>,
    ) -> Result<Vec<KeptEvent>, StoreError> {
        match self.never {}
    }

    fn sticks_with_events_since(
        &self,
        _organization: &str,
        _stored_after: i64,
    ) -> Result<std::collections::HashMap<StickId, NewEvents>, StoreError> {
        match self.never {}
    }

    fn add_organizer_note(
        &self,
        _organization: &str,
        _stick: &StickId,
        _note: &OrganizerNote,
    ) -> Result<(), StoreError> {
        match self.never {}
    }

    fn judge_submissions(
        &self,
        _organization: &str,
        _judge: &str,
        _contest_id: u64,
    ) -> Result<Vec<JudgeSubmission>, StoreError> {
        match self.never {}
    }

    fn queue_command(
        &self,
        _organization: &str,
        _command: StoredCommand,
    ) -> Result<(), StoreError> {
        match self.never {}
    }
}
