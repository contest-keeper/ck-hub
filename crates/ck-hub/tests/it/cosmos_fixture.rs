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
use ck_protocol::{CommandAck, Event, Heartbeat, StickId, Token};

/// Without the `cosmos-emulator` feature there is no way to make a container: no test store, so
/// every test that needs one is skipped.
#[cfg(not(feature = "cosmos-emulator"))]
pub enum TestCosmos {}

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

    pub struct TestCosmos {
        store: Option<CosmosStore>,
        endpoint: String,
        key: String,
        container: String,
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
            let store = on_a_thread(|| {
                CosmosStore::create_emulator_container(
                    &endpoint, &key, REGION, DATABASE, &container,
                )
                .expect("create a container");
                CosmosStore::connect(
                    &endpoint,
                    REGION,
                    DATABASE,
                    &container,
                    CosmosAuth::Key(key.clone()),
                )
                .expect("connect")
            });
            Some(Self {
                store: Some(store),
                endpoint,
                key,
                container,
            })
        }

        fn call<R: Send>(&self, work: impl FnOnce(&CosmosStore) -> R + Send) -> R {
            let store = self.store.as_ref().expect("the store");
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
        delegate! {
            fn saw_boot(&self, organization: &str, stick: &StickId, boot: &str, at: OffsetDateTime) -> Result<(), StoreError>;
            fn record_heartbeat(&self, organization: &str, heartbeat: Heartbeat, received_at: OffsetDateTime) -> Result<Option<u64>, StoreError>;
            fn last_heartbeat(&self, organization: &str, stick: &StickId) -> Result<Option<SeenHeartbeat>, StoreError>;
            fn boot_spans(&self, organization: &str, stick: &StickId, heard_since: OffsetDateTime) -> Result<Vec<BootSpan>, StoreError>;
            fn heartbeat_seq_of_boot(&self, organization: &str, stick: &StickId, boot: &str) -> Result<Option<u64>, StoreError>;
            fn append_event(&self, organization: &str, event: Event, received_at: OffsetDateTime, integrity: Option<String>) -> Result<bool, StoreError>;
            fn last_event_of_boot(&self, organization: &str, stick: &StickId, boot: &str) -> Result<Option<StoredEvent>, StoreError>;
            fn events(&self, organization: &str, stick: &StickId) -> Result<Vec<StoredEvent>, StoreError>;
            fn event_count(&self, organization: &str, stick: &StickId) -> Result<u64, StoreError>;
            fn event_cursor(&self, organization: &str, stick: &StickId) -> Result<EventCursor, StoreError>;
            fn add_judge_submissions(&self, organization: &str, judge: &str, submissions: &[JudgeSubmission], received_at: OffsetDateTime) -> Result<usize, StoreError>;
            fn judge_revision(&self, organization: &str) -> Result<u64, StoreError>;
            fn judge_submissions(&self, organization: &str, judge: &str, contest_id: u64) -> Result<Vec<JudgeSubmission>, StoreError>;
            fn put_participants_read(&self, organization: &str, read: &ParticipantsRead) -> Result<(), StoreError>;
            fn participants_read(&self, organization: &str, judge: JudgeKind, contest_id: u64) -> Result<Option<ParticipantsRead>, StoreError>;
            fn submission_events(&self, organization: &str) -> Result<Vec<SubmitEvent>, StoreError>;
            fn create_user(&self, user: NewUser) -> Result<Option<User>, StoreError>;
            fn user_by_email(&self, email: &str) -> Result<Option<User>, StoreError>;
            fn user(&self, id: &str) -> Result<Option<User>, StoreError>;
            fn create_organization(&self, slug: &str, name: &str) -> Result<Option<Organization>, StoreError>;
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
            fn put_contest(&self, organization: &str, contest: &Contest) -> Result<(), StoreError>;
            fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError>;
            fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError>;
            fn contest_password(&self, organization: &str, name: &str, fresh: &str) -> Result<String, StoreError>;
            fn put_site_list(&self, organization: &str, scope: &SiteScope, sites: Option<&[String]>) -> Result<(), StoreError>;
            fn site_list(&self, organization: &str, scope: &SiteScope) -> Result<Option<Vec<String>>, StoreError>;
            fn site_lists(&self, organization: &str) -> Result<Vec<(SiteScope, Vec<String>)>, StoreError>;
            fn add_activity(&self, organization: &str, entry: Activity) -> Result<(), StoreError>;
            fn activity_of(&self, organization: &str, limit: u32) -> Result<Vec<Activity>, StoreError>;
            fn delete_activity_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
            fn queue_command(&self, organization: &str, command: StoredCommand) -> Result<(), StoreError>;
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
            fn advance_recording(&self, organization: &str, id: &str, index: u32) -> Result<bool, StoreError>;
            fn complete_recording(&self, organization: &str, id: &str, now: OffsetDateTime, expires_at: OffsetDateTime) -> Result<bool, StoreError>;
            fn due_recordings(&self, organization: &str, now: OffsetDateTime, abandoned_before: OffsetDateTime) -> Result<Vec<Recording>, StoreError>;
            fn delete_recording(&self, organization: &str, id: &str) -> Result<(), StoreError>;
        }
    }
}

#[cfg(feature = "cosmos-emulator")]
pub use emulator::TestCosmos;

#[cfg(not(feature = "cosmos-emulator"))]
macro_rules! delegate {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(#[allow(unused_variables)]
        fn $name(&self $(, $arg: $ty)*) -> $ret {
            match *self {}
        })*
    };
}

#[cfg(not(feature = "cosmos-emulator"))]
impl Store for TestCosmos {
    delegate! {
        fn saw_boot(&self, organization: &str, stick: &StickId, boot: &str, at: OffsetDateTime) -> Result<(), StoreError>;
        fn record_heartbeat(&self, organization: &str, heartbeat: Heartbeat, received_at: OffsetDateTime) -> Result<Option<u64>, StoreError>;
        fn last_heartbeat(&self, organization: &str, stick: &StickId) -> Result<Option<SeenHeartbeat>, StoreError>;
        fn boot_spans(&self, organization: &str, stick: &StickId, heard_since: OffsetDateTime) -> Result<Vec<BootSpan>, StoreError>;
        fn heartbeat_seq_of_boot(&self, organization: &str, stick: &StickId, boot: &str) -> Result<Option<u64>, StoreError>;
        fn append_event(&self, organization: &str, event: Event, received_at: OffsetDateTime, integrity: Option<String>) -> Result<bool, StoreError>;
        fn last_event_of_boot(&self, organization: &str, stick: &StickId, boot: &str) -> Result<Option<StoredEvent>, StoreError>;
        fn events(&self, organization: &str, stick: &StickId) -> Result<Vec<StoredEvent>, StoreError>;
        fn event_count(&self, organization: &str, stick: &StickId) -> Result<u64, StoreError>;
        fn event_cursor(&self, organization: &str, stick: &StickId) -> Result<EventCursor, StoreError>;
        fn add_judge_submissions(&self, organization: &str, judge: &str, submissions: &[JudgeSubmission], received_at: OffsetDateTime) -> Result<usize, StoreError>;
        fn judge_revision(&self, organization: &str) -> Result<u64, StoreError>;
        fn judge_submissions(&self, organization: &str, judge: &str, contest_id: u64) -> Result<Vec<JudgeSubmission>, StoreError>;
        fn put_participants_read(&self, organization: &str, read: &ParticipantsRead) -> Result<(), StoreError>;
        fn participants_read(&self, organization: &str, judge: JudgeKind, contest_id: u64) -> Result<Option<ParticipantsRead>, StoreError>;
        fn submission_events(&self, organization: &str) -> Result<Vec<SubmitEvent>, StoreError>;
        fn create_user(&self, user: NewUser) -> Result<Option<User>, StoreError>;
        fn user_by_email(&self, email: &str) -> Result<Option<User>, StoreError>;
        fn user(&self, id: &str) -> Result<Option<User>, StoreError>;
        fn create_organization(&self, slug: &str, name: &str) -> Result<Option<Organization>, StoreError>;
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
        fn put_contest(&self, organization: &str, contest: &Contest) -> Result<(), StoreError>;
        fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError>;
        fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError>;
        fn contest_password(&self, organization: &str, name: &str, fresh: &str) -> Result<String, StoreError>;
        fn put_site_list(&self, organization: &str, scope: &SiteScope, sites: Option<&[String]>) -> Result<(), StoreError>;
        fn site_list(&self, organization: &str, scope: &SiteScope) -> Result<Option<Vec<String>>, StoreError>;
        fn site_lists(&self, organization: &str) -> Result<Vec<(SiteScope, Vec<String>)>, StoreError>;
        fn add_activity(&self, organization: &str, entry: Activity) -> Result<(), StoreError>;
        fn activity_of(&self, organization: &str, limit: u32) -> Result<Vec<Activity>, StoreError>;
        fn delete_activity_before(&self, organization: &str, before: OffsetDateTime) -> Result<(), StoreError>;
        fn queue_command(&self, organization: &str, command: StoredCommand) -> Result<(), StoreError>;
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
        fn advance_recording(&self, organization: &str, id: &str, index: u32) -> Result<bool, StoreError>;
        fn complete_recording(&self, organization: &str, id: &str, now: OffsetDateTime, expires_at: OffsetDateTime) -> Result<bool, StoreError>;
        fn due_recordings(&self, organization: &str, now: OffsetDateTime, abandoned_before: OffsetDateTime) -> Result<Vec<Recording>, StoreError>;
        fn delete_recording(&self, organization: &str, id: &str) -> Result<(), StoreError>;
    }
}
