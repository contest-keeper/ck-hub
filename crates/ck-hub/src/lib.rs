//! Keeper Hub: the server the sticks report to. It receives their signed heartbeats and events and
//! shows organizers the state of every stick.

#[cfg(test)]
extern crate self as ck_hub;
mod account_watch;
mod accounts;
mod acs_mail;
mod activity;
mod batch;
mod boot_report;
mod codeforces;
mod commands;
mod contest;
mod contest_size;
mod contestant_deletion;
mod contestant_preview;
mod contests;
/// The Cosmos DB test store of the integration tests, for the unit tests that need a store too.
#[cfg(test)]
#[allow(dead_code, unused_imports)]
#[path = "../tests/it/cosmos_fixture.rs"]
mod cosmos_fixture;
mod cosmos_store;
mod credentials;
mod csrf;
mod delegation;
mod device_inventory;
mod dispute_export;
mod doc_file;
mod documentation;
mod download;
mod enrol;
mod evidence;
mod evidence_log;
mod fallback;
mod flags;
mod follow;
mod forge;
mod health;
mod holes;
mod hub;
mod i18n;
mod images;
mod inbox;
mod ingress;
mod invite;
mod judge;
#[doc(hidden)]
pub mod kept_events;
mod key_vault;
mod letters;
mod limiter;
mod lock;
mod mail;
mod matcher;
mod messages;
mod metrics;
mod names;
mod network;
mod notes;
mod org_data;
mod pause;
mod privacy;
mod profiles;
mod recordings;
mod refusals;
mod register;
mod registry;
mod report;
mod retention;
mod roster;
mod rounds;
mod routes;
mod secrets;
mod self_test;
mod signing;
mod signup;
mod silence;
mod sites;
mod source;
mod status;
mod stick_sessions;
mod store;
mod submissions;
mod terms;
mod totp;
mod view_cache;
mod vjudge;
mod watcher;

/// The released version follows the version file maintained by release-please.
pub const VERSION: &str = include_str!("../../../version.txt").trim_ascii();

pub use accounts::{
    Access, AccessError, Account, CreateUserError, LoginError, MAIL_ALL_WINDOW_SECONDS,
    MAIL_WINDOW_SECONDS, MAX_FAILED_LOGINS, MAX_MAILS_ALL, MAX_MAILS_PER_ADDRESS,
    MIN_PASSWORD_LENGTH, NAME_LOCKOUT_SECONDS, OrganizationError, PasswordCost,
    SESSION_LIFETIME_HOURS, add_member, create_organization, create_user,
};
pub use acs_mail::AcsMailer;
pub use activity::{ACTIVITY_DAYS, Activity, BatchRef};
pub use codeforces::{
    Client as CodeforcesClient, CodeforcesError, Judge, parse_status, signed_query,
};
pub use commands::{
    CommandError, CommandState, CommandView, DEFAULT_LIFETIME_SECONDS, HISTORY_DAYS, HISTORY_LIMIT,
    MAX_OPEN_PER_STICK, MAX_PER_MINUTE, MIN_LIFETIME_SECONDS, StoredCommand,
};
pub use contest::{ContestRow, ContestView, MatchedBy};
pub use contest_size::{Settings as ContestSizeSettings, Size, run_contest_size};
pub use contests::{ContestError, WindowSource, resolve_contest_window, validate_contest_times};
pub use cosmos_store::{CosmosAuth, CosmosStore};
pub use credentials::CredentialScope;
pub use delegation::Delegation;
pub use documentation::{DocFile, DocKind, DocUpload};
pub use download::{Download, DownloadError, LINK_LIFETIME_MINUTES};
pub use enrol::{
    DEFAULT_LIFETIME_MINUTES, EnrolError, EnrolledStick, Enrolment, EnrolmentSpec,
    MAX_FAILED_PER_MINUTE, MAX_LIFETIME_MINUTES, MAX_MINTS_PER_MINUTE, MIN_LIFETIME_MINUTES,
    MintedCode, NewEnrolmentCode, Redemption,
};
pub use evidence::WeakReason;
pub use follow::FollowError;
pub use forge::{FORGE_CODE_LIFETIME_SECONDS, ForgeError};
pub use hub::{
    HardwareView, Hub, LastHeartbeat, MAX_EVENTS_PER_BOOT, MAX_EVENTS_PER_STICK,
    ONLINE_WINDOW_SECONDS, Rejection, StickView,
};
pub use images::{Image, ImageSource, ImagesError, MANIFEST_BLOB, StaticImages, StorageImages};
pub use inbox::Inbox;
pub use ingress::{Ingress, ingress_router};
pub use invite::{AcceptError, INVITATION_LIFETIME_DAYS, InviteError, MemberError, StaffError};
pub use judge::{EventKey, JudgeKind, JudgeSubmission, RoundWindow, SubmitEvent, submit_event};
pub use letters::link_base;
pub use mail::{ConsoleMailer, Mail, MailError, Mailer, MemoryMailer, token_after};
pub use matcher::Verdict;
pub use messages::{MAX_RECIPIENTS, Sent, Skipped, THREAD_LIMIT, ThreadItem};
pub use metrics::Metrics;
pub use notes::OrganizerNote;
pub use org_data::OrganizationDataKey;
pub use pause::{ContestPause, PauseError, PauseOutcome};
pub use privacy::PrivacyError;
pub use profiles::{
    MAX_SETTINGS_BYTES, MAX_WALLPAPER_BYTES, ProfileDeletion, ProfileError, ProfileInput,
    WallpaperInput,
};
pub use recordings::{
    ABANDONED_DAYS, AzureBlobs, BlobError, Blobs, CHUNK_BYTES, DEFAULT_RETENTION_DAYS, Kind,
    MAX_CHUNKS_PER_MINUTE, MAX_FILE_BYTES, MAX_LOG_BYTES, MAX_RETENTION_DAYS, MAX_SNAPSHOT_BYTES,
    MAX_STICK_BYTES, MemoryBlobs, Recording, RecordingError, RecordingView, UploadStatus, block_id,
};
pub use register::{NewStick, RegisterError, Registered, register_sticks};
pub use registry::{Registry, RegistryError};
pub use retention::{Counts, DeletionRecord, RetentionError, RetentionSettings, set_cleanup_pause};
pub use roster::StickFlags;
pub use rounds::{ClientFactory, Watchers};
pub use routes::router;
pub use secrets::SecretBox;
pub use signing::{MAX_SIGNATURES_PER_MINUTE, MAX_SIGNED_SETTINGS_BYTES, SignError};
pub use signup::{
    PENDING_LIFETIME_DAYS, RESET_LIFETIME_MINUTES, SignupError, TokenError,
    UNVERIFIED_LIFETIME_HOURS, VERIFY_LIFETIME_HOURS,
};
pub use silence::{OFFLINE_AFTER, OfflineView};
pub use sites::{FirewallView, SiteChangeError, SiteLists, SiteScope};
pub use stick_sessions::StickSessions;
pub use store::{
    ApprovedPause, BootSpan, BoundHandle, Contest, ContestantKey, EventCursor, Hardware, Hole,
    HoleState, Invitation, KeptEvent, Member, Membership, NewEvents, NewProfile, NewUser,
    OfflineSpan, Organization, ParticipantsOutcome, ParticipantsRead, Profile, ProfileSummary,
    RefusalCounts, RefusalHour, RefusalReason, Removal, Role, RoleChange, RosterName, Round,
    ScopedDoc, SeenHeartbeat, Stick, StickHardware, Store, StoreError, StoredEvent, TokenPurpose,
    User, Wallpaper,
};
pub use submissions::{JudgeRow, StickSubmission, SubmissionsView};
pub use terms::{DPA_VERSION, TERMS_VERSION, TermsAcceptance, TermsError};
pub use totp::TotpError;
pub use vjudge::Client as VjudgeClient;
pub use watcher::{
    Page, Pages, Participants, Roster, WatchError, backfill, participants, poll_once, run as watch,
};
