//! What the Hub knows about the sticks, and the rules for accepting a heartbeat.

use crate::lock::Locked;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};

use ck_protocol::Firewall;
use ck_protocol::{
    Event, EventKind, FIRST_PREV_HASH, Heartbeat, RecorderState, SignedCommand, StickId,
    StickMessage, TeamName, Token,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use crate::account_watch;
use crate::accounts::{Accounts, PasswordCost};
use crate::boot_report;
use crate::codeforces::{CodeforcesError, Judge};
use crate::commands::{Features, HISTORY_DAYS};
use crate::contest::{self, ContestView};
use crate::credentials::CredentialScope;
use crate::download::Download;
use crate::enrol::KEEP_DAYS;
use crate::evidence::Evidence;
use crate::fallback;
use crate::flags;
use crate::follow::Follows;
use crate::images::ImageSource;
use crate::judge::{JudgeKind, JudgeSubmission, RoundWindow, SubmitEvent};
use crate::kept_events::{EventMarker, Hashes, Read, SeenEvents, StickHistory, Totals};
use crate::mail::Mailer;
use crate::network::{self, NetworkView};
use crate::recordings::Blobs;
use crate::refusals::{RefusalBook, refusal_warning};
use crate::registry::Registry;
use crate::self_test;
use crate::signup::{PENDING_LIFETIME_DAYS, UNVERIFIED_LIFETIME_HOURS};
use crate::silence::{OfflineView, QueuedMarks};
use crate::sites::{FirewallView, firewall_view, sites_state};
use crate::stick_sessions::{
    SessionHeaders, SignedMessage, Verified, chain_integrity, event_integrity,
};
use crate::store::{
    ApprovedPause, BootSpan, Contest, Hole, NewEvents, RefusalCounts, Stick, Store, StoreError,
    StoredEvent,
};
use crate::submissions::{self, SubmissionsView};
use crate::view_cache::ViewCache;

/// A stick that has sent nothing for longer than this is shown as offline.
pub const ONLINE_WINDOW_SECONDS: i64 = 60;

#[derive(Deserialize)]
pub(crate) struct ContestAssertion {
    pub(crate) contest_id: Option<serde_json::Value>,
}

/// A stick sends a heartbeat every few seconds and a few events; this leaves room for a burst and
/// stops a stick with a leaked secret from filling the database.
const MAX_MESSAGES_PER_MINUTE: u32 = 120;
/// Maximum synchronous live judge calls per stick submissions view so cold caches stay bounded.
const MAX_LIVE_JUDGE_CALLS: usize = 8;

/// Events kept for one boot of one stick: its sequence number may not pass this. The message limit
/// of 120 a minute fills it after about 7 hours; a longer boot is refused with a 429, which a stick
/// keeps queued and tries again later, so nothing is lost on its side.
pub const MAX_EVENTS_PER_BOOT: u64 = 50_000;

/// Events kept for one stick over all its boots, so a stick that boots again and again, or a stolen
/// secret, cannot fill the database. The Hub counts them per stick in memory (read once from the
/// store), so the check is exact for every event and costs no query.
pub const MAX_EVENTS_PER_STICK: u64 = 200_000;

/// Kept with an event that came through the queue, in the place of a chain problem.
const QUEUED: &str = "queued while the Hub was down";
/// A report that took longer than this to arrive had waited somewhere.
pub(crate) const LATE_ARRIVAL: Duration = Duration::minutes(10);

/// How many locks the sticks share to keep their own messages in order.
const WRITE_LOCKS: usize = 64;

/// Why a heartbeat was not accepted. The caller turns this into an HTTP answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// The message itself is wrong: a missing header, unreadable JSON, or a heartbeat for another
    /// stick than the one that signed it.
    BadRequest(&'static str),
    /// The stick is unknown or the signature does not match. The two look the same from outside, so
    /// nobody can use the answer to find out which stick ids exist.
    Unauthorized,
    /// A message that is not newer than the last one of this boot.
    Conflict(String),
    /// One stick sent more than [`MAX_MESSAGES_PER_MINUTE`] messages in a minute.
    TooManyRequests,
    /// The Hub could not keep or read the data. The stick tries again later.
    Unavailable,
}

impl From<StoreError> for Rejection {
    fn from(error: StoreError) -> Self {
        tracing::error!("{error}");
        Self::Unavailable
    }
}

/// The state of every stick, as the page and the API show it.
#[derive(Debug, Serialize, PartialEq)]
pub struct StickView {
    pub stick_id: String,
    pub team: String,
    pub site: String,
    pub contest: String,
    pub machine_number: Option<u32>,
    /// Who made the enrolment code this stick came from (their email); absent when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// `false` while the stick was created in Forge and has not yet claimed its secret on first boot.
    pub activated: bool,
    /// `false` until the first heartbeat, after [`ONLINE_WINDOW_SECONDS`] of silence, or after
    /// the credential is retired.
    pub online: bool,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub retired_at: Option<OffsetDateTime>,
    /// Set while the stick is archived: it keeps its data, its credential does not work, and the
    /// Hub deletes it at `delete_after`.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub archived_at: Option<OffsetDateTime>,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub delete_after: Option<OffsetDateTime>,
    /// The disk this stick was written to, when Forge reported it.
    pub hardware: Option<HardwareView>,
    pub last: Option<LastHeartbeat>,
    /// The extra sites the stick should have: its contest's and its own.
    pub allowed_sites: Vec<String>,
    /// `applied`, `pending` or `unsupported`, once the stick has sent a heartbeat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sites_state: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness: Option<crate::readiness::Readiness>,
    pub venue_network: Option<IpAddr>,
    pub bound_handle: Option<String>,
    /// The whole allowlist: what was saved, what the stick reports and how the two compare.
    pub firewall: FirewallView,
    /// Events received from this stick since the Hub started.
    pub events: usize,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_event_at: Option<OffsetDateTime>,
    /// Who logged in last during the stick's latest boot, if anyone did.
    pub current_user: Option<String>,
    /// The team name typed on the stick, when it sent one.
    pub reported_team: Option<String>,
    /// The contestant's name typed on the stick with the team name, when it sent one.
    pub reported_person: Option<String>,
    /// When the contestant last wrote to the organizers; the page marks a thread unread by it.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_message_at: Option<OffsetDateTime>,
    /// What the stick's proxy carried, and how much of it was refused as a site not allowed.
    pub network_requests: usize,
    pub blocked_requests: usize,
    /// Submissions the stick reported since the Hub started, and the latest of them.
    pub submissions: usize,
    pub last_submission: Option<SubmissionView>,
    /// How many of this stick's submissions do not agree with the judge: ones the judge does not
    /// show, ones on the judge the stick did not report, a time or a code that differs. Worked out
    /// from what the Hub keeps, never by asking the judge, so the list stays quick.
    pub submission_problems: usize,
    /// The judge accounts used on this stick, per judge, oldest first.
    pub accounts: Vec<account_watch::AccountView>,
    /// What the stick reported about its protection when this boot began; absent when the Hub has no
    /// `Boot` event of this boot. The stick's own word, which a changed OS can fake.
    pub protection: Option<boot_report::BootProtection>,
    /// When the network fallback was open, newest first; empty when it never was.
    pub fallback: Vec<fallback::FallbackWindow>,
    /// The latest self-test the stick reported; absent when it never sent one.
    pub self_test: Option<self_test::SelfTestView>,
    pub device_status: crate::device_inventory::DeviceStatus,
    /// What the firewall flagged, newest first, with the picture taken then.
    pub network_alerts: Vec<account_watch::AlertView>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub cloned_at: Option<OffsetDateTime>,
    /// What the stick saw on its Bluetooth radio, newest first; never counted as a refused site.
    pub bluetooth_alerts: Vec<account_watch::AlertView>,
    /// More than one account was used on the same judge: a contestant must stay in one.
    pub account_switched: bool,
    /// Said when an account is used on a judge the stick's contest does not follow.
    pub network_flag: Option<String>,
    /// Bodies of this stick the Hub refused in the current and the previous hour, per reason.
    pub refused_last_hour: RefusalCounts,
    /// Times the stick was silent inside its contest window in the last day, newest first. The
    /// one without `to` is the open `offline` alert.
    pub offline_spans: Vec<OfflineView>,
    /// When the pause an organiser approved ends, while there is one (W5c).
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub paused_until: Option<OffsetDateTime>,
    /// Things an organizer should look at: a chain problem, two users on one stick.
    pub warnings: Vec<String>,
    /// Things worth knowing that ask nothing of anyone, like reports that waited out an outage.
    pub notes: Vec<String>,
}

/// What the Hub knows about the physical disk of a stick.
#[derive(Debug, Serialize, PartialEq)]
pub struct HardwareView {
    /// The start of the disk's fingerprint, to tell disks apart.
    pub id: String,
    /// The last characters of the disk's serial number.
    pub serial_hint: String,
    /// How many times this disk was written. More than one means it was rewritten.
    pub write_count: u32,
    pub rewritten: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub last_written_at: OffsetDateTime,
}

/// What a submission event says, read loosely: the shape of the payload is fixed by the capture
/// rule of each platform, and a field a rule does not send is just left out.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SubmissionView {
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    pub problem: Option<String>,
    pub language: Option<String>,
    pub submission_id: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct LastHeartbeat {
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
    pub seconds_ago: i64,
    pub boot_id: String,
    pub seq: u64,
    pub uptime_s: u64,
    pub hostname: String,
    pub image_version: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub screen_unlock: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub screenshot: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recording_control: bool,
    /// The recording mode in the stick's settings: off, snapshots, low or standard.
    pub recording_mode: &'static str,
    pub recorder: String,
    /// What the stick asks at startup (`none`, `name` or `team`), when it says.
    pub identity_required: Option<ck_protocol::IdentityRequired>,
    /// How many heartbeats were accepted from this stick since the Hub started.
    pub heartbeats: u64,
    /// The stick's networks and Bluetooth devices; absent when it does not report them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connectivity: Option<ck_protocol::Connectivity>,
    /// The stick's event queue and free disk; absent when it does not report them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<ck_protocol::QueueState>,
    /// The stick's clock minus the Hub's, in ms, as the stick measured it at its last reply.
    pub clock_offset_ms: Option<i64>,
    /// The laptop's battery; absent on a PC without one and from a stick that does not report it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery: Option<ck_protocol::Battery>,
    /// What the stick says it can do; the page offers a capability button only for one listed.
    pub capabilities: Vec<String>,
}

/// Per judge, contest and handle: when the judge was asked and what it said.
type JudgedCache = HashMap<(JudgeKind, u64, String), (OffsetDateTime, Vec<JudgeSubmission>)>;

/// When a contest runs, as the judge last said, and when it was asked.
type RoundCache = HashMap<(JudgeKind, u64), (OffsetDateTime, Option<RoundWindow>)>;

/// A contest's start and end rarely change, so the judge is asked about them this seldom.
const ROUND_FOR: Duration = Duration::minutes(10);
/// Upper bound on cached per-stick event summaries kept in memory.
const MAX_STICK_SUMMARY_ENTRIES: usize = 10_000;

/// Per (organization, stick, window start, window end in microseconds): when read, and the answer.
type NetworkMoves = HashMap<(String, StickId, i64, i64), (OffsetDateTime, bool)>;

type KeptStates = HashMap<(String, StickId), Arc<Mutex<StickEvents>>>;

/// The bytes the kept events of all sticks may take, well under the Hub's 0.5 GiB, and of one
/// stick; a stick that does not fit reads all its events again when they change, as before. The
/// sizes are counted high ([`crate::kept_events::kept_event_bytes`]). An append whose write lands more than the overlap
/// after its `stored_us` was set is not seen until the stick's events are read in full again.
const MAX_KEPT_BYTES: usize = 96 << 20;
const MAX_KEPT_STICK_BYTES: usize = 8 << 20;
/// An append that was still in flight when a list read is found by looking this far back (microseconds).
const STORED_OVERLAP_US: i64 = 60_000_000;

/// What the list keeps of one stick: what it has seen of its events, and the events when they fit.
#[derive(Default)]
struct StickEvents {
    seen: Option<SeenEvents>,
    history: Option<StickHistory>,
    /// Forgotten (deleted stick or events): a read still holding it must not take budget for it.
    gone: bool,
    /// Changed since it was last saved (see [`Hub::save_folds`]), and when that was.
    dirty: bool,
    saved: Option<std::time::Instant>,
}

/// How often a changed stick's history is saved. A save writes the whole history (a few hundred
/// kilobytes after hours), and a restart reads only the events since the save, so seldom is enough.
const FOLD_EVERY: std::time::Duration = std::time::Duration::from_secs(300);
/// Most saves in one sweep, so the first sweep after a start does not write every stick at once.
const FOLDS_PER_SWEEP: usize = 3;

/// What the organization's query found: the sticks with events stored after `after`.
struct NewSince {
    after: i64,
    by_stick: HashMap<StickId, NewEvents>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StickSummaryKey {
    org_id: String,
    stick_id: StickId,
    event_len: u64,
    last_event_marker: Option<EventMarker>,
    judge_revision: u64,
    boot_id: Option<String>,
    marked: Vec<(JudgeKind, u64)>,
}

#[derive(Clone)]
#[cfg_attr(test, derive(Debug))]
struct StickEventSummary {
    events: usize,
    last_event_at: Option<OffsetDateTime>,
    current_user: Option<String>,
    reported_team: Option<String>,
    reported_person: Option<String>,
    last_message_at: Option<OffsetDateTime>,
    network_requests: usize,
    blocked_requests: usize,
    submissions: usize,
    last_submission: Option<SubmissionView>,
    submission_problems: usize,
    alert_events: Vec<StoredEvent>,
    protection: Option<boot_report::BootProtection>,
    self_test: Option<self_test::SelfTestView>,
    latest_devices: Option<crate::device_inventory::DeviceReading>,
    device_reports: usize,
    /// Every window, newest first; the view lists the newest few.
    fallback: Vec<fallback::FallbackWindow>,
    /// The boots of the stick, oldest first, for the flags of its contest window.
    boots: Vec<flags::BootStart>,
    accounts: Vec<account_watch::AccountView>,
    account_switched: bool,
    network_flag: Option<String>,
    notes: Vec<String>,
    warnings: Vec<String>,
    next_grace_at: Option<OffsetDateTime>,
}

/// A heartbeat that was taken in.
struct Checked {
    seq: u64,
    organization: String,
    id: StickId,
    contest: String,
    features: Features,
    sites_sha256: Option<String>,
    contest_window_sha256: Option<String>,
    firewall: Option<Firewall>,
    key: Option<ck_crypto::BootKey>,
}

/// The event kinds the submissions page reads: accounts, submissions, the network pages the judge
/// proof needs, and the boot reports.
const SUBMISSION_PAGE_KINDS: &[EventKind] = &[
    EventKind::Login,
    EventKind::Submission,
    EventKind::Account,
    EventKind::Network,
    EventKind::Boot,
];

pub struct Hub {
    pub(crate) registry: Mutex<Registry>,
    pub(crate) store: Arc<dyn Store>,
    pub(crate) accounts: Accounts,
    /// One message of a stick at a time is read, judged and kept, so two heartbeats of one stick
    /// cannot both pass the sequence check. Sticks share a fixed set of locks by their id, so
    /// different sticks are almost never held up by each other.
    write: Vec<Mutex<()>>,
    /// The key stick settings are signed with, when the Hub has one.
    pub(crate) config_key: Option<ck_crypto::ConfigSigningKey>,
    /// Keeps the Wi-Fi password of a profile encrypted, when the Hub has a key.
    pub(crate) secrets: Option<crate::secrets::SecretBox>,
    pub(crate) sessions: crate::stick_sessions::Sessions,
    /// Per stick: how many events are stored, read from the store at the first event after a start.
    event_totals: Mutex<HashMap<StickId, u64>>,
    /// Per stick: whether it has open holes in its events, once the store was asked.
    pub(crate) open_holes: Mutex<HashMap<StickId, bool>>,
    /// Per stick: how many chunk uploads are currently in flight.
    pub(crate) in_flight_chunks: Mutex<HashMap<StickId, usize>>,
    /// Organizations whose dispute export is being built: one at a time each.
    pub(crate) exporting: Mutex<HashSet<String>>,
    log: Option<Mutex<File>>,
    default_org: OnceLock<String>,
    pub(crate) download: Option<Download>,
    /// Where recordings are kept and for how many days, once set up.
    pub(crate) recordings: Option<(Arc<dyn Blobs>, i64)>,
    /// The images organizers may download, once set up.
    pub(crate) images: Option<Arc<dyn ImageSource>>,
    pub(crate) curated_docs: Option<Arc<dyn Blobs>>,
    /// How mail is sent and the address its links start with, once set up.
    pub(crate) mailer: Option<(Arc<dyn Mailer>, String)>,
    /// Where the privacy notice and the terms are, when they are published.
    pub(crate) legal_url: Option<String>,
    /// The address replies to the Hub's mail go to; its footer names it.
    pub(crate) support: Option<String>,
    pub(crate) clock: Box<dyn Fn() -> OffsetDateTime + Send + Sync>,
    /// Where the submissions of a person in a contest are asked, once set up.
    pub(crate) judges: HashMap<JudgeKind, Arc<dyn Judge>>,
    /// What the proxy in front of the Hub proves itself with, when there is one.
    pub(crate) ingress_secret: Option<String>,
    /// The bearer secret of `/api/v1/contest-mode`; without it that route does not exist.
    pub(crate) contest_mode_token: Option<String>,
    /// The people the Hub keeps asking the judges about.
    pub(crate) follows: Follows,
    /// What the judge answered lately, so a page that refreshes does not ask again each time.
    judged: Mutex<JudgedCache>,
    /// When each contest runs; a judge that does not answer is remembered too, for as long.
    rounds: Mutex<RoundCache>,
    /// Rounds a background lookup is asking the judge about now, so a poll does not start another.
    pub(crate) asking_rounds: Mutex<HashSet<(JudgeKind, u64)>>,
    /// Starts and stops the judge watchers of the contests' rounds, when the Hub runs them.
    pub(crate) watchers: Option<Arc<crate::rounds::Watchers>>,
    /// One change of the allowed sites at a time.
    pub(crate) site_changes: Mutex<()>,
    /// Memoized per-stick event summaries so 5s `/sticks` polls avoid re-reading stored events
    /// and recomputing SHA-256 chains when nothing changed.
    stick_summaries: Mutex<HashMap<(String, StickId), (StickSummaryKey, StickEventSummary)>>,
    /// What the list has read of each stick's events: an unchanged stick reads nothing, and a stick
    /// whose events are kept reads only its new ones. Dropped for a stick whose events were deleted.
    stick_events: Mutex<KeptStates>,
    /// The estimated bytes of all kept events, and the most they may take ([`MAX_KEPT_BYTES`]; a
    /// test narrows it).
    kept_bytes: Mutex<usize>,
    kept_budget: usize,
    /// Whether a stick's heartbeats moved networks in a window, by (organization, stick, start, end
    /// in microseconds): the answer and when it was read. Read from the store, which scans the
    /// window's receipts, so the list reuses it rather than reading it per stick at each poll.
    network_moves: Mutex<NetworkMoves>,
    network_generation: std::sync::atomic::AtomicU64,
    /// Per organization: the newest `stored_us` any list read has seen.
    event_marks: Mutex<HashMap<String, i64>>,
    /// [`STORED_OVERLAP_US`]; a test of the read counts narrows it.
    stored_overlap_us: i64,
    /// The bodies refused per stick and hour, until they are written to the store.
    pub(crate) refusals: RefusalBook,
    pub(crate) metrics: Arc<crate::Metrics>,
    pub(crate) queue_probe: Option<crate::inbox::QueueProbe>,
    /// When this Hub started: a silence that began before it is a Hub outage.
    pub(crate) started_at: OffsetDateTime,
    /// When reports arrived through the ingress queue, to the minute.
    pub(crate) queued_marks: Mutex<QueuedMarks>,
    /// When the database was last asked whether it answers, and what it said.
    pub(crate) health: Mutex<Option<(OffsetDateTime, bool)>>,
    /// The stick list and the page of a stick, kept for a few seconds per organization. Only the
    /// organizer's read routes use them; the offline alert, silence and flags read the store.
    stick_list: ViewCache<Vec<StickView>>,
    stick_page: ViewCache<Option<SubmissionsView>>,
    #[cfg(test)]
    summary_recomputes: std::sync::atomic::AtomicUsize,
}

impl Hub {
    #[must_use]
    pub fn with_metrics(mut self, metrics: Arc<crate::Metrics>) -> Self {
        self.metrics = metrics;
        self
    }

    #[must_use]
    pub fn with_inbox(mut self, inbox: Arc<crate::Inbox>, resource_id: Option<&str>) -> Self {
        self.queue_probe = Some(crate::inbox::QueueProbe::new(inbox, resource_id));
        self
    }

    /// Lets the Hub hand out files from a private container through `/download/...` links.
    #[must_use]
    pub fn with_download(mut self, download: Download) -> Self {
        self.download = Some(download);
        self
    }

    /// Trusts the client address and host name a proxy sends along with this secret.
    #[must_use]
    pub fn with_ingress_secret(mut self, secret: String) -> Self {
        self.ingress_secret = Some(secret);
        self
    }

    /// Lets the scaler read `/api/v1/contest-mode` with this bearer secret.
    #[must_use]
    pub fn with_contest_mode_token(mut self, token: String) -> Self {
        self.contest_mode_token = Some(token);
        self
    }

    /// Lets organizers list and download the images the source names. It also needs a download
    /// container, or the links cannot be made.
    #[must_use]
    pub fn with_images(mut self, images: Arc<dyn ImageSource>) -> Self {
        self.images = Some(images);
        self
    }

    /// Uses the private downloads container as the curated documentation catalog.
    #[must_use]
    pub fn with_curated_docs(mut self, blobs: Arc<dyn Blobs>) -> Self {
        self.curated_docs = Some(blobs);
        self
    }

    #[must_use]
    pub fn new(
        registry: Registry,
        store: Arc<dyn Store>,
        log: Option<File>,
        clock: Box<dyn Fn() -> OffsetDateTime + Send + Sync>,
    ) -> Self {
        let started_at = clock();
        Self {
            registry: Mutex::new(registry),
            store,
            accounts: Accounts::new(PasswordCost::default()),
            write: (0..WRITE_LOCKS).map(|_| Mutex::new(())).collect(),
            event_totals: Mutex::new(HashMap::new()),
            open_holes: Mutex::new(HashMap::new()),
            in_flight_chunks: Mutex::new(HashMap::new()),
            exporting: Mutex::new(HashSet::new()),
            log: log.map(Mutex::new),
            default_org: OnceLock::new(),
            download: None,
            recordings: None,
            images: None,
            curated_docs: None,
            mailer: None,
            legal_url: None,
            support: Some(crate::mail::SUPPORT.to_owned()),
            clock,
            judges: HashMap::new(),
            follows: Follows::default(),
            ingress_secret: None,
            contest_mode_token: None,
            judged: Mutex::new(HashMap::new()),
            rounds: Mutex::new(HashMap::new()),
            asking_rounds: Mutex::new(HashSet::new()),
            watchers: None,
            site_changes: Mutex::new(()),
            stick_summaries: Mutex::new(HashMap::new()),
            stick_events: Mutex::new(HashMap::new()),
            kept_bytes: Mutex::new(0),
            kept_budget: MAX_KEPT_BYTES,
            network_moves: Mutex::new(HashMap::new()),
            network_generation: std::sync::atomic::AtomicU64::new(0),
            event_marks: Mutex::new(HashMap::new()),
            stored_overlap_us: STORED_OVERLAP_US,
            refusals: RefusalBook::default(),
            metrics: Arc::default(),
            queue_probe: None,
            started_at,
            queued_marks: Mutex::new(QueuedMarks::new()),
            health: Mutex::new(None),
            stick_list: ViewCache::default(),
            stick_page: ViewCache::default(),
            #[cfg(test)]
            summary_recomputes: std::sync::atomic::AtomicUsize::new(0),
            config_key: None,
            secrets: None,
            sessions: crate::stick_sessions::Sessions::default(),
        }
    }

    /// Serves the stick list and a stick's page from a cache for a few seconds. Off by default, so
    /// a test reads what it just wrote.
    #[must_use]
    pub fn with_view_cache(mut self) -> Self {
        self.stick_list = ViewCache::with_ttl(crate::view_cache::TTL);
        self.stick_page = ViewCache::with_ttl(crate::view_cache::TTL);
        self
    }

    /// Lets the Hub keep the Wi-Fi password of a profile, encrypted with this key.
    #[must_use]
    pub fn with_secret_key(mut self, key: crate::secrets::SecretBox) -> Self {
        self.secrets = Some(key);
        self
    }

    /// Lets the Hub ask the judge what people submitted, to compare with what sticks reported.
    #[must_use]
    pub fn with_judge(mut self, judge: Arc<dyn Judge>) -> Self {
        self.judges.insert(JudgeKind::Codeforces, judge);
        self
    }

    /// Lets the Hub ask `VJudge` the same, for the sticks used there.
    #[must_use]
    pub fn with_vjudge(mut self, judge: Arc<dyn Judge>) -> Self {
        self.judges.insert(JudgeKind::Vjudge, judge);
        self
    }

    /// Lets contests start and stop the watchers of their rounds.
    #[must_use]
    pub fn with_watchers(mut self, watchers: Arc<crate::rounds::Watchers>) -> Self {
        self.watchers = Some(watchers);
        self
    }

    /// Lets the Hub send mail. `public_url` is the address people reach the Hub at: the links in
    /// the mail start with it.
    #[must_use]
    pub fn with_mail(mut self, mailer: Arc<dyn Mailer>, public_url: &str) -> Self {
        self.mailer = Some((mailer, public_url.trim_end_matches('/').to_owned()));
        self
    }

    /// The address the privacy notice (`/privacy/`) and the terms (`/terms/`) are under. Mail links
    /// to them only when this is set.
    #[must_use]
    pub fn with_legal_url(mut self, url: &str) -> Self {
        self.legal_url = Some(url.trim_end_matches('/').to_owned());
        self
    }

    /// Replaces the address replies go to; `None` sends mail without one.
    #[must_use]
    pub fn with_support(mut self, address: Option<String>) -> Self {
        self.support = address;
        self
    }

    /// Changes how much work hashing a password takes, for a machine that can afford more or less.
    #[must_use]
    pub fn with_password_cost(mut self, cost: PasswordCost) -> Self {
        self.accounts = Accounts::new(cost);
        self
    }

    /// The organization the registry file's sticks belong to, made on first use.
    pub(crate) fn default_org_id(&self) -> Result<String, StoreError> {
        if let Some(id) = self.default_org.get() {
            return Ok(id.clone());
        }
        let organization = if self.sessions.key_wrapping.is_some() {
            match self.store.organization_by_slug("default")? {
                Some(org) => org,
                None => self
                    .insert_organization("default", "Default")?
                    .map_or_else(|| self.store.ensure_organization("default", "Default"), Ok)?,
            }
        } else {
            self.store.ensure_organization("default", "Default")?
        };
        Ok(self.default_org.get_or_init(|| organization.id).clone())
    }

    /// Whether this is the operator's own organization (fails closed when it cannot be looked up).
    pub(crate) fn is_operator(&self, organization: &str) -> bool {
        self.default_org_id().is_ok_and(|id| id == organization)
    }

    /// Checks a heartbeat and, when it is fine, remembers it. Returns its sequence number.
    pub fn accept_heartbeat(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<u64, Rejection> {
        self.accept_heartbeat_reply(stick_header, signature, body)
            .map(|(seq, _)| seq)
    }

    /// Like [`accept_heartbeat`](Self::accept_heartbeat), and also the commands waiting for the stick,
    /// signed, for the reply. They are marked as delivered, and sent again with every heartbeat until
    /// the stick acknowledges them or they expire.
    pub fn accept_heartbeat_reply(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<(u64, Vec<SignedCommand>), Rejection> {
        self.accept_heartbeat_with(
            stick_header,
            signature,
            body,
            &SessionHeaders::default(),
            None,
            |_| {},
        )
    }

    pub(crate) fn accept_heartbeat_with(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        session: &SessionHeaders,
        network: Option<IpAddr>,
        refresh_window: impl FnOnce(Contest),
    ) -> Result<(u64, Vec<SignedCommand>), Rejection> {
        let result = self.check(stick_header, signature, body, None, session, network);
        let logged = result
            .as_ref()
            .map(|checked| checked.seq)
            .map_err(Clone::clone);
        self.record(&logged, "accepted", "sequence not newer", stick_header);
        self.count_refusal(stick_header, signature, body, &logged, false);
        let checked = result?;
        let Checked {
            seq,
            organization,
            id,
            features,
            sites_sha256,
            firewall,
            key,
            ..
        } = &checked;
        // Before the reply is put together, so a changed list goes out with it.
        if let Some(reported) = sites_sha256
            && let Err(error) = self.sync_allowed_sites(organization, id, reported)
        {
            tracing::error!("the allowed sites were not queued: {error}");
        }
        if let Some(firewall) = firewall
            && let Err(error) = self.sync_firewall(
                organization,
                id,
                firewall.replaced_sha256.as_deref(),
                sites_sha256.as_deref(),
            )
        {
            tracing::error!("the firewall list was not queued: {error}");
        }
        // A command the Hub cannot read is not worth refusing the heartbeat: the stick would then
        // look offline. It is picked up with the next one.
        let mut commands = self
            .commands_for_reply(organization, id, *features, sites_sha256.as_deref())
            .unwrap_or_default();
        if let Some(key) = key {
            for signed in &mut commands {
                *signed = ck_crypto::sign_command_with_boot_key(key, signed.command.clone());
            }
        }
        if features.lists(ck_protocol::capability::COUNTDOWN) {
            match self.countdown_for_reply(&checked, refresh_window) {
                Ok(window) => commands.extend(window),
                Err(error) => tracing::error!("the contest window was not sent: {error}"),
            }
        }
        Ok((*seq, commands))
    }

    fn countdown_for_reply(
        &self,
        heartbeat: &Checked,
        refresh_window: impl FnOnce(Contest),
    ) -> Result<Option<SignedCommand>, StoreError> {
        let Checked {
            organization,
            id,
            contest,
            contest_window_sha256,
            key,
            ..
        } = heartbeat;
        if contest.is_empty() {
            return Ok(None);
        }
        let Some(contest) = self.store.contest(organization, contest)? else {
            return Ok(None);
        };
        let now = (self.clock)();
        let window = crate::contests::profile_window(self.store.as_ref(), organization, &contest)?
            .or_else(|| {
                let cached = self.contest_round_window(&contest);
                if self.round_refresh_due(&contest, now) {
                    refresh_window(contest.clone());
                }
                cached.or_else(|| contest.window())
            });
        let Some(window) = window else {
            return Ok(None);
        };
        let start = window.start.into();
        let end = window.end.into();
        if contest_window_sha256.as_ref().is_some_and(|reported| {
            reported.eq_ignore_ascii_case(&ck_protocol::contest_window_sha256(start, end))
        }) {
            return Ok(None);
        }
        let issued_at = now.replace_nanosecond(0).unwrap_or(now);
        let command = ck_protocol::Command {
            id: crate::commands::new_command_id(),
            stick_id: id.clone(),
            issued_at: issued_at.into(),
            expires_at: (issued_at + Duration::seconds(crate::commands::DEFAULT_LIFETIME_SECONDS))
                .into(),
            action: ck_protocol::Action::SetContestWindow { start, end },
        };
        // Do not repeatedly send a judge window outside the protocol's limits.
        if command.check(id, now.into()).is_err() {
            // Organizers see this window listed as valid, so say once an hour why no countdown goes out.
            if self
                .rate_limiter("contest-window-refused", 1, 3600)
                .check(id.as_str(), now, ())
                .is_ok()
            {
                tracing::warn!(stick = %id, "the contest window is outside the protocol limits, so no countdown is sent");
            }
            return Ok(None);
        }
        // Sending is atomic per stick even when live heartbeats overlap.
        if self
            .rate_limiter("contest-window", 1, 60)
            .check(id.as_str(), now, ())
            .is_err()
        {
            return Ok(None);
        }
        if let Some(key) = key {
            return Ok(Some(ck_crypto::sign_command_with_boot_key(key, command)));
        }
        Ok(self
            .stick_secret(id)?
            .filter(|(owner, token, _)| owner == organization && !token.expose().is_empty())
            .map(|(_, token, _)| crate::commands::sign_for_delivery(&token, command)))
    }

    /// Takes in a heartbeat that waited in the queue because the Hub could not be reached. It counts
    /// as received at `received_at`, so a stick is not shown online for an old heartbeat and a
    /// message sent inside its contest window is not refused after the window closed. The per-minute
    /// limit is for live sticks, not for a backlog. No commands are handed out: nobody reads a reply.
    ///
    /// Only the queue may name the time: a stick that could would get around its window.
    pub fn replay_heartbeat(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        received_at: OffsetDateTime,
    ) -> Result<u64, Rejection> {
        self.replay_heartbeat_with(
            stick_header,
            signature,
            body,
            received_at,
            &SessionHeaders::default(),
            None,
        )
    }

    pub(crate) fn replay_heartbeat_with(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        received_at: OffsetDateTime,
        session: &SessionHeaders,
        network: Option<IpAddr>,
    ) -> Result<u64, Rejection> {
        self.saw_queued(received_at);
        let result = self
            .check(
                stick_header,
                signature,
                body,
                Some(received_at),
                session,
                network,
            )
            .map(|checked| checked.seq);
        self.record(&result, "accepted", "sequence not newer", stick_header);
        self.count_refusal(stick_header, signature, body, &result, true);
        result
    }

    /// `queued_at` is set for a message from the queue: when it was received.
    #[allow(clippy::too_many_lines)] // Checks, store and follow-ups of one heartbeat, in order.
    fn check(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        queued_at: Option<OffsetDateTime>,
        session: &SessionHeaders,
        network: Option<IpAddr>,
    ) -> Result<Checked, Rejection> {
        let received_at = queued_at.unwrap_or_else(|| (self.clock)());
        let heartbeat = serde_json::from_slice::<Heartbeat>(body);
        let reports = heartbeat.as_ref().ok();
        let Verified {
            organization,
            id,
            contest,
            key,
            ..
        } = self.authenticate_message(
            SignedMessage {
                stick: stick_header,
                signature,
                body,
                session,
                domain: ck_protocol::HEARTBEAT_SIGNATURE_DOMAIN,
                boot: reports.map(|report| report.boot_id.as_str()),
                announces_session: reports.is_some_and(|report| {
                    report
                        .capabilities
                        .iter()
                        .any(|name| name == ck_protocol::capability::SESSION)
                }),
                queued: queued_at.is_some(),
            },
            received_at,
            Duration::ZERO,
        )?;
        if queued_at.is_none() {
            self.rate_limit(&id)?;
        }
        let mut heartbeat =
            heartbeat.map_err(|_| Rejection::BadRequest("the heartbeat cannot be read"))?;
        if heartbeat.stick_id != id {
            return Err(Rejection::BadRequest("the heartbeat is for another stick"));
        }
        // Capabilities and digests drive Hub decisions, so keep only well-formed reports.
        if !heartbeat.reports_within_limits() {
            return Err(Rejection::BadRequest("the heartbeat reports are not valid"));
        }
        // A stick must not fill the store: an over-limit report is dropped, the heartbeat is kept.
        if heartbeat
            .connectivity
            .as_ref()
            .is_some_and(|c| !c.within_limits())
        {
            tracing::warn!(stick = %id, "connectivity report over the limits dropped");
            heartbeat.connectivity = None;
            // The dropped report may be what held a value the store cannot keep (a NUL): check what
            // is left, not the raw bytes, or the heartbeat is refused after all.
            let kept = serde_json::to_vec(&heartbeat)
                .map_err(|_| Rejection::BadRequest("the heartbeat cannot be read"))?;
            storable(&kept, heartbeat.seq)?;
        } else {
            storable(body, heartbeat.seq)?;
        }

        let _one_at_a_time = self.write_lock(&id);
        let seq = heartbeat.seq;
        let features = Features::of(&heartbeat);
        let sites_sha256 = heartbeat.allowed_sites_sha256.clone();
        let contest_window_sha256 = heartbeat.contest_window_sha256.clone();
        let firewall = heartbeat.firewall.clone().filter(|_| features.firewall);
        let boot = heartbeat.boot_id.clone();
        let head = heartbeat.event_head.as_ref().map(|head| head.seq);
        // Events still waiting on the stick are on their way, not missing.
        let all_sent = heartbeat.queue.as_ref().is_none_or(|q| q.pending == 0);
        let newer = self.store.record_heartbeat_from(
            &organization,
            heartbeat,
            received_at,
            network,
            queued_at.is_some(),
        )?;
        // Even a refused (queued, older) heartbeat may have stored a receipt that changes the answer.
        self.forget_network_checks(&organization, &id, network.is_some());
        if let Some(top) = newer {
            // Not newer, but from the queue it still says the boot was alive then, which is what
            // shows one stick running in two places.
            if queued_at.is_some() {
                self.store
                    .saw_boot(&organization, &id, &boot, received_at)?;
            }
            return Err(Rejection::Conflict(format!(
                "sequence {seq} is not newer than {top}"
            )));
        }
        // A queued heartbeat is old news: what it says was made may have arrived since.
        // A head past what the Hub keeps of a boot is no hole it could ever fill.
        if let Some(head) = head.filter(|head| *head <= MAX_EVENTS_PER_BOOT)
            && all_sent
            && queued_at.is_none()
        {
            // The heartbeat is kept already: a failed read only skips the hole check.
            match self.store.last_event_of_boot(&organization, &id, &boot) {
                Ok(last) => {
                    let last = last.map_or(0, |last| last.event.seq);
                    self.note_hole(&organization, &id, &boot, (last + 1, head), received_at);
                }
                Err(error) => tracing::error!("the holes in the events were not checked: {error}"),
            }
        }
        Ok(Checked {
            seq,
            organization,
            id,
            contest,
            features,
            sites_sha256,
            contest_window_sha256,
            firewall,
            key,
        })
    }

    /// The lock that keeps messages of one stick in order. Another stick may share it; that only
    /// makes it wait, never fail.
    pub(crate) fn write_lock(&self, id: &StickId) -> std::sync::MutexGuard<'_, ()> {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one(id.as_str());
        let at = usize::try_from(hash % self.write.len() as u64).unwrap_or(0);
        self.write[at].locked()
    }

    /// Scoped per-key rate limiter backed by the Hub's bounded, sweeping limiter.
    pub(crate) fn rate_limiter(
        &self,
        scope: &'static str,
        max: u32,
        window_seconds: i64,
    ) -> crate::limiter::RateLimiter<'_> {
        crate::limiter::RateLimiter::new(&self.accounts.limiter, scope, max, window_seconds)
    }

    /// Counts a message of `id` in the current minute and refuses it past the limit.
    fn rate_limit(&self, id: &StickId) -> Result<(), Rejection> {
        self.rate_limiter("stick", MAX_MESSAGES_PER_MINUTE, 60)
            .check(id.as_str(), (self.clock)(), Rejection::TooManyRequests)
    }

    /// The organization a stick belongs to and its credential. A stored retirement always blocks
    /// an older copy in the trusted file. The file's sticks belong to the default organization.
    pub(crate) fn stick_secret(
        &self,
        id: &StickId,
    ) -> Result<Option<(String, Token, Option<CredentialScope>)>, StoreError> {
        let Some((organization, stick)) = self.credential_record(id)? else {
            return Ok(None);
        };
        let token = if stick.sessions.enrol_not_rotated() {
            self.sessions
                .secret(&stick, ck_protocol::ENROL_SECRET_ID)
                .map_err(|_| StoreError("the stick credential could not be opened".to_owned()))?
        } else {
            stick.token
        };
        Ok(Some((organization, token, stick.credential_scope)))
    }

    pub(crate) fn credential_record(
        &self,
        id: &StickId,
    ) -> Result<Option<(String, Stick)>, StoreError> {
        let stored = self.store.stick(id)?;
        // A pre-registered, retired, archived or deleted stick cannot authenticate from the file.
        if stored.as_ref().is_some_and(|(_, stick)| {
            !stick.activated()
                || stick.retired_at.is_some()
                || stick.archived_at.is_some()
                || stick.deleted_at.is_some()
        }) {
            return Ok(None);
        }
        // Once rotated or bound, Cosmos also decides which credentials are valid.
        if stored
            .as_ref()
            .is_some_and(|(_, stick)| stick.sessions != crate::StickSessions::default())
        {
            return Ok(stored);
        }
        let file = {
            let mut registry = self.registry.locked();
            registry.refresh();
            registry.find(id).cloned()
        };
        Ok(match file {
            Some(stick) => Some((self.default_org_id()?, stick)),
            None => stored,
        })
    }

    pub(crate) fn retire_stick(&self, organization: &str, id: &str) -> Result<bool, StoreError> {
        let Ok(id) = StickId::parse(id) else {
            return Ok(false);
        };
        let file = self.registry_entry(organization, &id)?;
        let retired = self
            .store
            .retire_stick(organization, &id, file.as_ref(), (self.clock)())?;
        self.views_changed(organization);
        Ok(retired)
    }

    /// The registry file's entry for the stick, when the organization is the one the file belongs to.
    fn registry_entry(
        &self,
        organization: &str,
        id: &StickId,
    ) -> Result<Option<Stick>, StoreError> {
        let file = {
            let mut registry = self.registry.locked();
            registry.refresh();
            registry.find(id).cloned()
        };
        Ok(match file {
            Some(entry) if organization == self.default_org_id()? => Some(entry),
            _ => None,
        })
    }

    /// The stick as the organization knows it, the registry file first, as in the stick list.
    pub(crate) fn stick_record(
        &self,
        organization: &str,
        id: &StickId,
    ) -> Result<Option<Stick>, StoreError> {
        if let Some(entry) = self.registry_entry(organization, id)? {
            return Ok(Some(entry));
        }
        Ok(self
            .store
            .stick(id)?
            .filter(|(owner, _)| owner == organization)
            .map(|(_, stick)| stick))
    }

    /// What the activity log calls a stick: its team, or its id.
    pub(crate) fn stick_name(&self, organization: &str, id: &str) -> String {
        let team = StickId::parse(id).ok().and_then(|id| {
            let stored = self.store.stick(&id).ok().flatten();
            stored
                .filter(|(owner, _)| owner == organization)
                .map(|(_, stick)| stick)
                .or_else(|| self.registry_entry(organization, &id).ok().flatten())
                .map(|stick| stick.team)
        });
        team.filter(|team| !team.is_empty())
            .unwrap_or_else(|| format!("stick {id}"))
    }

    /// Archives a stick for `days`: it stops being accepted and is deleted when the time is up,
    /// unless it is restored first. Returns false for a stick that is unknown or already deleted.
    pub(crate) fn archive_stick(
        &self,
        organization: &str,
        id: &str,
        days: i64,
    ) -> Result<bool, StoreError> {
        let Ok(id) = StickId::parse(id) else {
            return Ok(false);
        };
        let file = self.registry_entry(organization, &id)?;
        let now = (self.clock)();
        let archived = self.store.archive_stick(
            organization,
            &id,
            file.as_ref(),
            now,
            now + Duration::days(days),
        )?;
        self.views_changed(organization);
        Ok(archived)
    }

    /// Brings an archived stick back. Returns false when it is not archived.
    pub(crate) fn restore_stick(&self, organization: &str, id: &str) -> Result<bool, StoreError> {
        let Ok(id) = StickId::parse(id) else {
            return Ok(false);
        };
        let restored = self.store.restore_stick(organization, &id)?;
        self.views_changed(organization);
        Ok(restored)
    }

    /// Deletes an archived stick and everything kept about it, the recording files included. Only
    /// an archived stick can be deleted. Returns false when it is not archived.
    ///
    /// # Errors
    /// [`StoreError`] when a recording file cannot be removed from storage (nothing else is
    /// removed then, and the call can be repeated) or the store fails.
    pub(crate) fn delete_stick(&self, organization: &str, id: &str) -> Result<bool, StoreError> {
        let Ok(id) = StickId::parse(id) else {
            return Ok(false);
        };
        let archived = self.store.stick(&id)?.is_some_and(|(owner, stick)| {
            owner == organization && stick.archived_at.is_some() && stick.deleted_at.is_none()
        });
        if !archived {
            return Ok(false);
        }
        if let Some((blobs, _)) = self.recordings.as_ref() {
            for recording in self.store.recordings_of(organization, &id, u32::MAX)? {
                blobs.delete(&recording.blob(organization)).map_err(|_| {
                    StoreError("a recording could not be removed from storage".to_owned())
                })?;
            }
        }
        // No refusal flush runs meanwhile, so none writes this stick's counts back.
        let _no_flush = self.refusals.io.locked();
        // Before the delete too: a save after it would bring back the events' folded copy.
        self.forget_kept(|(org, kept)| org == organization && *kept == id);
        let deleted = self.store.delete_stick(organization, &id, (self.clock)());
        // Forget first: a delete that failed part way may have removed events, and the list only
        // notices events that were added.
        let key = (organization.to_owned(), id.clone());
        self.stick_summaries.locked().remove(&key);
        self.forget_kept(|kept| *kept == key);
        let deleted = deleted?;
        if deleted {
            // A fold made after the store collected the stick's documents is not in its sweep.
            self.store.delete_stick_fold(organization, &id)?;
            self.sessions.forget_stick(&id);
            self.forget_refusals(organization, &id);
            self.views_changed(organization);
        }
        Ok(deleted)
    }

    /// Deletes the archived sticks whose time is up. Returns how many it deleted.
    ///
    /// # Errors
    /// [`StoreError`] when the organizations or their sticks cannot be read.
    pub fn purge_archived_sticks(&self) -> Result<usize, StoreError> {
        let now = (self.clock)();
        let mut removed = 0;
        for organization in self.store.organizations()? {
            crate::retention::pace();
            for id in self.store.sticks_due_for_deletion(&organization.id, now)? {
                crate::retention::pace();
                let name = self.stick_name(&organization.id, id.as_str());
                match self.delete_stick(&organization.id, id.as_str()) {
                    Ok(true) => {
                        removed += 1;
                        let what = format!("deleted the archived {name}: its time was up");
                        self.note(&organization.id, "", what, Some(id.as_str()));
                    }
                    Ok(false) => {}
                    // One stick that cannot be removed now does not hold up the others.
                    Err(error) => tracing::warn!("an archived stick could not be deleted: {error}"),
                }
            }
        }
        Ok(removed)
    }

    /// Removes what is past its time: ended sessions, mailed links and invitations, accounts never
    /// confirmed or approved, old commands and old enrolment codes. They also go when the next one is made, but a
    /// quiet Hub would then keep them for ever.
    ///
    /// # Errors
    /// [`StoreError`] when something cannot be read or removed.
    pub fn purge_expired(&self) -> Result<(), StoreError> {
        let now = (self.clock)();
        self.store.delete_expired_sessions(now)?;
        self.store.delete_expired_email_tokens(now)?;
        self.store.delete_expired_invitations(now)?;
        self.store
            .delete_unverified_users_before(now - Duration::hours(UNVERIFIED_LIFETIME_HOURS))?;
        self.store
            .delete_stale_pending_users_before(now - Duration::days(PENDING_LIFETIME_DAYS), now)?;
        for organization in self.store.organizations()? {
            crate::retention::pace();
            self.store
                .delete_commands_before(&organization.id, now - Duration::days(HISTORY_DAYS))?;
            self.store
                .delete_enrolment_codes_before(&organization.id, now - Duration::days(KEEP_DAYS))?;
            self.store
                .delete_refusals_before(&organization.id, now - Duration::days(HISTORY_DAYS))?;
            self.store
                .delete_offline_before(&organization.id, now - Duration::days(HISTORY_DAYS))?;
        }
        Ok(())
    }

    /// Takes in an event. A problem with the chain never makes the Hub refuse it: the stick would
    /// send it again for ever and block everything behind it. The problem is kept with the event
    /// and shown as a warning, because a gap or a changed event is the thing worth seeing.
    ///
    /// An event the Hub already has is a [`Rejection::Conflict`], which the stick counts as sent.
    pub fn accept_event(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<u64, Rejection> {
        self.accept_event_with(stick_header, signature, body, &SessionHeaders::default())
    }

    pub(crate) fn accept_event_with(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        session: &SessionHeaders,
    ) -> Result<u64, Rejection> {
        let result = self.check_event(stick_header, signature, body, None, session);
        self.record(
            &result,
            "event accepted",
            "event already received",
            stick_header,
        );
        self.count_refusal(stick_header, signature, body, &result, false);
        result
    }

    /// Takes in an event that waited in the queue, as [`replay_heartbeat`](Self::replay_heartbeat)
    /// does. A newer event may have reached the Hub directly in the meantime, and the stick has
    /// already dropped its copy of this one, so an older event is kept (with a note) unless the Hub
    /// has that very one.
    pub fn replay_event(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        received_at: OffsetDateTime,
    ) -> Result<u64, Rejection> {
        self.replay_event_with(
            stick_header,
            signature,
            body,
            received_at,
            &SessionHeaders::default(),
        )
    }

    pub(crate) fn replay_event_with(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        received_at: OffsetDateTime,
        session: &SessionHeaders,
    ) -> Result<u64, Rejection> {
        self.saw_queued(received_at);
        let result = self.check_event(stick_header, signature, body, Some(received_at), session);
        self.record(
            &result,
            "event accepted",
            "event already received",
            stick_header,
        );
        self.count_refusal(stick_header, signature, body, &result, true);
        result
    }

    #[allow(clippy::too_many_lines)] // Keep the order of authentication, chain checks and commit visible.
    fn check_event(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        queued_at: Option<OffsetDateTime>,
        session: &SessionHeaders,
    ) -> Result<u64, Rejection> {
        let received_at = queued_at.unwrap_or_else(|| (self.clock)());
        let event = serde_json::from_slice::<Event>(body);
        // Guard: expired credentials must not be revived by trusting stick-supplied event.sent_at.
        let Verified {
            organization,
            id,
            scope,
            weak,
            online_keyed,
            ..
        } = self.authenticate_message(
            SignedMessage {
                stick: stick_header,
                signature,
                body,
                session,
                domain: ck_protocol::EVENT_SIGNATURE_DOMAIN,
                boot: event.as_ref().ok().map(|event| event.boot_id.as_str()),
                announces_session: false,
                queued: queued_at.is_some(),
            },
            received_at,
            Duration::ZERO,
        )?;
        if queued_at.is_none() {
            self.rate_limit(&id)?;
        }
        let event = event.map_err(|_| Rejection::BadRequest("the event cannot be read"))?;
        if event.stick_id != id {
            return Err(Rejection::BadRequest("the event is for another stick"));
        }
        // What the Hub shows to organizers is checked here once more: the stick checked it, but a
        // signed event only proves who sent it, not that it is well formed.
        if !payload_is_valid(&event) {
            return Err(Rejection::BadRequest("the event is not valid"));
        }
        if scope.is_some_and(|scope| !scope.agrees_with(event.payload.get("contest_id"))) {
            return Err(Rejection::Unauthorized);
        }
        storable(body, event.seq)?;

        let _one_at_a_time = self.write_lock(&id);
        let last_of_boot = self
            .store
            .last_event_of_boot(&organization, &id, &event.boot_id)?;
        let new_boot = last_of_boot.is_none();
        let last_of_boot = last_of_boot.as_ref();
        // A repeat is answered as a conflict whatever the budgets say: the stick counts that as sent,
        // while a 429 would keep it queued.
        let older = last_of_boot.is_some_and(|last| event.seq <= last.event.seq);
        // Guard: a re-sent event below the newest is taken only into a recorded hole, and only
        // when it links to both neighbours, so nothing can be slipped into a kept chain.
        let fills = older && queued_at.is_none() && self.fits_hole(&organization, &event)?;
        if older && queued_at.is_none() && !fills {
            return Err(Rejection::Conflict(ck_protocol::duplicate_event_body(
                event.seq,
            )));
        }
        if event.seq > MAX_EVENTS_PER_BOOT
            || self.stored_events(&organization, &id)? >= MAX_EVENTS_PER_STICK
        {
            return Err(Rejection::TooManyRequests);
        }
        // A queued event is only marked: what it follows may still be on the way.
        let integrity = if fills {
            None
        } else if queued_at.is_some() {
            Some(QUEUED)
        } else {
            chain_problem(&event, last_of_boot.map(|last| &last.event), &Hashes::new())
        };
        let seq = event.seq;
        let boot = event.boot_id.clone();
        let after = last_of_boot.map_or(0, |last| last.event.seq);
        let ack_event = (event.kind == EventKind::CommandAck).then(|| event.clone());
        let integrity = event_integrity(weak, integrity);
        let follow = StoredEvent {
            received_at,
            event: event.clone(),
            integrity: integrity.clone(),
            online_keyed,
        };
        let stored = match self.store.append_event(
            &organization,
            event,
            received_at,
            integrity,
            online_keyed,
        ) {
            Ok(stored) => stored,
            Err(error) => {
                // The write may have gone through before the error: count again from the store.
                self.event_totals.locked().remove(&id);
                return Err(error.into());
            }
        };
        // A copy the database dropped (another process won the race) changes nothing.
        if stored {
            self.metrics.count(crate::metrics::Metric::Events);
            if let Some(total) = self.event_totals.locked().get_mut(&id) {
                *total += 1;
            }
            // No views_changed: a stick's events and heartbeats show in the list after the cache
            // TTL. Invalidating here made every read a miss under steady traffic.
            if !older {
                self.note_hole(
                    &organization,
                    &id,
                    &boot,
                    (after + 1, seq.saturating_sub(1)),
                    // Now, not when a queued event was received: the backlog may still be draining.
                    (self.clock)(),
                );
            }
            if let Err(error) = self.repair(&organization, &follow.event) {
                tracing::error!("the holes in the events were not updated: {error}");
            }
            self.follow_event(&organization, &follow);
            if new_boot && follow.event.kind == EventKind::Boot {
                self.end_pause_on_reboot(&organization, &id, &follow.event, received_at);
            }
            if let Some(event) = ack_event {
                self.apply_ack(&organization, &id, &event, received_at);
            }
        }
        Ok(seq)
    }

    /// The stick keeps its pause in tmpfs, so a reboot unlocks it and it never reports the end: the
    /// approved span ends at the boot, and the rest of it is not approved. The boot itself stays
    /// inside the span (a power cut). A Boot event sent before the pause began is not a reboot of it.
    /// shortcut: only a Boot event ends it; a stick that sends heartbeats of a new boot but no
    /// Boot event keeps its span until it ends, and a Pause command still queued for it is not
    /// cancelled. Act on the heartbeat's new boot id when that shows up.
    fn end_pause_on_reboot(
        &self,
        organization: &str,
        stick: &StickId,
        event: &Event,
        at: OffsetDateTime,
    ) {
        let ended = self.store.pauses(organization, at).and_then(|all| {
            let began = event.sent_at.as_offset_date_time();
            if all
                .iter()
                .any(|p| p.stick_id == *stick && p.covers(at) && p.from <= began)
            {
                self.store.end_pause(organization, stick, at)?;
            }
            Ok(())
        });
        if let Err(error) = ended {
            tracing::error!("the pause was not ended at the reboot: {error}");
        }
    }

    /// What a kept event changes in the stick's holes: it fills its own place, and a `queue_gap`
    /// settles the ones it names.
    fn repair(&self, organization: &str, event: &Event) -> Result<(), StoreError> {
        self.fill_hole(organization, &event.stick_id, &event.boot_id, event.seq)?;
        if event.kind == EventKind::QueueGap
            && let Ok(gap) = serde_json::from_value::<ck_protocol::QueueGap>(event.payload.clone())
        {
            self.close_holes(organization, event, &gap)?;
        }
        Ok(())
    }

    /// How many events the stick has stored. The caller holds the stick's write lock.
    fn stored_events(&self, organization: &str, id: &StickId) -> Result<u64, StoreError> {
        if let Some(total) = self.event_totals.locked().get(id) {
            return Ok(*total);
        }
        let total = self.store.event_count(organization, id)?;
        self.event_totals.locked().insert(id.clone(), total);
        Ok(total)
    }

    /// The whole network history of one stick of the organization, or `None` for an id that is not
    /// one. A stick of another organization has no events here, so its history is empty.
    pub fn network_of(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<NetworkView>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        // The list's fold of the stick's events has the page; a stick it does not keep is read in full.
        if let Some(view) = self.kept_or_none(organization, &id, |history| history.network.view()) {
            return Ok(Some(view));
        }
        let stored = self
            .store
            .events_of_kinds(organization, &id, &[EventKind::Network])?;
        Ok(Some(network::view(&stored)))
    }

    /// [`Self::with_kept`], where a failed read of the store is the same as a stick not kept.
    fn kept_or_none<T>(
        &self,
        organization: &str,
        id: &StickId,
        read: impl FnOnce(&StickHistory) -> T,
    ) -> Option<T> {
        self.with_kept(organization, id, read)
            .inspect_err(
                |error| tracing::warn!(%error, "the kept events could not be brought up to date"),
            )
            .ok()
            .flatten()
    }

    /// Reads from the events the list keeps of the stick, after taking in what the store got since
    /// the list last read. `None` when the stick is not kept (or no longer fits): the caller reads
    /// the store.
    fn with_kept<T>(
        &self,
        organization: &str,
        id: &StickId,
        read: impl FnOnce(&StickHistory) -> T,
    ) -> Result<Option<T>, StoreError> {
        // A stick the list never kept has no state to make here.
        let Some(handle) = self
            .stick_events
            .locked()
            .get(&(organization.to_owned(), id.clone()))
            .map(Arc::clone)
        else {
            return Ok(None);
        };
        let mut state = handle.locked();
        // Events stored without a time (before the Hub recorded it) cannot be read since.
        let Some(after) = state.seen.as_ref().and_then(|seen| seen.newest_stored) else {
            return Ok(None);
        };
        if state.history.is_none()
            || self
                .read_since(organization, id, &mut state, after - self.stored_overlap_us)?
                .is_some()
        {
            return Ok(None);
        }
        Ok(state.history.as_ref().map(read))
    }

    /// What the stick reported as submitted, and what the judge says the same people submitted.
    /// The fields are Codeforces; `vjudge` holds the same for `VJudge` when the stick was used there.
    pub fn submissions_of(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Option<SubmissionsView>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        // The list's fold has the page's network entries and keeps what else it reads (the kept page
        // loads are cut to what the judge proof reads); a stick it does not keep is read in full.
        let kept = self.kept_or_none(organization, &id, |history| {
            let stored: Vec<_> = history
                .events
                .iter()
                .filter(|item| SUBMISSION_PAGE_KINDS.contains(&item.event.kind))
                .cloned()
                .collect();
            (
                stored,
                history.first_seen.clone(),
                history.network.view().entries,
            )
        });
        let (stored, heard, entries) = if let Some(kept) = kept {
            kept
        } else {
            // The kinds this page reads; a stick's other events (heartbeat-sized noise) stay in the store.
            let stored = self
                .store
                .events_of_kinds(organization, &id, SUBMISSION_PAGE_KINDS)?;
            // When each boot was first heard of counts events of every kind (an unexplained reboot).
            let heard = self.store.boot_first_seen(organization, &id)?;
            let entries = network::view(&stored).entries;
            (stored, heard, entries)
        };
        self.submissions_from(organization, &id, &stored, &heard, &entries)
            .map(Some)
    }

    fn submissions_from(
        &self,
        organization: &str,
        id: &StickId,
        stored: &[StoredEvent],
        heard: &HashMap<String, OffsetDateTime>,
        entries: &[network::EntryView],
    ) -> Result<SubmissionsView, StoreError> {
        let now = (self.clock)();
        let live_calls = std::cell::Cell::new(0usize);
        let events: Vec<_> = stored
            .iter()
            .filter_map(crate::judge::submit_event)
            .filter(|event| event.accepted)
            .collect();
        let contests = self.contests(organization)?;
        let entry = self
            .stick_entries(organization)?
            .into_iter()
            .find(|entry| entry.stick_id == *id);
        let mut evidence = Evidence::new();
        if let Some(entry) = &entry {
            evidence.insert(
                id.to_string(),
                self.submission_evidence(
                    organization,
                    entry,
                    stored,
                    heard,
                    &contests,
                    events.iter().map(|event| (event.judge, event.contest_id)),
                ),
            );
        }
        let mut view = self.submissions_for(
            organization,
            JudgeKind::Codeforces,
            stored,
            now,
            &live_calls,
            &evidence,
        );
        let vjudge = self.submissions_for(
            organization,
            JudgeKind::Vjudge,
            stored,
            now,
            &live_calls,
            &evidence,
        );
        // Before calling a submission the stick did not report a suspect, ask the other sticks.
        let others: Vec<_> = self
            .store
            .submission_events(organization)?
            .into_iter()
            .filter(|event| event.accepted && event.key.0 != id.as_str())
            .collect();
        submissions::credit_other_sticks(&mut view, &others);
        let mut vjudge = vjudge;
        submissions::credit_other_sticks(&mut vjudge, &others);
        let seen = account_watch::accounts(stored);
        // An account only an `account` event names still needs its history checked, or marked unreadable:
        // leaving it out would read as "this account submitted nothing".
        let vjudge_account = seen.iter().any(|a| a.judge == JudgeKind::Vjudge);
        view.vjudge =
            (!vjudge.handles.is_empty() || !vjudge.submissions.is_empty() || vjudge_account)
                .then(|| Box::new(vjudge));
        let contest = entry.as_ref().map_or("", |entry| entry.contest.as_str());
        let marked = marked_of(&contests, contest);
        view.activity = account_watch::activity_of(stored, entries, &marked);
        let target = HistoryOf {
            organization,
            accounts: &seen,
            marked: &marked,
            events,
            evidence: &evidence,
            now,
        };
        let rounds = |kind| rounds_of(&contests, kind);
        (view.history, view.history_note) = self.history_for(
            &target,
            JudgeKind::Codeforces,
            &rounds(JudgeKind::Codeforces),
            &live_calls,
        );
        if let Some(vjudge) = view.vjudge.as_mut() {
            (vjudge.history, vjudge.history_note) = self.history_for(
                &target,
                JudgeKind::Vjudge,
                &rounds(JudgeKind::Vjudge),
                &live_calls,
            );
        }
        Ok(view)
    }

    /// What the firewall of a stick flagged. The stick's recordings are read only when there is an
    /// alert, because the picture of each is looked up there.
    fn alerts_of(
        &self,
        organization: &str,
        stick: &StickId,
        stored: &[StoredEvent],
    ) -> Result<(Vec<account_watch::AlertView>, Vec<account_watch::AlertView>), StoreError> {
        let any = stored
            .iter()
            .any(|s| s.event.kind == EventKind::NetworkAlert);
        let recordings = if any {
            self.store
                .recordings_of(organization, stick, crate::recordings::LIST_LIMIT)?
        } else {
            Vec::new()
        };
        Ok((
            account_watch::alerts(stored, &recordings),
            account_watch::bluetooth_alerts(stored, &recordings),
        ))
    }

    /// Everything the judge says each account of the stick submitted. A judge that cannot be asked
    /// leaves the list empty; the submissions view says why in its own note.
    ///
    /// What the judge lists is joined with what the watcher kept of the contests followed on this
    /// judge, because a judge may not list a person's contest submissions (`VJudge` lists only
    /// the ones outside any contest). The note says when some account's list could not be read.
    fn history_for(
        &self,
        target: &HistoryOf,
        kind: JudgeKind,
        rounds: &[u64],
        live_calls: &std::cell::Cell<usize>,
    ) -> (Vec<account_watch::HistoryRow>, Option<String>) {
        let accounts: Vec<&account_watch::AccountView> =
            target.accounts.iter().filter(|a| a.judge == kind).collect();
        let Some(judge) = self.judges.get(&kind) else {
            // Said, not left empty: an empty list would read as "this account submitted nothing".
            let note = (!accounts.is_empty()).then(|| {
                format!(
                    "The Hub cannot read {}: could not read history for {}.",
                    kind.label(),
                    names(&accounts)
                )
            });
            return (Vec::new(), note);
        };
        let events: Vec<SubmitEvent> = target
            .events
            .iter()
            .filter(|e| e.judge == kind)
            .cloned()
            .collect();
        let (mut found, mut failed) = (Vec::new(), Vec::new());
        for account in accounts {
            // Contest numbers are never this large, so the key cannot meet a contest's.
            let key = (kind, u64::MAX, account.handle.to_lowercase());
            let current = (self.clock)();
            let cached = self.judged.lock().ok().and_then(|cache| {
                let (at, rows) = cache.get(&key)?;
                (current - *at < Duration::seconds(60)).then(|| rows.clone())
            });
            let fetched = cached.or_else(|| {
                if live_calls.get() >= MAX_LIVE_JUDGE_CALLS {
                    return None;
                }
                live_calls.set(live_calls.get() + 1);
                let rows = judge
                    .history_of(&account.handle)
                    .inspect_err(|error| tracing::warn!(%error, "no history from the judge"))
                    .ok()?;
                if let Ok(mut cache) = self.judged.lock() {
                    cache.insert(key, ((self.clock)(), rows.clone()));
                }
                Some(rows)
            });
            let mut rows = fetched.unwrap_or_else(|| {
                failed.push(account);
                Vec::new()
            });
            for round in rounds {
                rows.extend(
                    self.store
                        .judge_submissions(target.organization, kind.key(), *round)
                        .unwrap_or_default(),
                );
            }
            // The same submission may come from both: the judge's id tells it.
            let mut seen_ids = HashSet::new();
            rows.retain(|row| {
                row.submission_id
                    .is_none_or(|id| seen_ids.insert((row.contest_id, id)))
            });
            found.extend(account_watch::history(
                account,
                &rows,
                target.marked,
                &events,
                target.now,
                target.evidence,
            ));
        }
        found.sort_by_key(|row| std::cmp::Reverse(row.submitted_at));
        let note = (!failed.is_empty()).then(|| {
            format!(
                "{}: could not read history for {}. The list may be incomplete.",
                kind.label(),
                names(&failed)
            )
        });
        (found, note)
    }

    fn kept_submissions(
        &self,
        organization: &str,
        kind: JudgeKind,
        contest: u64,
        handle: &str,
    ) -> Vec<JudgeSubmission> {
        let mut kept = self
            .store
            .judge_submissions(organization, kind.key(), contest)
            .unwrap_or_default();
        kept.retain(|s| s.handles.iter().any(|h| h.eq_ignore_ascii_case(handle)));
        kept
    }

    fn submissions_for(
        &self,
        organization: &str,
        kind: JudgeKind,
        stored: &[StoredEvent],
        now: OffsetDateTime,
        live_calls: &std::cell::Cell<usize>,
        evidence: &Evidence,
    ) -> SubmissionsView {
        let ask = |contest: u64, handle: &str| {
            let judge = self
                .judges
                .get(&kind)
                .expect("asked only when there is a judge");
            let key = (kind, contest, handle.to_lowercase());
            let current = (self.clock)();
            if let Ok(cache) = self.judged.lock()
                && let Some((at, found)) = cache.get(&key)
                && current - *at < Duration::seconds(30)
            {
                return Ok(found.clone());
            }
            if live_calls.get() >= MAX_LIVE_JUDGE_CALLS {
                let kept = self.kept_submissions(organization, kind, contest, handle);
                if kept.is_empty() {
                    return Err(CodeforcesError::Request(
                        "live request budget reached".to_owned(),
                    ));
                }
                return Ok(kept);
            }
            live_calls.set(live_calls.get() + 1);
            let found = match judge.submissions_of(contest, handle) {
                Ok(found) => found,
                // The watcher keeps what the judge said, so a judge that is down for a while does
                // not blank the page. With nothing kept the judge's own error is told.
                Err(error) => {
                    // Only this person's rows count: with none of them the outage is still told.
                    let kept = self.kept_submissions(organization, kind, contest, handle);
                    if kept.is_empty() {
                        return Err(error);
                    }
                    return Ok(kept);
                }
            };
            if let Ok(mut cache) = self.judged.lock() {
                cache.insert(key, ((self.clock)(), found.clone()));
            }
            Ok(found)
        };
        let ask: Option<&submissions::Ask<'_>> = if self.judges.contains_key(&kind) {
            Some(&ask)
        } else {
            None
        };
        submissions::view_of(kind, stored, ask, now, evidence)
    }

    /// The kept submissions of a judge round with the stick that reported each and the available
    /// roster evidence.
    pub fn contest_submissions(
        &self,
        organization: &str,
        kind: JudgeKind,
        contest_id: u64,
    ) -> Result<ContestView, StoreError> {
        self.contest_submissions_for(organization, kind, contest_id, None)
    }

    /// Judge submissions and roster for a named organizer contest using this round.
    pub fn contest_submissions_for(
        &self,
        organization: &str,
        kind: JudgeKind,
        contest_id: u64,
        organizer_contest: Option<&str>,
    ) -> Result<ContestView, StoreError> {
        self.contest_evidence(organization, kind, contest_id, organizer_contest, None)
    }

    #[allow(clippy::too_many_lines)] // One report, assembled from the round and its roster.
    pub(crate) fn contest_evidence(
        &self,
        organization: &str,
        kind: JudgeKind,
        contest_id: u64,
        organizer_contest: Option<&str>,
        report_sticks: Option<&[Stick]>,
    ) -> Result<ContestView, StoreError> {
        let mut judged = self
            .store
            .judge_submissions(organization, kind.key(), contest_id)?;
        let mut events: Vec<SubmitEvent> = self
            .store
            .submission_events(organization)?
            .into_iter()
            .filter(|event| event.judge == kind && event.contest_id == contest_id && event.accepted)
            .collect();
        let now = (self.clock)();
        let round = crate::store::Round {
            judge: kind,
            round_id: contest_id,
        };
        let sticks = self.stick_entries(organization)?;
        let contests = self.contests(organization)?;
        let related: Vec<_> = contests
            .iter()
            .filter(|c| c.rounds.contains(&round))
            .collect();
        // An unqualified request cannot choose a venue when the round has several.
        let selected = match organizer_contest {
            Some(name) => related.iter().copied().find(|c| c.name == name),
            None => match related.as_slice() {
                [only] => Some(*only),
                _ => None,
            },
        };
        let configured = selected
            .map(|contest| crate::contests::profile_window(&*self.store, organization, contest))
            .transpose()?
            .flatten();
        let judge_window = if configured.is_none() {
            self.round_of(kind, contest_id)
        } else {
            None
        };
        let roster = if selected.is_some() {
            self.roster(organization, &sticks, &contests, now)?
        } else {
            Vec::new()
        };
        let assigned = |entry: &&crate::roster::StickRoster| {
            entry.round == round && selected.is_some_and(|c| c.name == entry.contest)
        };
        let window = configured
            .or_else(|| {
                crate::contests::window_near(
                    roster.iter().filter(assigned).map(|entry| entry.window),
                    now,
                )
            })
            .or(judge_window)
            .or_else(|| selected.and_then(Contest::window));
        let current: Vec<_> = roster
            .iter()
            .filter(assigned)
            .filter(|entry| {
                window.is_some_and(|w| w.start < entry.window.end && entry.window.start < w.end)
            })
            .collect();
        let roster_flags = if report_sticks.is_none() {
            self.roster_flags(organization, &current, &judged, &events)?
        } else {
            Vec::new()
        };
        let mut ambiguous = false;
        if let Some((contest, window)) = selected.zip(window).filter(|_| related.len() > 1) {
            for other in related
                .into_iter()
                .filter(|other| other.name != contest.name)
            {
                let other_window =
                    crate::contests::profile_window(&*self.store, organization, other)?
                        .or(judge_window)
                        .or_else(|| other.window());
                if other_window.is_none_or(|w| w.start < window.end && window.start < w.end) {
                    ambiguous = true;
                    break;
                }
            }
            judged.retain(|row| (window.start..window.end).contains(&row.submitted_at));
            events.retain(|event| {
                current
                    .iter()
                    .any(|entry| entry.stick.as_str() == event.key.0)
            });
        }

        if let Some(report_sticks) = report_sticks {
            // An export only matches evidence from this contest's assigned sticks and known window.
            judged.retain(|row| crate::report::within(window, row.submitted_at));
            let ids: HashSet<_> = report_sticks
                .iter()
                .map(|stick| stick.stick_id.as_str())
                .collect();
            events.retain(|event| {
                ids.contains(event.key.0.as_str()) && crate::report::within(window, event.at)
            });
        }
        // shortcut: reads the older events too for rows outside the roster window. Keep handles
        // apart when an organization's events no longer fit that.
        let mut people = HashSet::new();
        let mut evidence = Evidence::new();
        let reporting: HashSet<_> = events.iter().map(|event| event.key.0.as_str()).collect();
        for stick in &sticks {
            let reported = reporting.contains(stick.stick_id.as_str());
            if report_sticks.is_some() && !reported {
                continue;
            }
            let stored = self.store.events(organization, &stick.stick_id)?;
            if report_sticks.is_none() {
                people.extend(submissions::people_of(kind, &stored));
            }
            if reported {
                evidence.insert(
                    stick.stick_id.to_string(),
                    self.submission_evidence(
                        organization,
                        stick,
                        &stored,
                        &HashMap::new(),
                        &contests,
                        [(kind, contest_id)],
                    ),
                );
            }
        }
        let current_handles = current
            .iter()
            .flat_map(|entry| entry.handles())
            .map(str::to_ascii_lowercase)
            .collect();
        let earlier = roster
            .iter()
            .filter(|entry| {
                entry.round.judge == kind
                    && window.is_some_and(|w| entry.window.end <= w.start)
                    && selected.is_some_and(|c| c.name != entry.contest)
            })
            .flat_map(crate::roster::StickRoster::handles)
            .map(str::to_ascii_lowercase)
            .collect();
        let roster_scope = window
            .filter(|w| w.start <= now)
            .filter(|_| selected.is_some())
            .map(|window| contest::RosterScope {
                window,
                people: &current_handles,
                earlier: &earlier,
                ambiguous,
                venue_only: if ambiguous {
                    None
                } else if kind == JudgeKind::Vjudge {
                    Some(true)
                } else {
                    self.judges
                        .get(&kind)
                        .and_then(|judge| judge.venue_only(contest_id))
                },
            });
        let mut view = contest::view(
            contest_id,
            &judged,
            &events,
            &people,
            roster_scope.as_ref(),
            &evidence,
        );
        view.site = kind.site();
        view.round = window;
        if let Some(contest) = selected {
            view.names = self.store.contest_names(organization, &contest.name)?;
        }
        view.roster_flags = if report_sticks.is_some() {
            self.roster_flags(organization, &current, &judged, &events)?
        } else {
            roster_flags
        };
        if report_sticks.is_some() {
            // Shared simultaneous rounds cannot assign unmatched judge rows to a venue.
            if ambiguous {
                view.submissions.retain(|row| row.stick_id.is_some());
                for entry in &mut view.roster_flags {
                    entry
                        .flags
                        .retain(|flag| flag.kind != "bound_handle_submits_elsewhere");
                }
            }
            // Unflagged public-round strangers are outside this contest's participant scope.
            view.submissions_not_from_a_stick
                .retain(|row| row.roster_flag.is_some());
        }
        if let Some(read) = self
            .store
            .participants_read(organization, kind, contest_id)?
        {
            match read.outcome {
                crate::store::ParticipantsOutcome::Known => view.judge_read_at = Some(read.read_at),
                crate::store::ParticipantsOutcome::Refused { reason } => {
                    view.participants_refusal = Some(reason);
                }
            }
        }
        view.judge_stale = contest::judge_stale(view.round, view.judge_read_at, now);
        Ok(view)
    }

    /// When the judge says the contest runs. Nothing when it cannot be asked or does not say: the
    /// page then leaves the times out instead of failing.
    pub(crate) fn round_of(&self, kind: JudgeKind, contest_id: u64) -> Option<RoundWindow> {
        let judge = self.judges.get(&kind)?;
        let now = (self.clock)();
        let key = (kind, contest_id);
        if let Ok(cache) = self.rounds.lock()
            && let Some((at, round)) = cache.get(&key)
            && now - *at < ROUND_FOR
        {
            return *round;
        }
        let asked = judge.round_of(contest_id);
        let Ok(mut cache) = self.rounds.lock() else {
            return asked.ok().flatten();
        };
        // One failed read must not hide a window the judge already gave: keep it and ask again later.
        let round = match asked {
            Ok(round) => round,
            Err(_) => cache.get(&key).and_then(|(_, round)| *round),
        };
        cache.insert(key, (now, round));
        round
    }

    fn round_refresh_due(&self, contest: &Contest, now: OffsetDateTime) -> bool {
        let rounds = self.rounds.locked();
        let asking = self.asking_rounds.locked();
        contest
            .rounds
            .iter()
            .map(|round| (round.judge, round.round_id))
            .any(|key| {
                self.judges.contains_key(&key.0)
                    && !asking.contains(&key)
                    && rounds
                        .get(&key)
                        .is_none_or(|(at, _)| now - *at >= ROUND_FOR)
            })
    }

    /// What the judge last said about the contest, however long ago, without asking it. `None` when it was
    /// never asked or did not say.
    /// Drops the cached event count of a stick, after retention deleted some of its events.
    ///
    /// # Errors
    /// [`StoreError`] when the saved history of the stick cannot be removed: it holds the deleted events.
    pub(crate) fn forget_event_total(
        &self,
        organization: &str,
        stick: &StickId,
        events_removed: bool,
    ) -> Result<(), StoreError> {
        self.event_totals.locked().remove(stick);
        self.forget_kept(|(_, kept)| kept == stick);
        if !events_removed {
            return Ok(());
        }
        let deleted = self.store.delete_stick_fold(organization, stick);
        // A list read between the two may have restored the fold just deleted.
        self.forget_kept(|(_, kept)| kept == stick);
        deleted
    }

    pub(crate) fn known_round_of(&self, kind: JudgeKind, contest_id: u64) -> Option<RoundWindow> {
        let cache = self.rounds.lock().ok()?;
        cache.get(&(kind, contest_id)).and_then(|(_, round)| *round)
    }

    pub(crate) fn stick_entries(&self, organization: &str) -> Result<Vec<Stick>, StoreError> {
        self.stick_entries_with_registry(organization, organization == self.default_org_id()?)
    }

    pub(crate) fn stick_entries_with_registry(
        &self,
        organization: &str,
        include_registry: bool,
    ) -> Result<Vec<Stick>, StoreError> {
        // The registry file's sticks belong to the default organization.
        let mut entries: Vec<Stick> = if include_registry {
            let mut registry = self.registry.locked();
            registry.refresh();
            registry.all().cloned().collect()
        } else {
            Vec::new()
        };
        for stick in self.store.sticks(organization)? {
            if stick.deleted_at.is_some() {
                // A deleted stick leaves a tombstone, so the registry file cannot bring it back.
                entries.retain(|entry| entry.stick_id != stick.stick_id);
            } else if let Some(entry) = entries
                .iter_mut()
                .find(|entry| entry.stick_id == stick.stick_id)
            {
                entry.retired_at = stick.retired_at;
                entry.archived_at = stick.archived_at;
                entry.delete_after = stick.delete_after;
                entry.sessions = stick.sessions;
            } else {
                entries.push(stick);
            }
        }
        // The order an organizer reads them in: by contest, then machine number.
        entries.sort_by(|a, b| {
            (&a.contest, a.machine_number, a.stick_id.as_str()).cmp(&(
                &b.contest,
                b.machine_number,
                b.stick_id.as_str(),
            ))
        });
        Ok(entries)
    }

    /// A write changed what the organization's sticks show: the next read of the list and of each
    /// stick's page is computed afresh. Organizer-visible writes call this; stick events and
    /// heartbeats do not, they show after the TTL.
    pub(crate) fn views_changed(&self, organization: &str) {
        self.stick_list.invalidate(organization);
        self.stick_page.invalidate(organization);
    }

    /// `sticks`, served from the cache for a few seconds. The view does not depend on who asks
    /// (every role that may read it reads all of it), so only the organization is in the key.
    pub fn sticks_cached(&self, organization: &str) -> Result<Arc<Vec<StickView>>, StoreError> {
        self.stick_list.get(organization, None, &self.clock, || {
            self.sticks(organization)
        })
    }

    /// [`Hub::sticks_cached`] for readers that must not wait: a list aged past the TTL is served
    /// at once while a thread refreshes it (one at a time, the cache sees to that).
    pub fn sticks_cached_ahead(
        self: &Arc<Self>,
        organization: &str,
    ) -> Result<Arc<Vec<StickView>>, StoreError> {
        let Some(old) = self.stick_list.stale(organization, None, (self.clock)()) else {
            return self.sticks_cached(organization);
        };
        let (hub, organization) = (Arc::clone(self), organization.to_owned());
        std::thread::spawn(move || {
            if let Err(error) = hub.sticks_cached(&organization) {
                tracing::warn!(%error, "the stick list could not be refreshed");
            }
        });
        Ok(old)
    }

    /// `submissions_of`, served from the cache for a few seconds.
    pub fn submissions_cached(
        &self,
        organization: &str,
        stick: &str,
    ) -> Result<Arc<Option<SubmissionsView>>, StoreError> {
        // An id that is no stick's is no key: the entries are for sticks, not for what a reader types.
        if StickId::parse(stick).is_err() {
            return Ok(Arc::new(None));
        }
        self.stick_page
            .get(organization, Some(stick), &self.clock, || {
                self.submissions_of(organization, stick)
            })
    }

    /// The email of each user who made a stick's enrolment code. Reads nothing when no stick has a
    /// creator, so the list read keeps its fixed cost.
    fn creator_names(
        &self,
        organization: &str,
        entries: &[Stick],
    ) -> Result<HashMap<String, String>, StoreError> {
        let wanted: HashSet<&String> = entries
            .iter()
            .filter_map(|e| e.created_by_user_id.as_ref())
            .collect();
        let mut names = HashMap::new();
        if wanted.is_empty() {
            return Ok(names);
        }
        for member in self.store.members_of(organization)? {
            names.insert(member.user_id, member.email);
        }
        // Someone who has left the organization is still the creator.
        for id in wanted {
            if !names.contains_key(id)
                && let Some(user) = self.store.user(id)?
            {
                names.insert(id.clone(), user.email);
            }
        }
        Ok(names)
    }

    /// Every stick of the organization, with its last heartbeat when it has sent one.
    #[allow(clippy::too_many_lines)] // One view per stick, field by field.
    pub fn sticks(&self, organization: &str) -> Result<Vec<StickView>, StoreError> {
        let now = (self.clock)();
        let entries = self.stick_entries(organization)?;
        let hardware = self.store.hardware(organization)?;
        let expected = self.store.expected_configs(organization)?;
        let sites = self.allowed_sites(organization)?;
        let (kept, mut views) = (KeptJudge::for_hub(self, organization)?, Vec::new());
        let contests = self.contests(organization)?;
        let roster = self.roster(organization, &entries, &contests, now)?;
        let roster_flags = self.stick_roster_flags(organization, &roster, &kept)?;
        let offline = self.offline_by_stick(organization)?;
        let creators = self.creator_names(organization, &entries)?;
        let pauses = self.all_pauses(organization)?;
        // One read of each kind for the whole organization, not one per stick.
        let heartbeats = self.store.last_heartbeats(organization)?;
        // Needs `/stored_us/?` in the container's index (ck-infra); without it the query scans the
        // organization's partition at each list read.
        let news = self
            .sticks_with_new_events(organization)
            .inspect_err(|error| tracing::warn!(%error, "the new events could not be asked for"))
            .ok();
        let spans = self.store.boot_spans_of_sticks(
            organization,
            now - Duration::seconds(TWO_PLACES_WINDOW_SECONDS),
        )?;
        let all_holes = self
            .store
            .holes_of_sticks(organization)
            .unwrap_or_else(|error| {
                tracing::warn!("the holes of the sticks could not be read: {error}");
                HashMap::new()
            });
        let mut readiness_windows = HashMap::new();
        for entry in &entries {
            let seen = heartbeats.get(&entry.stick_id).cloned();
            let boot = seen.as_ref().map(|s| s.heartbeat.boot_id.clone());
            let reported = seen.as_ref().map(|s| s.heartbeat.config_sha256.clone());
            let trust = seen.as_ref().and_then(|s| s.heartbeat.config_trust);
            let wrote = expected
                .iter()
                .find(|(id, _)| *id == entry.stick_id)
                .map(|(_, sha256)| sha256.as_str());
            let marked = marked_of(&contests, &entry.contest);
            let summary = self.stick_summary(
                organization,
                &entry.stick_id,
                news.as_ref(),
                boot.as_deref(),
                &marked,
                &kept,
                now,
            )?;
            let (network_alerts, bluetooth_alerts) =
                self.alerts_of(organization, &entry.stick_id, &summary.alert_events)?;
            let allowed_sites = sites.effective(&entry.contest, entry.stick_id.as_str());
            // Counts that cannot be read leave the counts out, not the whole list.
            let refused = self
                .refused_last_hour(organization, &entry.stick_id)
                .unwrap_or_else(|error| {
                    tracing::warn!("the refusal counts could not be read: {error}");
                    RefusalCounts::default()
                });
            let offline_spans = offline
                .get(&entry.stick_id)
                .map(|spans| {
                    let approved = crate::pause::spans_of(&pauses, &entry.stick_id);
                    spans
                        .iter()
                        .map(|span| OfflineView::of(span, &approved))
                        .collect()
                })
                .unwrap_or_default();
            let sites_state = seen
                .as_ref()
                .map(|s| sites_state(&allowed_sites, s.heartbeat.allowed_sites_sha256.as_deref()));
            let firewall = firewall_view(
                sites.firewall(&entry.contest, entry.stick_id.as_str()),
                seen.as_ref().map(|s| &s.heartbeat),
            );
            let queue_full_since = seen
                .as_ref()
                .and_then(|s| s.heartbeat.queue.as_ref()?.full_since)
                .map(ck_protocol::Timestamp::as_offset_date_time);
            let clock_offset_ms = seen.as_ref().and_then(|s| s.heartbeat.clock_offset_ms);
            let battery = seen.as_ref().and_then(|s| s.heartbeat.battery);
            let device_status = crate::device_inventory::DeviceStatus::new(
                seen.as_ref(),
                summary.latest_devices.as_ref(),
                summary.device_reports,
                now,
            );
            let mut window_flags = self.window_flags_of(
                organization,
                entry,
                &contests,
                &summary,
                all_holes.get(&entry.stick_id).map_or(&[], Vec::as_slice),
                (
                    queue_full_since,
                    roster_flags
                        .get(entry.stick_id.as_str())
                        .map_or(&[], Vec::as_slice),
                    &crate::pause::spans_of(&pauses, &entry.stick_id),
                ),
                now,
            );
            window_flags.extend(device_status.flags.iter().cloned());
            if entry.sessions.cloned_at.is_some() {
                window_flags.push(flags::Flag {
                    kind: "cloned",
                    text: "Two copies used the stick's signing secret.".to_owned(),
                });
            }
            let venue_network = seen.as_ref().and_then(|seen| seen.network);
            let assigned = crate::roster::contest_of(entry, &contests);
            let window_matches = if let Some(contest) = assigned {
                let window = if let Some(window) = readiness_windows.get(&contest.name) {
                    *window
                } else {
                    let window = self
                        .effective_contest_window(organization, contest)?
                        .map(|(window, _)| window);
                    readiness_windows.insert(contest.name.clone(), window);
                    window
                };
                window
                    .zip(
                        seen.as_ref()
                            .and_then(|s| s.heartbeat.contest_window_sha256.as_deref()),
                    )
                    .map(|(window, hash)| {
                        hash.eq_ignore_ascii_case(&ck_protocol::contest_window_sha256(
                            window.start.into(),
                            window.end.into(),
                        ))
                    })
            } else {
                None
            };
            let last = seen.map(|s| LastHeartbeat {
                received_at: s.received_at,
                seconds_ago: (now - s.received_at).whole_seconds().max(0),
                boot_id: s.heartbeat.boot_id.clone(),
                seq: s.heartbeat.seq,
                uptime_s: s.heartbeat.uptime_s,
                hostname: s.heartbeat.hostname.clone(),
                image_version: s.heartbeat.image_version.clone(),
                screen_unlock: s.heartbeat.screen_unlock,
                screenshot: s.heartbeat.screenshot,
                recording_control: s.heartbeat.recording_control,
                recording_mode: s.heartbeat.recording.mode.as_str(),
                recorder: recorder_text(s.heartbeat.recording.state).to_owned(),
                identity_required: s.heartbeat.identity_required,
                heartbeats: s.count,
                connectivity: s.heartbeat.connectivity.clone(),
                queue: s.heartbeat.queue.clone(),
                clock_offset_ms: s.heartbeat.clock_offset_ms,
                battery: s.heartbeat.battery,
                capabilities: s.heartbeat.capabilities.clone(),
            });
            let mut view = StickView {
                stick_id: entry.stick_id.to_string(),
                team: entry.team.clone(),
                site: entry.site.clone(),
                contest: entry.contest.clone(),
                machine_number: entry.machine_number,
                created_by: entry
                    .created_by_user_id
                    .as_ref()
                    .and_then(|id| creators.get(id).cloned()),
                activated: entry.activated(),
                online: entry.activated()
                    && entry.retired_at.is_none()
                    && entry.archived_at.is_none()
                    && last
                        .as_ref()
                        .is_some_and(|l| l.seconds_ago <= ONLINE_WINDOW_SECONDS),
                retired_at: entry.retired_at,
                archived_at: entry.archived_at,
                delete_after: entry.delete_after,
                hardware: hardware
                    .iter()
                    .find(|row| row.current_stick_id.as_ref() == Some(&entry.stick_id))
                    .map(|row| HardwareView {
                        id: row.fingerprint.chars().take(8).collect(),
                        serial_hint: row.serial_hint.clone(),
                        write_count: row.write_count,
                        rewritten: row.write_count > 1,
                        last_written_at: row.last_written_at,
                    }),
                last,
                allowed_sites,
                sites_state,
                readiness: None,
                venue_network,
                bound_handle: crate::roster::current_handle(&roster, &entry.stick_id, now),
                firewall,
                events: summary.events,
                last_event_at: summary.last_event_at,
                current_user: summary.current_user,
                reported_team: summary.reported_team,
                reported_person: summary.reported_person,
                last_message_at: summary.last_message_at,
                network_requests: summary.network_requests,
                blocked_requests: summary.blocked_requests,
                submissions: summary.submissions,
                last_submission: summary.last_submission,
                submission_problems: summary.submission_problems,
                network_alerts,
                cloned_at: entry.sessions.cloned_at,
                bluetooth_alerts,
                protection: summary.protection,
                self_test: summary.self_test,
                device_status,
                fallback: summary.fallback.into_iter().take(fallback::SHOWN).collect(),
                accounts: summary.accounts,
                account_switched: summary.account_switched,
                network_flag: summary.network_flag,
                notes: summary.notes,
                refused_last_hour: refused,
                offline_spans,
                paused_until: pauses
                    .iter()
                    .find(|p| p.stick_id == entry.stick_id && p.covers(now))
                    .map(ApprovedPause::end),
                warnings: {
                    let mut found = summary.warnings;
                    // An approved reboot is for the jury report, not for the warnings.
                    found.extend(
                        window_flags
                            .into_iter()
                            .filter(|flag| flag.kind != flags::APPROVED_REBOOT)
                            .map(|flag| flag.text),
                    );
                    found.extend(clock_warning(clock_offset_ms));
                    found.extend(battery_warning(battery));
                    found.extend(refusal_warning(&refused));
                    found.extend(
                        spans
                            .get(&entry.stick_id)
                            .and_then(|s| two_places_warning(s)),
                    );
                    found.extend(config_warning(wrote, reported.as_deref()));
                    found.extend(trust_warning(trust));
                    found
                },
            };
            view.readiness = assigned.map(|contest| {
                crate::readiness::Readiness::assess(
                    &contest.name,
                    venue_network,
                    &view,
                    window_matches,
                )
            });
            views.push(view);
        }
        self.took_in(organization, news.as_ref());
        Ok(views)
    }

    /// The flags of the stick's contest window (W1 1.7). Not part of the cached summary: the window
    /// and the queue change without a new event.
    #[allow(clippy::too_many_arguments)] // The reads of one stick, each from its batch.
    fn window_flags_of(
        &self,
        organization: &str,
        stick: &Stick,
        contests: &[Contest],
        summary: &StickEventSummary,
        holes: &[Hole],
        (queue_full_since, roster, approved): (
            Option<OffsetDateTime>,
            &[flags::Flag],
            &[(OffsetDateTime, OffsetDateTime)],
        ),
        now: OffsetDateTime,
    ) -> Vec<flags::Flag> {
        // `known_round_of`, never `round_of`: this runs on every list and must not call the judge.
        let windows =
            crate::silence::windows_of(stick, contests, |kind, id| self.known_round_of(kind, id))
                .collect::<Vec<_>>();
        // The one running now, else the latest that ended.
        let window = windows
            .iter()
            .find(|(start, end)| *start <= now && now < *end)
            .or_else(|| {
                windows
                    .iter()
                    .filter(|(start, _)| *start <= now)
                    .max_by_key(|(_, end)| *end)
            })
            .copied();
        // Always: a hole the stick gave up on is flagged with or without a window.
        let network_changed = window.is_some_and(|(start, end)| {
            self.network_changed_cached(organization, &stick.stick_id, (start, end), now)
        });
        flags::window_flags(&flags::Input {
            window,
            network_changed,
            boots: &summary.boots,
            holes,
            queue_full_since,
            fallback: &summary.fallback,
            roster,
            approved,
        })
    }

    /// A new receipt can change the answer either way (a late one lands between others): drop the
    /// stick's cached answers, and bump the generation so a read already under way is not kept.
    fn forget_network_checks(&self, organization: &str, stick: &StickId, new_receipt: bool) {
        if !new_receipt {
            return;
        }
        let mut cache = self.network_moves.locked();
        self.network_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        cache.retain(|(org, cached, _, _), _| org != organization || cached != stick);
    }

    /// `heartbeat_network_changed`, kept for a minute while the window runs and for good once it
    /// ended. shortcut: a receipt that arrives late (queued) for an ended window is not seen until
    /// a restart; upgrade to a folded flag if that matters.
    pub(crate) fn network_changed_cached(
        &self,
        organization: &str,
        stick: &StickId,
        (start, end): (OffsetDateTime, OffsetDateTime),
        now: OffsetDateTime,
    ) -> bool {
        let key = (
            organization.to_owned(),
            stick.clone(),
            i64::try_from(start.unix_timestamp_nanos() / 1000).unwrap_or(0),
            i64::try_from(end.unix_timestamp_nanos() / 1000).unwrap_or(0),
        );
        // Final only once read after the window ended: a read taken while it ran misses its last heartbeats.
        let settled = end + Duration::minutes(5);
        if let Some((read_at, moved)) = self.network_moves.locked().get(&key)
            && (*read_at >= settled || now - *read_at < Duration::minutes(1))
        {
            return *moved;
        }
        let generation = self
            .network_generation
            .load(std::sync::atomic::Ordering::SeqCst);
        let moved = match self
            .store
            .heartbeat_network_changed(organization, stick, start, end)
        {
            Ok(moved) => moved,
            Err(error) => {
                tracing::warn!(%error, "the heartbeat network history could not be read");
                return false;
            }
        };
        let mut cache = self.network_moves.locked();
        // A receipt landed while this read ran: the answer may be stale, so do not keep it.
        if self
            .network_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            != generation
        {
            return moved;
        }
        if cache.len() >= MAX_STICK_SUMMARY_ENTRIES {
            cache.clear();
        }
        cache.insert(key, (now, moved));
        moved
    }

    fn stick_roster_flags(
        &self,
        organization: &str,
        roster: &[crate::roster::StickRoster],
        kept: &KeptJudge<'_>,
    ) -> Result<HashMap<String, Vec<flags::Flag>>, StoreError> {
        let mut by_stick: HashMap<String, Vec<flags::Flag>> = HashMap::new();
        if roster.is_empty() {
            return Ok(by_stick);
        }
        let events = self.store.submission_events(organization)?;
        let mut rounds = roster
            .iter()
            .map(|entry| (entry.round.judge, entry.round.round_id))
            .collect::<Vec<_>>();
        rounds.sort_by_key(|(kind, id)| (kind.key(), *id));
        rounds.dedup();
        for (kind, id) in rounds {
            let current: Vec<_> = roster
                .iter()
                .filter(|entry| entry.round.judge == kind && entry.round.round_id == id)
                .collect();
            let read_failed = std::cell::Cell::new(false);
            let judged = kept.rows(kind, id, &read_failed).unwrap_or_default();
            if read_failed.get() {
                // An unreadable judge must not look like "nothing to flag" (fail open on an anti-cheat signal).
                for entry in &current {
                    by_stick
                        .entry(entry.stick.as_str().to_owned())
                        .or_default()
                        .push(flags::Flag {
                            kind: "judge_unread",
                            text: "The judge could not be read, so handle checks for this round are missing."
                                .to_owned(),
                        });
                }
                continue;
            }
            let events: Vec<_> = events
                .iter()
                .filter(|event| event.judge == kind && event.contest_id == id && event.accepted)
                .cloned()
                .collect();
            for entry in self.roster_flags(organization, &current, &judged, &events)? {
                by_stick
                    .entry(entry.stick_id)
                    .or_default()
                    .extend(entry.flags);
            }
        }
        Ok(by_stick)
    }

    /// The stick's kept state, made the first time. The map is bounded like the summaries.
    fn kept_state(&self, key: &(String, StickId)) -> Arc<Mutex<StickEvents>> {
        let mut states = self.stick_events.locked();
        if !states.contains_key(key) && states.len() >= MAX_STICK_SUMMARY_ENTRIES {
            for (_, state) in states.drain() {
                self.release(&mut state.locked());
            }
        }
        Arc::clone(states.entry(key.clone()).or_default())
    }

    /// Forgets what the list kept of the sticks `gone` picks, after their events were deleted.
    fn forget_kept(&self, gone: impl Fn(&(String, StickId)) -> bool) {
        let mut states = self.stick_events.locked();
        let keys: Vec<_> = states.keys().filter(|key| gone(key)).cloned().collect();
        for key in keys {
            if let Some(state) = states.remove(&key) {
                self.release(&mut state.locked());
            }
        }
    }

    /// Takes the stick's saved history, if there is one of this version that fits. Anything else
    /// (nothing saved, another version, the store failing) leaves the state as it was: the events are
    /// read in full.
    fn restore_fold(&self, organization: &str, stick: &StickId, state: &mut StickEvents) -> bool {
        let text = match self.store.stick_fold(organization, stick) {
            Ok(Some(text)) => text,
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!("a saved stick history cannot be read: {error}");
                return false;
            }
        };
        let Some((history, seen)) = StickHistory::from_fold(&text) else {
            return false;
        };
        if state.gone
            || seen.newest_stored.is_none()
            || !self.take_room(history.bytes(), history.bytes())
        {
            return false;
        }
        state.history = Some(history);
        state.seen = Some(seen);
        state.saved = Some(std::time::Instant::now());
        true
    }

    /// Saves the history of the sticks that changed since their last save, a few at a time. The
    /// state stays locked while it is written: a deletion then cannot be followed by a save of the
    /// events it removed.
    ///
    /// # Errors
    /// [`StoreError`] when the store refuses a save; the stick is tried again at the next sweep.
    pub fn save_folds(&self) -> Result<(), StoreError> {
        let handles: Vec<_> = self
            .stick_events
            .locked()
            .iter()
            .map(|(key, state)| (key.clone(), Arc::clone(state)))
            .collect();
        let mut saves = 0;
        for ((organization, stick), handle) in handles {
            let mut state = handle.locked();
            let due = state.dirty
                && !state.gone
                && state.saved.is_none_or(|at| at.elapsed() >= FOLD_EVERY);
            let (true, Some(history), Some(seen)) = (due, &state.history, &state.seen) else {
                continue;
            };
            // Too large to save: it is rebuilt from the events, as before.
            if let Some(text) = history.to_fold(seen) {
                self.store.put_stick_fold(&organization, &stick, &text)?;
                saves += 1;
            }
            state.dirty = false;
            state.saved = Some(std::time::Instant::now());
            if saves == FOLDS_PER_SWEEP {
                break;
            }
        }
        Ok(())
    }

    fn release(&self, state: &mut StickEvents) {
        state.gone = true;
        state.seen = None;
        if let Some(history) = state.history.take() {
            self.free_room(history.bytes());
        }
    }

    /// Takes `more` bytes of the budget for a stick that would then hold `stick_bytes`, if both fit.
    fn take_room(&self, more: usize, stick_bytes: usize) -> bool {
        let mut used = self.kept_bytes.locked();
        let fits = stick_bytes <= MAX_KEPT_STICK_BYTES && *used + more <= self.kept_budget;
        if fits {
            *used += more;
        }
        fits
    }

    fn free_room(&self, bytes: usize) {
        let mut used = self.kept_bytes.locked();
        *used = used.saturating_sub(bytes);
    }

    /// Reads all events of the stick and keeps them if they fit. Returns them when they do not.
    fn read_all(
        &self,
        organization: &str,
        stick: &StickId,
        state: &mut StickEvents,
    ) -> Result<Option<StickHistory>, StoreError> {
        let batch = self.store.events_since(organization, stick, None)?;
        state.seen = Some(SeenEvents::of(&batch, self.stored_overlap_us));
        if let Some(old) = state.history.take() {
            self.free_room(old.bytes());
        }
        let mut history = StickHistory::default();
        history.add(batch);
        if !state.gone && self.take_room(history.bytes(), history.bytes()) {
            state.history = Some(history);
            Ok(None)
        } else {
            Ok(Some(history))
        }
    }

    /// Folds the events stored after `after` into the kept ones; a repeat of a kept event is
    /// skipped. Returns the events when they no longer fit, for this read only.
    fn read_since(
        &self,
        organization: &str,
        stick: &StickId,
        state: &mut StickEvents,
        after: i64,
    ) -> Result<Option<StickHistory>, StoreError> {
        let Some(history) = state.history.as_mut() else {
            return self.read_all(organization, stick, state);
        };
        let batch = self.store.events_since(organization, stick, Some(after))?;
        let before = history.bytes();
        let added = history.add(batch);
        let seen = state.seen.get_or_insert_default();
        seen.absorb(
            added.into_iter(),
            history.len(),
            history.last_marker(),
            self.stored_overlap_us,
        );
        // A newer page load of a contest drops the older one it replaces: the history can shrink.
        let after = history.bytes();
        if after <= before {
            self.free_room(before - after);
            return Ok(None);
        }
        if self.take_room(after - before, after) {
            return Ok(None);
        }
        self.free_room(before);
        Ok(state.history.take())
    }

    /// What the list shows of a stick's events. An unchanged stick reads nothing; a changed one reads
    /// its new events when its events are kept, else all of them (as before they were kept).
    #[allow(clippy::too_many_arguments)] // The reads of one stick, each from its batch.
    fn stick_summary(
        &self,
        organization: &str,
        stick: &StickId,
        news: Option<&NewSince>,
        boot: Option<&str>,
        marked: &[(JudgeKind, u64)],
        kept: &KeptJudge<'_>,
        now: OffsetDateTime,
    ) -> Result<StickEventSummary, StoreError> {
        let map_key = (organization.to_owned(), stick.clone());
        let handle = self.kept_state(&map_key);
        let mut state = handle.locked();
        // Without the organization's answer (`None`, logged) a stick seen before keeps what it has:
        // reading every stick in full then would add load just when the store is struggling.
        let restored = state.seen.is_none() && self.restore_fold(organization, stick, &mut state);
        let read = match (&state.seen, news) {
            // The organization's mark is 0 after a start and would read everything: read from the save.
            (Some(seen), _) if restored => seen
                .newest_stored
                .map_or(Read::All, |at| Read::Since(at - self.stored_overlap_us)),
            (Some(seen), Some(news)) => seen.read_for(news.after, news.by_stick.get(stick)),
            (Some(_), None) => Read::Nothing,
            (None, _) => Read::All,
        };
        state.dirty |= !matches!(read, Read::Nothing);
        let mut loaded = match read {
            Read::Nothing => None,
            // Only kept events can take in the new ones; a stick not kept reads all, as before.
            Read::Since(after) if state.history.is_some() => {
                let read = self.read_since(organization, stick, &mut state, after);
                if read.is_err() && restored {
                    // Its cursor would skip the events between the save and the mark.
                    self.release(&mut state);
                    state.gone = false;
                }
                read?
            }
            Read::Since(_) | Read::All => self.read_all(organization, stick, &mut state)?,
        };
        let key_of = |seen: Option<&SeenEvents>| StickSummaryKey {
            org_id: organization.to_owned(),
            stick_id: stick.clone(),
            event_len: seen.map_or(0, |seen| seen.len),
            last_event_marker: seen.and_then(|seen| seen.last.clone()),
            judge_revision: kept.revision,
            boot_id: boot.map(str::to_owned),
            marked: marked.to_vec(),
        };
        let mut cache_key = key_of(state.seen.as_ref());
        if let Some((stored_key, summary)) = self.stick_summaries.locked().get(&map_key)
            && stored_key == &cache_key
            && summary.next_grace_at.is_none_or(|deadline| now <= deadline)
        {
            return Ok(summary.clone());
        }
        if loaded.is_none() && state.history.is_none() {
            // Not kept and nothing read yet: the summary needs the events. Something may have come
            // since the organization's query, so the key is taken from this read.
            loaded = self.read_all(organization, stick, &mut state)?;
            cache_key = key_of(state.seen.as_ref());
        }
        let none = Hashes::new();
        let (events, network, hashes, totals): (&[StoredEvent], _, _, _) =
            match loaded.as_ref().or(state.history.as_ref()) {
                Some(history) => (
                    &history.events,
                    history.network.counts(),
                    &history.hashes,
                    history.totals(),
                ),
                None => (&[], (0, 0), &none, Totals::of(&[])),
            };
        let (submission_problems, next_grace_at, read_failed) =
            kept.problems_with_grace(events, now);
        let summary = summarise(
            events,
            &totals,
            boot,
            marked,
            network,
            (submission_problems, next_grace_at),
            hashes,
        );
        // The scans over the kept events run again at each change; a network event is kept only
        // while a summary reads it for itself (see `StickHistory::add`), so they stay short.
        drop(state);
        #[cfg(test)]
        self.summary_recomputes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if !read_failed {
            let mut cache = self.stick_summaries.locked();
            if !cache.contains_key(&map_key) && cache.len() >= MAX_STICK_SUMMARY_ENTRIES {
                cache.clear();
            }
            cache.insert(map_key, (cache_key, summary.clone()));
        }
        Ok(summary)
    }

    /// The sticks with events stored since a little before the newest this query found last time,
    /// bounded by the new events. The mark comes from this answer ([`Hub::took_in`]), not from the
    /// per-stick reads after it: a slow list read would otherwise move it past an event stored
    /// meanwhile.
    fn sticks_with_new_events(&self, organization: &str) -> Result<NewSince, StoreError> {
        let after = self
            .event_marks
            .locked()
            .get(organization)
            .map_or(0, |mark| mark - self.stored_overlap_us);
        let by_stick = self.store.sticks_with_events_since(organization, after)?;
        Ok(NewSince { after, by_stick })
    }

    /// Moves the organization's mark to the newest time `news` found, once every stick has taken
    /// that answer in: a list read that failed part way leaves it, so the next one asks again.
    fn took_in(&self, organization: &str, news: Option<&NewSince>) {
        let newest = news.and_then(|news| news.by_stick.values().map(|news| news.newest).max());
        if let Some(newest) = newest {
            let mut marks = self.event_marks.locked();
            let mark = marks.entry(organization.to_owned()).or_insert(newest);
            *mark = (*mark).max(newest);
        }
    }

    /// One line per message in the log file: what happened and to which stick, never the secret,
    /// the signature or the body. `accepted` and `conflict` are the words for those two outcomes.
    fn record(
        &self,
        result: &Result<u64, Rejection>,
        accepted: &'static str,
        conflict: &'static str,
        stick: Option<&str>,
    ) {
        let (outcome, seq) = match result {
            Ok(seq) => (accepted, Some(*seq)),
            Err(Rejection::BadRequest(why)) => (*why, None),
            Err(Rejection::Unauthorized) => ("unknown stick or bad signature", None),
            Err(Rejection::Conflict(_)) => (conflict, None),
            Err(Rejection::TooManyRequests) => ("too many messages from this stick", None),
            Err(Rejection::Unavailable) => ("the store failed", None),
        };
        // An accepted message is one line per message per stick (~7/s at 50 sticks): debug.
        if result.is_ok() {
            tracing::debug!(outcome, stick, seq, "heartbeat");
        } else {
            tracing::info!(outcome, stick, seq, "heartbeat");
        }
        let Some(log) = &self.log else { return };
        let line = json!({
            "at": (self.clock)(),
            "outcome": outcome,
            "stick": stick,
            "seq": seq,
        });
        if let Ok(mut file) = log.lock() {
            let _ = writeln!(file, "{line}");
        }
    }
}

fn recorder_text(state: RecorderState) -> &'static str {
    match state {
        RecorderState::Off => "off",
        RecorderState::Waiting => "waiting",
        RecorderState::Recording => "recording",
        RecorderState::LowDisk => "low disk",
    }
}

/// Refuses what a store cannot keep (limits kept from the PostgreSQL store this replaced), so the stick is told once instead of retrying for ever:
/// a sequence above `i64::MAX`, or text with a NUL character.
fn storable(body: &[u8], seq: u64) -> Result<(), Rejection> {
    if i64::try_from(seq).is_err() || body.windows(6).any(|w| w == b"\\u0000") {
        return Err(Rejection::BadRequest("a value cannot be stored"));
    }
    Ok(())
}

/// Everything the list shows of a stick's events, from the events in the store's order.
fn summarise(
    stored: &[StoredEvent],
    totals: &Totals<'_>,
    boot: Option<&str>,
    marked: &[(JudgeKind, u64)],
    (network_requests, blocked_requests): (usize, usize),
    (submission_problems, next_grace_at): (usize, Option<OffsetDateTime>),
    hashes: &Hashes,
) -> StickEventSummary {
    let review = account_watch::review(stored, marked);
    let no_sightings = HashMap::new();
    let fallback_windows =
        fallback::windows_with(stored, boot, totals.first_seen.unwrap_or(&no_sightings));
    // Without a heartbeat the logins are those of the newest event's boot, kept or not.
    let users_boot = boot.or(totals.last_boot);
    let mut found_warnings = warnings(stored, users_boot, hashes);
    // Only while it is open on this boot: a past window is history, not something to act on.
    found_warnings.extend(fallback::open_warning(&fallback_windows));
    found_warnings.extend(problem_warning(submission_problems));
    found_warnings.extend(review.warnings);
    StickEventSummary {
        events: totals.events,
        last_event_at: totals.last_event_at,
        current_user: users_of_boot(stored, users_boot).pop(),
        reported_team: reported_team(stored),
        reported_person: reported_person(stored),
        last_message_at: last_message_at(stored),
        network_requests,
        blocked_requests,
        submissions: stored.iter().filter(|s| taken(s)).count(),
        last_submission: last_submission(stored),
        submission_problems,
        alert_events: stored
            .iter()
            .filter(|s| s.event.kind == EventKind::NetworkAlert)
            .cloned()
            .collect(),
        protection: boot_report::of_boot(stored, boot),
        self_test: self_test::latest(stored, boot),
        latest_devices: crate::device_inventory::latest(stored.iter(), boot)
            .map(|latest| latest.reading()),
        device_reports: stored
            .iter()
            .filter(|s| s.event.kind == EventKind::Devices)
            .count(),
        fallback: fallback_windows,
        boots: totals.first_seen.map_or_else(
            || flags::boot_starts(stored),
            |heard| flags::boot_starts_with(stored, heard),
        ),
        accounts: review.accounts,
        account_switched: review.switched,
        network_flag: review.network_flag,
        notes: outage_note(stored)
            .into_iter()
            .chain(late_note(stored))
            .collect(),
        warnings: found_warnings,
        next_grace_at,
    }
}

/// The user names of the logins in `boot` (the boot of the last heartbeat, or of the last event
/// when there is no heartbeat), in order of login and without repeats of the same name in a row.
fn users_of_boot(stored: &[StoredEvent], boot: Option<&str>) -> Vec<String> {
    let Some(boot) = boot.or_else(|| stored.last().map(|s| s.event.boot_id.as_str())) else {
        return Vec::new();
    };
    let mut users: Vec<String> = Vec::new();
    // In the order the stick made them: a re-sent or queued event arrives after newer ones.
    let mut of_boot: Vec<_> = stored.iter().filter(|s| s.event.boot_id == boot).collect();
    of_boot.sort_by_key(|s| s.event.seq);
    for item in of_boot {
        if item.event.kind != EventKind::Login {
            continue;
        }
        if let Some(name) = item.event.payload.get("username").and_then(|v| v.as_str())
            && users.last().map(String::as_str) != Some(name)
        {
            users.push(name.to_owned());
        }
    }
    users
}

/// Whether the payload of an event has the shape the protocol fixes. Kinds the stick reports
/// loosely (logins, submissions, network) are not checked here.
fn payload_is_valid(event: &Event) -> bool {
    let payload = event.payload.clone();
    match event.kind {
        EventKind::Message => {
            serde_json::from_value::<StickMessage>(payload).is_ok_and(|m| m.is_valid())
        }
        EventKind::Team => {
            person_of(&payload).is_ok()
                && serde_json::from_value::<TeamName>(payload).is_ok_and(|t| t.is_valid())
        }
        EventKind::Name => {
            serde_json::from_value::<ck_protocol::PersonName>(payload).is_ok_and(|n| n.is_valid())
        }
        EventKind::NetworkAlert => serde_json::from_value::<ck_protocol::NetworkAlert>(payload)
            .is_ok_and(|a| !a.what.is_empty() && a.what.chars().count() <= 80),
        EventKind::Boot => {
            serde_json::from_value::<ck_protocol::BootReport>(payload).is_ok_and(|b| b.is_valid())
        }
        EventKind::SelfTest => serde_json::from_value::<ck_protocol::SelfTestReport>(payload)
            .is_ok_and(|t| t.is_valid()),
        EventKind::Fallback => serde_json::from_value::<ck_protocol::FallbackReport>(payload)
            .is_ok_and(|f| f.is_valid()),
        EventKind::QueueGap => {
            serde_json::from_value::<ck_protocol::QueueGap>(payload).is_ok_and(|g| g.is_valid())
        }
        EventKind::Pause => {
            serde_json::from_value::<ck_protocol::PauseReport>(payload).is_ok_and(|p| p.is_valid())
        }
        EventKind::Evidence => {
            serde_json::from_value::<ck_protocol::EvidenceRef>(payload).is_ok_and(|e| e.is_valid())
        }
        EventKind::Devices => serde_json::from_value::<ck_protocol::DeviceReport>(payload)
            .is_ok_and(|report| {
                // Refuse unknown fields to keep raw serials and other untyped data out of storage.
                report.is_valid()
                    && serde_json::to_value(report).is_ok_and(|typed| typed == event.payload)
            }),
        _ => true,
    }
}

/// The longest team or person name, as the protocol's team rule has it.
const MAX_PERSON_LENGTH: usize = 64;

/// The `person` a team event may carry next to `team`. It is not in the protocol type yet, so it
/// is read from the payload: absent or empty is no name, and one with a control character or past
/// the length is refused, so nothing the stick sends is shown unchecked.
fn person_of(payload: &serde_json::Value) -> Result<Option<String>, ()> {
    match payload.get("person") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(name)) => {
            let name = name.trim();
            if name.chars().count() > MAX_PERSON_LENGTH || name.chars().any(char::is_control) {
                Err(())
            } else {
                Ok((!name.is_empty()).then(|| name.to_owned()))
            }
        }
        Some(_) => Err(()),
    }
}

/// The contestant's name the stick last sent with its team name. One that fails the check is never shown.
pub(crate) fn reported_person(stored: &[StoredEvent]) -> Option<String> {
    let named = stored
        .iter()
        .rev()
        .filter(|s| s.event.kind == EventKind::Name)
        .find_map(|s| {
            let name: ck_protocol::PersonName =
                serde_json::from_value(s.event.payload.clone()).ok()?;
            name.is_valid().then_some(name.name)
        });
    named.or_else(|| {
        stored
            .iter()
            .rev()
            .filter(|s| s.event.kind == EventKind::Team)
            .find_map(|s| person_of(&s.event.payload).ok().flatten())
    })
}

/// The team name the stick last sent. A name that fails the protocol's check is never shown.
fn reported_team(stored: &[StoredEvent]) -> Option<String> {
    stored
        .iter()
        .rev()
        .filter(|s| s.event.kind == EventKind::Team)
        .find_map(|s| {
            let name: TeamName = serde_json::from_value(s.event.payload.clone()).ok()?;
            name.is_valid().then_some(name.team)
        })
}

/// When the stick last sent a message that passes the protocol's check. A replayed message keeps
/// the time it was received, so the latest time is taken, not the last one stored.
fn last_message_at(stored: &[StoredEvent]) -> Option<OffsetDateTime> {
    stored
        .iter()
        .filter(|s| {
            s.event.kind == EventKind::Message
                && serde_json::from_value::<StickMessage>(s.event.payload.clone())
                    .is_ok_and(|m| m.is_valid())
        })
        .map(|s| s.received_at)
        .max()
}

/// A submission the judge took. One the stick saw refused, for example while the site asked for a
/// check first, is not one; an event without the field counts as taken.
fn taken(item: &StoredEvent) -> bool {
    item.event.kind == EventKind::Submission
        && item.event.payload.get("accepted") != Some(&serde_json::Value::Bool(false))
}

fn last_submission(stored: &[StoredEvent]) -> Option<SubmissionView> {
    let item = stored.iter().rev().find(|s| taken(s))?;
    // A text, or a number as text; anything else is left out.
    let text = |key: &str| match item.event.payload.get(key)? {
        serde_json::Value::String(value) => Some(value.chars().take(64).collect()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        _ => None,
    };
    Some(SubmissionView {
        received_at: item.received_at,
        problem: text("problem"),
        language: text("language"),
        submission_id: text("submission_id"),
    })
}

/// Why an organizer should look at this stick.
/// A warning when the stick says it refused a settings file. It went on with its earlier settings,
/// or with the image's own defaults, so what it does now is not what the file says.
/// What the watcher kept of the judge, read once per contest while a list is built, so the list of
/// sticks never asks the judge and does not read the store again for each stick.
struct KeptJudge<'a> {
    store: &'a dyn Store,
    organization: &'a str,
    /// Without a live judge the details page compares nothing, so the list counts nothing either.
    live: Vec<JudgeKind>,
    /// Revision snapshot captured before any shared rows are memoized in `rows`.
    revision: u64,
    rows: RefCell<HashMap<(JudgeKind, u64), Vec<JudgeSubmission>>>,
}

impl<'a> KeptJudge<'a> {
    fn for_hub(hub: &'a Hub, organization: &'a str) -> Result<Self, StoreError> {
        let revision = hub.store.judge_revision(organization)?;
        Ok(Self::new(
            &*hub.store,
            organization,
            JudgeKind::ALL
                .into_iter()
                .filter(|kind| hub.judges.contains_key(kind))
                .collect(),
            revision,
        ))
    }

    fn new(
        store: &'a dyn Store,
        organization: &'a str,
        live: Vec<JudgeKind>,
        revision: u64,
    ) -> Self {
        Self {
            store,
            organization,
            live,
            revision,
            rows: RefCell::default(),
        }
    }

    fn rows(
        &self,
        kind: JudgeKind,
        contest: u64,
        read_failed: &std::cell::Cell<bool>,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        let mut known = self.rows.borrow_mut();
        if let Some(rows) = known.get(&(kind, contest)) {
            return Ok(rows.clone());
        }
        let rows = match self
            .store
            .judge_submissions(self.organization, kind.key(), contest)
        {
            Ok(rows) => rows,
            Err(error) => {
                read_failed.set(true);
                return Err(CodeforcesError::Request(error.to_string()));
            }
        };
        // No watcher for this contest: nothing is known, so nothing is flagged.
        if rows.is_empty() {
            return Err(CodeforcesError::Request(
                submissions::NOTHING_KEPT.to_owned(),
            ));
        }
        known.insert((kind, contest), rows.clone());
        Ok(rows)
    }

    /// How many submissions of a stick disagree with what the watcher kept of the judges, the
    /// earliest grace deadline after which an unmatched accepted submit could flip to missing, and
    /// whether any judge-row read from the store failed.
    fn problems_with_grace(
        &self,
        stored: &[StoredEvent],
        now: OffsetDateTime,
    ) -> (usize, Option<OffsetDateTime>, bool) {
        let mut problems = 0;
        let mut next_grace_at: Option<OffsetDateTime> = None;
        let read_failed = std::cell::Cell::new(false);
        for kind in &self.live {
            let (_, grace, disagreements) = submissions::view_with_grace(
                *kind,
                stored,
                Some(&|contest, _| self.rows(*kind, contest, &read_failed)),
                now,
                &Evidence::new(),
            );
            problems += disagreements;
            if let Some(deadline) = grace {
                next_grace_at = Some(next_grace_at.map_or(deadline, |d| d.min(deadline)));
            }
        }
        (problems, next_grace_at, read_failed.get())
    }
}

/// What a history is asked for: whose, in which organization, and what counts as the stick's own.
struct HistoryOf<'a> {
    organization: &'a str,
    accounts: &'a [account_watch::AccountView],
    marked: &'a [(JudgeKind, u64)],
    /// What the stick reported as submitted, on every judge.
    events: Vec<SubmitEvent>,
    evidence: &'a Evidence,
    now: OffsetDateTime,
}

fn names(accounts: &[&account_watch::AccountView]) -> String {
    accounts
        .iter()
        .map(|a| a.handle.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every round of the organization's contests that is on this judge.
fn rounds_of(contests: &[Contest], kind: JudgeKind) -> Vec<u64> {
    contests
        .iter()
        .flat_map(|contest| &contest.rounds)
        .filter(|round| round.judge == kind)
        .map(|round| round.round_id)
        .collect()
}

/// The (judge, round) pairs of the contest a stick belongs to.
pub(crate) fn marked_of(contests: &[Contest], name: &str) -> Vec<(JudgeKind, u64)> {
    contests
        .iter()
        .filter(|contest| contest.name == name)
        .flat_map(|contest| contest.rounds.iter().map(|r| (r.judge, r.round_id)))
        .collect()
}

fn problem_warning(problems: usize) -> Option<String> {
    (problems > 0).then(|| format!("{problems} submission(s) do not agree with the judge."))
}

fn trust_warning(trust: Option<ck_protocol::ConfigTrust>) -> Option<String> {
    use ck_protocol::ConfigTrust::{Missing, Rejected, Unchecked, Verified};
    let text = match trust? {
        Verified | Unchecked => return None,
        Rejected => {
            "Settings refused: this stick refused a settings file that the Hub did not sign (edited, unsigned or created for another stick) and kept its previous settings."
        }
        Missing => {
            "Settings missing: this stick found no settings file at its last boot and went on with the settings it applied before."
        }
        // A value a newer stick sends: said, because a check that cannot be read is not a pass.
        _ => {
            "Settings unchecked by the Hub: this stick reports a settings check this Hub does not know. Update the Hub."
        }
    };
    Some(text.to_owned())
}

/// A warning when the stick reports another settings file than the one Forge wrote. Nothing is said
/// for a stick Forge did not tell the Hub about, or one that has not sent a heartbeat yet.
fn config_warning(wrote: Option<&str>, reported: Option<&str>) -> Option<String> {
    let (wrote, reported) = (wrote?, reported?);
    if reported.eq_ignore_ascii_case(wrote) {
        return None;
    }
    let what = if reported.is_empty() {
        "reports no settings file"
    } else {
        "reports settings other than the ones Forge wrote"
    };
    Some(format!(
        "Settings changed: this stick {what}. The file was edited, or the stick was written by another tool."
    ))
}

/// How long after the last heartbeat of a boot the Hub still counts it as live when it looks for a
/// second machine using the same stick credential.
const TWO_PLACES_WINDOW_SECONDS: i64 = 300;

/// A stick is on one machine at a time: a reboot ends the old boot before the new one starts. Two
/// boots that were both heard from, with their first-to-last times overlapping, mean the credential
/// is in use on two machines (a cloned disk or a copied secret).
fn two_places_warning(spans: &[BootSpan]) -> Option<String> {
    let overlapping = spans.iter().enumerate().any(|(index, a)| {
        spans[index + 1..]
            .iter()
            .any(|b| a.first_seen < b.last_seen && b.first_seen < a.last_seen)
    });
    overlapping.then(|| {
        "Possible copy: two machines are sending heartbeats as this stick at the same time. Its credential is in use in two places."
            .to_owned()
    })
}

fn warnings(stored: &[StoredEvent], boot: Option<&str>, hashes: &Hashes) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut distinct: Vec<String> = users_of_boot(stored, boot);
    distinct.sort();
    distinct.dedup();
    if distinct.len() > 1 {
        found.push(format!(
            "{} different users logged in during one boot: {}",
            distinct.len(),
            distinct.join(", ")
        ));
    }
    found.extend(chain_warnings(stored, hashes));
    found
}

/// A stick clock this far from the Hub's (either way) is worth a warning: it dates the stick's
/// reports wrongly. Shown once the stick reports the offset (it needs the Hub's `hub_time`).
const CLOCK_WARN_MS: u64 = 120_000;

pub(crate) fn clock_warning(offset_ms: Option<i64>) -> Option<String> {
    // `unsigned_abs`: the number comes from the stick, so it may be any i64.
    let off = offset_ms?.unsigned_abs();
    (off > CLOCK_WARN_MS).then(|| {
        format!(
            "The stick's clock is {} {} the Hub's.",
            time_span(off / 1000),
            if offset_ms.is_some_and(i64::is_negative) {
                "behind"
            } else {
                "ahead of"
            }
        )
    })
}

/// A laptop below this percent and not charging will stop soon, and a stick that stops loses the
/// contest's record.
const BATTERY_LOW_PERCENT: u8 = 20;

pub(crate) fn battery_warning(battery: Option<ck_protocol::Battery>) -> Option<String> {
    let battery = battery?;
    (battery.percent < BATTERY_LOW_PERCENT && !battery.charging)
        .then(|| format!("Battery {}%", battery.percent))
}

fn time_span(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{} h {} min", seconds / 3600, seconds % 3600 / 60)
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

/// Whether `prev_hash` is the canonical hash of `previous`: the one kept when its payload was cut.
fn follows(prev_hash: &str, previous: &Event, hashes: &Hashes) -> bool {
    match hashes
        .get(&previous.boot_id)
        .and_then(|boot| boot.get(&previous.seq))
    {
        Some(kept) => kept.as_slice() == prev_hash.as_bytes(),
        None => prev_hash == ck_crypto::sha256_hex(&previous.canonical_bytes()),
    }
}

/// What is wrong with `event` when `previous` is the closest earlier event kept of its boot.
fn chain_problem(event: &Event, previous: Option<&Event>, hashes: &Hashes) -> Option<&'static str> {
    chain_problem_at(
        event,
        previous.map(|last| (last.seq, follows(&event.prev_hash, last, hashes))),
    )
}

/// [`chain_problem`] when the closest earlier event is known by its seq and whether `event` links to it.
fn chain_problem_at(event: &Event, previous: Option<(u64, bool)>) -> Option<&'static str> {
    match previous {
        Some((seq, _)) if event.seq > seq + 1 => Some("An event is missing before this one."),
        Some((_, false)) => Some("This event does not follow the previous one."),
        // The first event of a boot, or the first the Hub has seen after it restarted.
        None if event.seq == 1 && event.prev_hash == FIRST_PREV_HASH => None,
        None if event.seq == 1 => Some("The first event of a start-up refers to a previous event."),
        None => Some("the Hub has no earlier events of this boot"),
        Some(_) => None,
    }
}

/// The chain problems that are still there. The note kept with an event says what was true when it
/// arrived, and an event from the queue can fill a gap later, so every noted event is judged again
/// against what is kept now. An event out of order is always a noted one.
///
/// The closest earlier event of a boot may be one the history did not keep: `hashes` has every
/// event it took in, `stored` the rest when the events were not kept.
///
/// shortcut: hashes every noted event at each list; keep the outcome when long outages make the
/// list slow.
fn chain_warnings(stored: &[StoredEvent], hashes: &Hashes) -> Vec<String> {
    let mut found = Vec::new();
    if stored.iter().all(|item| item.integrity.is_none()) {
        return found;
    }
    let kept: BTreeMap<(&str, u64), &Event> = stored
        .iter()
        .map(|item| ((item.event.boot_id.as_str(), item.event.seq), &item.event))
        .collect();
    let (mut lost, mut first_gap) = (0, None);
    for item in stored.iter().filter(|item| item.integrity.is_some()) {
        let event = &item.event;
        let boot = event.boot_id.as_str();
        let of_events = kept
            .range((boot, 0)..(boot, event.seq))
            .next_back()
            .map(|(_, last)| (last.seq, follows(&event.prev_hash, last, hashes)));
        let of_hashes = hashes
            .get(boot)
            .and_then(|seqs| seqs.range(..event.seq).next_back())
            .map(|(seq, hash)| (*seq, hash.as_slice() == event.prev_hash.as_bytes()));
        // The same event in both: the kept hash wins (`max_by_key` takes the last of equals).
        let previous = of_events.into_iter().chain(of_hashes).max_by_key(|p| p.0);
        let gap = event.seq.saturating_sub(previous.map_or(0, |p| p.0) + 1);
        if gap > 0 {
            lost += gap;
            first_gap.get_or_insert((boot, event.seq));
        }
        // A gap after an earlier event is told once for the whole stick, below.
        if let Some(problem) = chain_problem_at(event, previous)
            && !(gap > 0 && previous.is_some())
        {
            found.push(format!("event {} of boot {boot}: {problem}", event.seq));
        }
    }
    if let Some((boot, seq)) = first_gap {
        // First, so a long list of other problems does not hide it.
        found.insert(
            0,
            format!(
                "Reports lost: {lost} report(s) from this stick are missing from the Hub, the first before event {seq} of boot {boot}."
            ),
        );
    }
    found
}

/// Says that the Hub was down, when reports of the stick waited in the queue.
fn outage_note(stored: &[StoredEvent]) -> Option<String> {
    let mut queued: Vec<OffsetDateTime> = stored
        .iter()
        .filter(|item| chain_integrity(item.integrity.as_deref()) == Some(QUEUED))
        .map(|item| item.received_at)
        .collect();
    queued.sort();
    // A quiet stretch separates two outages; the latest is the one said.
    let start = queued
        .windows(2)
        .rposition(|pair| pair[1] - pair[0] > Duration::minutes(10))
        .map_or(0, |at| at + 1);
    let queued = &queued[start..];
    let (first, last) = (queued.first()?, queued.last()?);
    Some(format!(
        "Keeper Hub was unavailable. {} reports from this stick, sent between {} and {} UTC, arrived afterwards.",
        queued.len(),
        minute_of(first),
        minute_of(last)
    ))
}

/// Says that reports waited on the stick itself, so an organizer knows the list may still be
/// filling. Those the proxy queued are told by [`outage_note`].
fn late_note(stored: &[StoredEvent]) -> Option<String> {
    let late: Vec<OffsetDateTime> = stored
        .iter()
        .filter(|item| chain_integrity(item.integrity.as_deref()) != Some(QUEUED))
        .filter(|item| item.received_at - item.event.sent_at.as_offset_date_time() > LATE_ARRIVAL)
        .map(|item| item.received_at)
        .collect();
    let last = late.iter().max()?;
    Some(format!(
        "{} reports from this stick arrived more than {} minutes after they were made, the latest at {} UTC. Either the stick could not deliver them in time or its clock is slow.",
        late.len(),
        LATE_ARRIVAL.whole_minutes(),
        minute_of(last)
    ))
}

fn minute_of(at: &OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!("{} {:02}:{:02}", at.date(), at.hour(), at.minute())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_low_battery_warns_only_while_not_charging() {
        let battery = |percent, charging| Some(ck_protocol::Battery { percent, charging });
        assert_eq!(
            battery_warning(battery(14, false)).as_deref(),
            Some("Battery 14%")
        );
        assert_eq!(
            battery_warning(battery(19, false)).as_deref(),
            Some("Battery 19%")
        );
        assert_eq!(battery_warning(battery(20, false)), None);
        assert_eq!(battery_warning(battery(5, true)), None);
        assert_eq!(battery_warning(None), None);
    }

    use super::*;
    use crate::kept_events::kept_event_bytes;
    use crate::store::KeptEvent;
    use std::cell::RefCell;

    struct CountingJudge(std::sync::atomic::AtomicUsize);

    impl Judge for CountingJudge {
        fn submissions_of(
            &self,
            _contest_id: u64,
            _handle: &str,
        ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Vec::new())
        }

        fn history_of(&self, _handle: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Vec::new())
        }
    }

    struct FlakyRounds(std::sync::atomic::AtomicBool);

    impl Judge for FlakyRounds {
        fn submissions_of(
            &self,
            _contest_id: u64,
            _handle: &str,
        ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
            Ok(Vec::new())
        }

        fn round_of(&self, _contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
            if self.0.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(CodeforcesError::Request("down".to_owned()));
            }
            Ok(RoundWindow::from_seconds(1_800_000_000, 3600))
        }
    }

    #[test]
    fn a_failed_judge_read_keeps_the_window_the_judge_already_gave() {
        use std::sync::atomic::Ordering;
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, _store, now, _org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let flaky = Arc::new(FlakyRounds(std::sync::atomic::AtomicBool::new(false)));
        let hub = hub.with_judge(flaky.clone());
        let known = hub.round_of(JudgeKind::Codeforces, 7);
        assert!(known.is_some());
        flaky.0.store(true, Ordering::Relaxed);
        *now.locked() = t0 + Duration::minutes(11);
        assert_eq!(hub.round_of(JudgeKind::Codeforces, 7), known);
        assert_eq!(hub.known_round_of(JudgeKind::Codeforces, 7), known);
    }

    fn append_test_event(
        store: &crate::cosmos_fixture::TestCosmos,
        org: &str,
        stick: &StickId,
        seq: u64,
        kind: EventKind,
        payload: serde_json::Value,
        now: OffsetDateTime,
    ) {
        store
            .append_event(
                org,
                Event {
                    stick_id: stick.clone(),
                    boot_id: "boot-1".to_owned(),
                    seq,
                    prev_hash: FIRST_PREV_HASH.to_owned(),
                    sent_at: now.into(),
                    kind,
                    payload,
                },
                now,
                None,
                false,
            )
            .expect("append");
    }

    type CountingHubSetup = (
        tempfile::TempDir,
        Hub,
        Arc<crate::cosmos_fixture::TestCosmos>,
        Arc<CountingJudge>,
        String,
    );

    fn setup_counting_hub(now: OffsetDateTime) -> Option<CountingHubSetup> {
        let store = Arc::new(crate::cosmos_fixture::TestCosmos::new()?);
        let dir = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(
            dir.path().join("registry.json"),
            r#"{"sticks":[{"stick_id":"stick-a","token":"tok","team":"A","site":"Lab",
               "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00"}]}"#,
        )
        .expect("registry");
        let registry = Registry::open(dir.path().join("registry.json")).expect("open");
        let judge = Arc::new(CountingJudge(std::sync::atomic::AtomicUsize::new(0)));
        let hub = Hub::new(registry, store.clone(), None, Box::new(move || now))
            .with_judge(judge.clone());
        let org = store
            .ensure_organization("default", "Default")
            .expect("org")
            .id;
        Some((dir, hub, store, judge, org))
    }

    #[test]
    fn submissions_view_caps_live_judge_calls_and_falls_back_to_kept_rows() {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, judge, org)) = setup_counting_hub(now) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        // 3 handles x 4 contests = 12 pairs, exceeding MAX_LIVE_JUDGE_CALLS (8).
        for (i, handle) in ["h1", "h2", "h3"].into_iter().enumerate() {
            append_test_event(
                &store,
                &org,
                &stick,
                u64::try_from(i + 1).expect("small"),
                EventKind::Login,
                json!({"platform": "codeforces", "username": handle}),
                now,
            );
        }
        for (i, contest) in [101_u64, 102, 103, 104].into_iter().enumerate() {
            append_test_event(
                &store,
                &org,
                &stick,
                u64::try_from(i + 4).expect("small"),
                EventKind::Submission,
                json!({"platform": "codeforces", "username": "h1",
                        "contest_id": contest, "problem": "A", "accepted": true}),
                now,
            );
        }
        // Seed kept rows for contest 101 so the budget-exhausted fallback returns them.
        store
            .add_judge_submissions(
                &org,
                "codeforces",
                &[JudgeSubmission {
                    submission_id: Some(999),
                    contest_id: 101,
                    handles: vec!["h1".to_owned()],
                    problem_index: "B".to_owned(),
                    submitted_at: now,
                }],
                now,
            )
            .expect("seed");

        let view = hub
            .submissions_of(&org, "stick-a")
            .expect("read")
            .expect("stick");
        assert_eq!(
            judge.0.load(std::sync::atomic::Ordering::Relaxed),
            MAX_LIVE_JUDGE_CALLS
        );
        assert!(
            view.judge.iter().any(|row| row.submission_id == Some(999)),
            "kept rows are still surfaced when live budget is exhausted"
        );
        assert!(
            view.history_note
                .as_deref()
                .is_some_and(|note| note.contains("could not read history")),
            "accounts skipped after budget exhaustion are reported in history_note"
        );
    }

    fn record_test_heartbeat(
        store: &crate::cosmos_fixture::TestCosmos,
        org: &str,
        stick: &StickId,
        boot_id: &str,
        seq: u64,
        at: OffsetDateTime,
    ) {
        store
            .record_heartbeat(
                org,
                Heartbeat {
                    stick_id: stick.clone(),
                    boot_id: boot_id.to_owned(),
                    seq,
                    sent_at: at.into(),
                    uptime_s: 5,
                    hostname: "pc".to_owned(),
                    image_version: "1".to_owned(),
                    config_sha256: "0".repeat(64),
                    team: "A".to_owned(),
                    site: "Lab".to_owned(),
                    recording: ck_protocol::RecorderStatus {
                        mode: ck_protocol::RecordingMode::Off,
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
                },
                at,
            )
            .expect("hb");
    }

    /// The page reads `last.battery` of the stick list; a stored heartbeat must keep it on the way.
    #[test]
    fn the_stick_list_carries_the_battery_of_the_last_heartbeat() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, _now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let heartbeat: Heartbeat = serde_json::from_value(json!({
            "stick_id": "stick-a", "boot_id": "boot-1", "seq": 1, "sent_at": "2027-01-15T08:00:00Z",
            "uptime_s": 5, "hostname": "pc", "image_version": "1", "config_sha256": "0".repeat(64),
            "team": "A", "site": "Lab", "recording": {"mode": "off", "state": "off"},
            "battery": {"percent": 73, "charging": true}
        }))
        .expect("heartbeat");
        store.record_heartbeat(&org, heartbeat, t0).expect("hb");
        let sticks = serde_json::to_value(hub.sticks(&org).expect("sticks")).expect("json");
        assert_eq!(
            sticks[0]["last"]["battery"],
            json!({"percent": 73, "charging": true})
        );
    }

    type CacheHubSetup = (
        tempfile::TempDir,
        Hub,
        Arc<crate::cosmos_fixture::TestCosmos>,
        Arc<Mutex<OffsetDateTime>>,
        String,
    );

    fn setup_cache_test_hub(t0: OffsetDateTime) -> Option<CacheHubSetup> {
        let store = Arc::new(crate::cosmos_fixture::TestCosmos::new()?);
        let now = Arc::new(Mutex::new(t0));
        let dir = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(
            dir.path().join("registry.json"),
            r#"{"sticks":[{"stick_id":"stick-a","token":"tok","team":"A","site":"Lab",
               "contest":"Spring","image":"x.img","created_at":"2026-11-10T15:22:00"}]}"#,
        )
        .expect("registry");
        let registry = Registry::open(dir.path().join("registry.json")).expect("open");
        let clock_now = Arc::clone(&now);
        let hub = Hub::new(
            registry,
            store.clone(),
            None,
            Box::new(move || *clock_now.locked()),
        )
        .with_judge(Arc::new(CountingJudge(
            std::sync::atomic::AtomicUsize::new(0),
        )));
        let org = store
            .ensure_organization("default", "Default")
            .expect("org")
            .id;
        Some((dir, hub, store, now, org))
    }

    /// The list must not scan a stick's heartbeat history at each poll: the network check of a
    /// window reads the store once, then is served from memory.
    #[test]
    fn the_list_reads_the_network_history_of_a_window_once() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, _now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        let window = (t0 - Duration::hours(1), t0 + Duration::hours(1));
        let calls = || store.hooks.store_calls.load(Ordering::Relaxed);
        let before = calls();
        for _ in 0..5 {
            hub.network_changed_cached(&org, &stick, window, t0);
        }
        assert_eq!(
            calls() - before,
            1,
            "a running window is read once a minute"
        );
        hub.network_changed_cached(&org, &stick, window, t0 + Duration::minutes(2));
        assert_eq!(calls() - before, 2);
        let later = window.1 + Duration::hours(1);
        hub.network_changed_cached(&org, &stick, window, later);
        hub.network_changed_cached(&org, &stick, window, later + Duration::days(1));
        assert_eq!(
            calls() - before,
            3,
            "an ended window is read once, then kept"
        );
    }

    #[test]
    fn stick_summary_cache_hits_on_unchanged_polls() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        append_test_event(
            &store,
            &org,
            &stick,
            1,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "ana"}),
            t0,
        );
        append_test_event(
            &store,
            &org,
            &stick,
            2,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                   "problem": "A", "accepted": true}),
            t0,
        );

        record_test_heartbeat(&store, &org, &stick, "boot-1", 1, t0);
        let first = hub.sticks(&org).expect("sticks");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 1);
        assert_eq!(hub.summary_recomputes.load(Ordering::Relaxed), 1);
        assert_eq!(first[0].events, 2);
        assert_eq!(first[0].current_user.as_deref(), Some("ana"));

        // Repeated 5s poll and same-boot heartbeat both hit the memoized summary.
        *now.locked() = t0 + Duration::seconds(5);
        record_test_heartbeat(&store, &org, &stick, "boot-1", 2, t0 + Duration::seconds(5));
        let second = hub.sticks(&org).expect("sticks");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 1);
        assert_eq!(hub.summary_recomputes.load(Ordering::Relaxed), 1);
        assert_eq!(second[0].events, 2);
        assert_eq!(second[0].current_user.as_deref(), Some("ana"));
    }

    /// A Hub started after a save takes the saved history and reads only the events since it; a save
    /// it cannot read is rebuilt from the events; deleting the events deletes the save.
    #[test]
    fn a_saved_history_spares_the_read_of_all_events_after_a_restart() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((dir, mut first, store, _now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        let started = |store: &Arc<crate::cosmos_fixture::TestCosmos>| {
            let registry = Registry::open(dir.path().join("registry.json")).expect("open");
            let mut hub = Hub::new(registry, store.clone(), None, Box::new(move || t0));
            hub.stored_overlap_us = 0;
            hub
        };
        first.stored_overlap_us = 0;
        let login = json!({"platform": "codeforces", "username": "ana"});
        append_test_event(&store, &org, &stick, 1, EventKind::Login, login, t0);
        let submission = json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                                "problem": "A", "accepted": true});
        append_test_event(
            &store,
            &org,
            &stick,
            2,
            EventKind::Submission,
            submission,
            t0,
        );
        assert_eq!(first.sticks(&org).expect("sticks")[0].events, 2);
        first.save_folds().expect("save");
        assert!(store.stick_fold(&org, &stick).expect("read").is_some());

        std::thread::sleep(std::time::Duration::from_millis(5));
        append_test_event(&store, &org, &stick, 3, EventKind::Boot, json!({}), t0);
        let docs = || store.hooks.event_docs.load(Ordering::Relaxed);
        let before = docs();
        let second = started(&store);
        let listed = second.sticks(&org).expect("sticks");
        assert_eq!(listed[0].events, 3);
        assert_eq!(listed[0].current_user.as_deref(), Some("ana"));
        assert_eq!(docs() - before, 1, "only the event since the save is read");

        store.put_stick_fold(&org, &stick, "{}").expect("put");
        let before = docs();
        assert_eq!(started(&store).sticks(&org).expect("sticks")[0].events, 3);
        assert_eq!(docs() - before, 3, "an unreadable save is rebuilt");

        second
            .forget_event_total(&org, &stick, true)
            .expect("forget");
        assert!(store.stick_fold(&org, &stick).expect("read").is_none());
    }

    #[test]
    fn a_list_aged_past_the_ttl_is_served_at_once_and_refreshed_on_a_thread() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, _store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let hub = Arc::new(hub.with_view_cache());
        let first = hub.sticks_cached_ahead(&org).expect("list");
        *now.locked() = t0 + Duration::seconds(6);
        let served = hub.sticks_cached_ahead(&org).expect("list");
        assert!(Arc::ptr_eq(&first, &served), "the old list, at once");
        // `held` never computes: it changes only once the thread stored a fresh list.
        for _ in 0..500 {
            if !hub
                .stick_list
                .held(&org)
                .is_some_and(|held| Arc::ptr_eq(&first, &held))
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the list was never refreshed");
    }

    /// One stick event per second and one list read per second for 20 s: with the invalidation an
    /// accepted event used to cause, every read recomputes the list; without it, one per TTL.
    #[test]
    fn steady_events_do_not_recompute_the_list_every_read() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let hub = hub.with_view_cache();
        let stick = StickId::parse("stick-a").expect("id");
        let run = |invalidate: bool, from: i64| {
            let (reads, summaries) = (
                store.hooks.event_reads.load(Ordering::Relaxed),
                hub.summary_recomputes.load(Ordering::Relaxed),
            );
            for n in 0..20i64 {
                let at = t0 + Duration::seconds(from + n);
                *now.locked() = at;
                append_test_event(
                    &store,
                    &org,
                    &stick,
                    (from + n + 1).cast_unsigned(),
                    EventKind::Login,
                    json!({"platform": "codeforces", "username": "ana"}),
                    at,
                );
                if invalidate {
                    hub.views_changed(&org); // what accepting an event used to do
                }
                hub.sticks_cached(&org).expect("list");
            }
            (
                store.hooks.event_reads.load(Ordering::Relaxed) - reads,
                hub.summary_recomputes.load(Ordering::Relaxed) - summaries,
            )
        };
        let before = run(true, 0);
        let after = run(false, 20);
        eprintln!(
            "20 events and reads: before {before:?}, after {after:?} (event reads, summaries)"
        );
        // Refreshes at t = 24, 29, 34, 39; each changed stick is read and summarised once.
        assert_eq!(before, (20, 20));
        assert_eq!(after, (4, 4));
    }

    #[test]
    fn stick_summary_cache_invalidates_on_events_judge_boot_and_grace() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        append_test_event(
            &store,
            &org,
            &stick,
            1,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "ana"}),
            t0,
        );
        append_test_event(
            &store,
            &org,
            &stick,
            2,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                   "problem": "A", "accepted": true}),
            t0,
        );
        store
            .add_judge_submissions(
                &org,
                "codeforces",
                &[JudgeSubmission {
                    submission_id: Some(500),
                    contest_id: 2285,
                    handles: vec!["ana".to_owned()],
                    problem_index: "A".to_owned(),
                    submitted_at: t0,
                }],
                t0,
            )
            .expect("seed");
        assert_eq!(hub.sticks(&org).expect("sticks")[0].submission_problems, 0);

        // 1. New event invalidates via event_len/last_event_marker.
        let t1 = t0 + Duration::seconds(10);
        *now.locked() = t1;
        append_test_event(
            &store,
            &org,
            &stick,
            3,
            EventKind::Team,
            json!({"team": "Team A"}),
            t1,
        );
        let after_event = hub.sticks(&org).expect("sticks");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 2);
        assert_eq!(after_event[0].reported_team.as_deref(), Some("Team A"));

        // 2. New judge submission invalidates via judge_revision.
        store
            .add_judge_submissions(
                &org,
                "codeforces",
                &[JudgeSubmission {
                    submission_id: Some(501),
                    contest_id: 2285,
                    handles: vec!["ana".to_owned()],
                    problem_index: "B".to_owned(),
                    submitted_at: t0 + Duration::seconds(200),
                }],
                t1,
            )
            .expect("seed");
        let after_judge = hub.sticks(&org).expect("sticks");
        // Recomputed from the kept events: nothing is read again.
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 2);
        assert_eq!(after_judge[0].submission_problems, 1);

        // 3. Reboot heartbeat invalidates via boot_id.
        record_test_heartbeat(&store, &org, &stick, "boot-2", 1, t1 + Duration::seconds(5));
        let after_boot = hub.sticks(&org).expect("sticks");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 2);
        assert_eq!(after_boot[0].current_user, None);

        // 4. Advancing past WINDOW + GRACE invalidates pending unconfirmed submit.
        append_test_event(
            &store,
            &org,
            &stick,
            4,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                   "problem": "C", "accepted": true}),
            t1 + Duration::seconds(10),
        );
        assert_eq!(hub.sticks(&org).expect("sticks")[0].submission_problems, 1);
        let reads_before_grace = store.hooks.event_reads.load(Ordering::Relaxed);
        *now.locked() = t1 + Duration::seconds(200);
        let after_grace = hub.sticks(&org).expect("sticks");
        assert_eq!(
            store.hooks.event_reads.load(Ordering::Relaxed),
            reads_before_grace
        );
        assert_eq!(after_grace[0].submission_problems, 2);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn stick_summary_snapshot_revision_prevents_stale_kept_rows() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let t_poll = t0 + Duration::seconds(200);
        let Some((_dir, hub, store, _now, org)) = setup_cache_test_hub(t_poll) else {
            return;
        };
        let stick_a = StickId::parse("stick-a").expect("id");
        let stick_b = StickId::parse("stick-b").expect("id");

        append_test_event(
            &store,
            &org,
            &stick_a,
            1,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "ana"}),
            t0,
        );
        append_test_event(
            &store,
            &org,
            &stick_a,
            2,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                   "problem": "A", "accepted": true}),
            t0,
        );
        append_test_event(
            &store,
            &org,
            &stick_b,
            1,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "bob"}),
            t0,
        );
        append_test_event(
            &store,
            &org,
            &stick_b,
            2,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "bob", "contest_id": 2285,
                   "problem": "B", "accepted": true}),
            t0,
        );
        store
            .add_judge_submissions(
                &org,
                "codeforces",
                &[JudgeSubmission {
                    submission_id: Some(500),
                    contest_id: 2285,
                    handles: vec!["ana".to_owned()],
                    problem_index: "A".to_owned(),
                    submitted_at: t0,
                }],
                t0,
            )
            .expect("seed ana");

        let rev0 = store.judge_revision(&org).expect("rev0");
        let kept = KeptJudge::for_hub(&hub, &org).expect("kept");
        assert_eq!(kept.revision, rev0);
        hub.stick_summary(
            &org,
            &stick_a,
            Some(&hub.sticks_with_new_events(&org).expect("changed")),
            None,
            &[],
            &kept,
            t_poll,
        )
        .expect("summary a");

        // Concurrent judge write happens after `kept` memoized contest 2285 for stick A.
        store
            .add_judge_submissions(
                &org,
                "codeforces",
                &[JudgeSubmission {
                    submission_id: Some(501),
                    contest_id: 2285,
                    handles: vec!["bob".to_owned()],
                    problem_index: "Z".to_owned(),
                    submitted_at: t_poll,
                }],
                t_poll,
            )
            .expect("seed bob");
        let rev1 = store.judge_revision(&org).expect("rev1");
        assert!(rev1 > rev0);

        // Using the snapshot `kept` (rev0) records stick B under `rev0`, never `rev1`.
        let b_snapshot = hub
            .stick_summary(
                &org,
                &stick_b,
                Some(&hub.sticks_with_new_events(&org).expect("changed")),
                None,
                &[],
                &kept,
                t_poll,
            )
            .expect("summary b snapshot");
        assert_eq!(b_snapshot.submission_problems, 0);
        let recomputes = hub.summary_recomputes.load(Ordering::Relaxed);

        // Next poll uses a fresh `KeptJudge` (`rev1`), misses the `rev0` cache, and sees the problem.
        let fresh_kept = KeptJudge::for_hub(&hub, &org).expect("fresh kept");
        assert_eq!(fresh_kept.revision, rev1);
        let b_updated = hub
            .stick_summary(
                &org,
                &stick_b,
                Some(&hub.sticks_with_new_events(&org).expect("changed")),
                None,
                &[],
                &fresh_kept,
                t_poll,
            )
            .expect("summary b updated");
        assert_eq!(
            hub.summary_recomputes.load(Ordering::Relaxed),
            recomputes + 1
        );
        assert_eq!(b_updated.submission_problems, 2);
    }

    #[test]
    fn only_the_newest_device_reports_are_read_in_receipt_order() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, _hub, store, _now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        let total = u64::from(crate::device_inventory::MAX_DEVICE_REPORTS) + 5;
        for seq in 1..=total {
            append_test_event(&store, &org, &stick, seq, EventKind::Devices, json!({}), t0);
        }
        let kept = store.device_events(&org, &stick).expect("events");
        assert_eq!(
            kept.len(),
            crate::device_inventory::MAX_DEVICE_REPORTS as usize
        );
        assert_eq!(kept.last().map(|item| item.event.seq), Some(total));
        assert!(
            kept.windows(2)
                .all(|pair| pair[0].event.seq < pair[1].event.seq)
        );
    }

    #[test]
    fn the_boot_report_survives_a_flood_of_change_reports() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, _hub, store, _now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");
        append_test_event(
            &store,
            &org,
            &stick,
            1,
            EventKind::Devices,
            json!({"trigger": "boot"}),
            t0,
        );
        for seq in 2..=u64::from(crate::device_inventory::MAX_DEVICE_REPORTS) + 5 {
            append_test_event(
                &store,
                &org,
                &stick,
                seq,
                EventKind::Devices,
                json!({"trigger": "change"}),
                t0,
            );
        }
        let kept = store.device_events(&org, &stick).expect("events");
        assert_eq!(kept.first().map(|item| item.event.seq), Some(1));
        assert!(
            kept.windows(2)
                .all(|pair| pair[0].event.seq < pair[1].event.seq)
        );
    }

    #[test]
    fn stick_summary_skips_cache_when_judge_store_read_fails() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let t_poll = t0 + Duration::seconds(200);
        let Some((_dir, hub, store, _now, org)) = setup_cache_test_hub(t_poll) else {
            return;
        };
        let stick = StickId::parse("stick-a").expect("id");

        append_test_event(
            &store,
            &org,
            &stick,
            1,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "ana"}),
            t0,
        );
        append_test_event(
            &store,
            &org,
            &stick,
            2,
            EventKind::Submission,
            json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                   "problem": "A", "accepted": true}),
            t0,
        );
        store
            .add_judge_submissions(
                &org,
                "codeforces",
                &[JudgeSubmission {
                    submission_id: Some(501),
                    contest_id: 2285,
                    handles: vec!["ana".to_owned()],
                    problem_index: "B".to_owned(),
                    submitted_at: t_poll,
                }],
                t_poll,
            )
            .expect("seed");

        store.hooks.fail_judge_reads.store(true, Ordering::Relaxed);
        let failed = hub.sticks(&org).expect("sticks with failed judge read");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 1);
        assert_eq!(hub.summary_recomputes.load(Ordering::Relaxed), 1);
        assert_eq!(failed[0].submission_problems, 0);

        // Next unchanged poll retries after recovery because the failed read was not cached.
        store.hooks.fail_judge_reads.store(false, Ordering::Relaxed);
        let recovered = hub.sticks(&org).expect("sticks after recovery");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 1);
        assert_eq!(hub.summary_recomputes.load(Ordering::Relaxed), 2);
        assert_eq!(recovered[0].submission_problems, 2);

        // Subsequent unchanged poll hits the cache populated by the successful read.
        let cached = hub.sticks(&org).expect("sticks cached");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), 1);
        assert_eq!(hub.summary_recomputes.load(Ordering::Relaxed), 2);
        assert_eq!(cached[0].submission_problems, 2);
    }

    /// The organiser's stick list reads the store a fixed number of times, whatever the number
    /// of sticks: the reads are per organization, not per stick.
    #[test]
    fn stick_list_reads_do_not_grow_with_the_sticks() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, _now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        let calls = || store.hooks.store_calls.load(Ordering::Relaxed);
        let measure = |label: &str| {
            let before = calls();
            hub.sticks(&org).expect("sticks");
            let used = calls() - before;
            eprintln!("store calls for sticks() with {label}: {used}");
            used
        };
        let added = |ids: std::ops::Range<u32>| {
            for n in ids {
                let id = StickId::parse(&format!("stick-{n}")).expect("id");
                store
                    .add_stick(
                        &org,
                        Stick {
                            stick_id: id.clone(),
                            token: Token::new(format!("token-of-stick-{n:03}-padded-out-long")),
                            sessions: crate::StickSessions::default(),
                            credential_scope: None,
                            retired_at: None,
                            archived_at: None,
                            delete_after: None,
                            deleted_at: None,
                            team: format!("T{n}"),
                            site: "Lab".to_owned(),
                            contest: "Spring".to_owned(),
                            machine_number: Some(n),
                            created_by_user_id: None,
                        },
                    )
                    .expect("add");
                record_test_heartbeat(&store, &org, &id, "boot-1", 1, t0);
                append_test_event(
                    &store,
                    &org,
                    &id,
                    1,
                    EventKind::Login,
                    json!({"platform": "codeforces", "username": format!("u{n}")}),
                    t0,
                );
            }
        };
        added(0..2);
        measure("2 sticks, cold");
        let two = measure("2 sticks, warm");
        added(2..10);
        let cold = measure("10 sticks, cold");
        let ten = measure("10 sticks, warm");
        assert_eq!(hub.sticks(&org).expect("sticks").len(), 11);
        assert_eq!(
            ten, two,
            "warm reads grew with the sticks (cold was {cold})"
        );
        assert_eq!(ten, 12, "warm reads of the list (cold was {cold})");
    }

    fn kept_event(
        seq: u64,
        kind: EventKind,
        payload: serde_json::Value,
        received_at: OffsetDateTime,
        integrity: Option<&str>,
        stored_us: i64,
    ) -> KeptEvent {
        let micros = i64::try_from(received_at.unix_timestamp_nanos() / 1000).expect("micros");
        KeptEvent {
            ord: format!("{micros:020}:ev:stick-a:b1:{seq:020}"),
            stored_us: Some(stored_us),
            event: StoredEvent {
                received_at,
                event: Event {
                    stick_id: StickId::parse("stick-a").expect("id"),
                    boot_id: "b1".to_owned(),
                    seq,
                    prev_hash: FIRST_PREV_HASH.to_owned(),
                    sent_at: received_at.into(),
                    kind,
                    payload,
                },
                integrity: integrity.map(str::to_owned),
                online_keyed: true,
            },
        }
    }

    /// What the list shows of a summary, for a comparison.
    fn shown(summary: &StickEventSummary) -> String {
        format!(
            "{} {:?} {:?} {:?} {:?} {} {} {} {:?} {} {:?} {:?} {:?} {:?} {}",
            summary.events,
            summary.last_event_at,
            summary.current_user,
            summary.reported_team,
            summary.last_message_at,
            summary.network_requests,
            summary.blocked_requests,
            summary.submissions,
            summary.last_submission.as_ref().map(|s| s.received_at),
            summary.alert_events.len(),
            summary.warnings,
            summary.notes,
            summary.next_grace_at,
            summary
                .boots
                .iter()
                .map(|boot| (&boot.boot_id, boot.first_seen))
                .collect::<Vec<_>>(),
            summary.device_reports,
        )
    }

    /// Events folded in several batches, with a queued one that is older than the newest kept, a gap
    /// that a later queued event fills, a login on the current boot and a repeated read of an event,
    /// give the summary of one full read of the same events.
    #[test]
    fn a_summary_of_events_read_in_batches_is_the_summary_of_a_full_read() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let at = |s: i64| t0 + Duration::seconds(s);
        let login = json!({"platform": "codeforces", "username": "ana"});
        let submit = json!({"platform": "codeforces", "contest_id": 2285, "problem": "A",
                            "accepted": true});
        let events = |from: u64, to: u64| -> Vec<KeptEvent> {
            let all = [
                (1, EventKind::Login, login.clone(), at(0), None),
                (2, EventKind::Submission, submit.clone(), at(10), None),
                // 3 is missing for now: 4 arrives after it, with the chain problem that says so.
                (
                    4,
                    EventKind::Team,
                    json!({"team": "Alpha"}),
                    at(20),
                    Some("gap"),
                ),
                (5, EventKind::Login, json!({"username": "bo"}), at(30), None),
                (
                    6,
                    EventKind::NetworkAlert,
                    json!({"what": "wifi"}),
                    at(40),
                    None,
                ),
                // The queued 3 was made at 15 but the Hub stored it last: older than the newest.
                (
                    3,
                    EventKind::Submission,
                    submit.clone(),
                    at(15),
                    Some(QUEUED),
                ),
                (7, EventKind::Submission, submit.clone(), at(50), None),
            ];
            all.into_iter()
                .enumerate()
                .filter(|(n, (seq, ..))| {
                    (from..=to).contains(seq) || (*seq == 3 && *n == 5 && to >= 6)
                })
                .map(|(n, (seq, kind, payload, received, integrity))| {
                    kept_event(
                        seq,
                        kind,
                        payload,
                        received,
                        integrity,
                        i64::try_from(n).expect("n"),
                    )
                })
                .collect()
        };
        let problems = (0, None);
        let summarise_of = |history: &StickHistory| {
            summarise(
                &history.events,
                &history.totals(),
                Some("b1"),
                &[],
                history.network.counts(),
                problems,
                &history.hashes,
            )
        };
        let mut batches = StickHistory::default();
        batches.add(events(1, 2));
        batches.add(events(4, 5));
        // The read after it overlaps: 5 comes again, 6 and the queued 3 are new.
        let mut third = events(5, 6);
        third.extend(events(7, 7));
        batches.add(third);
        let mut full = StickHistory::default();
        // One read, in the order the store gives: by `ord`.
        let mut every = events(1, 7);
        every.sort_by(|a, b| a.ord.cmp(&b.ord));
        full.add(every);
        assert_eq!(batches.ords(), full.ords());
        assert_eq!(batches.len(), 7);
        assert_eq!(shown(&summarise_of(&batches)), shown(&summarise_of(&full)));
        // It is not the empty summary: the pieces the test is about are in it.
        let summary = summarise_of(&batches);
        assert_eq!(summary.current_user.as_deref(), Some("bo"));
        assert_eq!(summary.alert_events.len(), 1);
        assert!(!summary.notes.is_empty(), "the queued event is told");
        assert!(!summary.warnings.is_empty(), "the gap is told");
    }

    /// A real chain: each event's `prev_hash` is the hash of the one before, as the stick sent it.
    /// The events after a network event are noted, so the chain check looks at them.
    #[allow(clippy::too_many_lines)] // One plan of events, read top to bottom.
    fn chained_events() -> Vec<KeptEvent> {
        let cf = |path: &str| json!({"host": "codeforces.com:443", "path": path, "method": "GET", "blocked": false});
        let other = json!({"host": "site.example.org", "path": "/contest/9", "method": "GET", "blocked": false});
        let blocked =
            json!({"host": "chat.example.net", "path": "/", "method": "GET", "blocked": true});
        let plan = vec![
            (1, EventKind::Boot, json!({}), None),
            (
                2,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "alice"}),
                None,
            ),
            (
                3,
                EventKind::Network,
                json!({"entries": [cf("/contest/77/problem/A"), other.clone(), blocked.clone()]}),
                None,
            ),
            (
                4,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "bob"}),
                Some(QUEUED),
            ),
            (
                5,
                EventKind::Network,
                json!({"entries": [other.clone(), blocked.clone()], "extra": "x".repeat(300)}),
                None,
            ),
            (
                6,
                EventKind::Submission,
                json!({"platform": "codeforces", "handle": "alice", "contest_id": 77, "accepted": true}),
                Some(QUEUED),
            ),
            (
                7,
                EventKind::Network,
                json!({"entries": [cf("/gym/105/problem/B"), cf("/contest/77/x"), cf("/profile/alice")]}),
                None,
            ),
            (
                8,
                EventKind::NetworkAlert,
                json!({"kind": "x"}),
                Some(QUEUED),
            ),
            // 9 and 10 are lost: 11 is checked for the gap, 12 for its link to network event 11.
            (
                11,
                EventKind::Network,
                json!({"entries": [cf("/contest/12")]}),
                Some(QUEUED),
            ),
            (12, EventKind::Message, json!({"text": "hi"}), Some(QUEUED)),
        ];
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let mut prev: Option<Event> = None;
        let mut out = Vec::new();
        for (seq, kind, payload, integrity) in plan {
            let mut kept = kept_event(
                seq,
                kind,
                payload,
                t0 + Duration::seconds(seq.cast_signed()),
                integrity,
                seq.cast_signed(),
            );
            if let Some(last) = &prev {
                kept.event.event.prev_hash = ck_crypto::sha256_hex(&last.canonical_bytes());
            }
            if seq == 12 {
                kept.event.event.prev_hash = "0".repeat(64); // a wrong link after network event 11
            }
            prev = Some(kept.event.event.clone());
            out.push(kept);
        }
        // A second boot that starts with network events: page loads of contest 77 again (the
        // newest is the one the submissions view reads), a late one, and a plain one last.
        let mut prev: Option<Event> = None;
        for seq in 1..=6_u64 {
            let payload = match seq {
                1 | 4 => json!({"entries": [cf("/contest/77/problem/C"), other.clone()]}),
                2 => json!({"entries": [cf("/contest/31/problem/A"), cf("/contest/77/status")]}),
                _ => json!({"entries": [other.clone(), blocked.clone()]}),
            };
            let received = t0 + Duration::seconds(100 + seq.cast_signed());
            let mut kept = kept_event(
                seq,
                EventKind::Network,
                payload,
                received,
                None,
                100 + seq.cast_signed(),
            );
            kept.ord = kept.ord.replace(":b1:", ":b2:");
            kept.event.event.boot_id = "b2".to_owned();
            if seq == 5 {
                kept.event.event.sent_at = (received - Duration::minutes(20)).into();
            }
            if let Some(last) = &prev {
                kept.event.event.prev_hash = ck_crypto::sha256_hex(&last.canonical_bytes());
            }
            prev = Some(kept.event.event.clone());
            out.push(kept);
        }
        // A third boot first heard of (a plain page load) before the second, whose fallback report
        // arrives after the second's: the windows keep the order the Hub heard of the boots in.
        let fallback = |at: OffsetDateTime| {
            json!({"state": "opened", "reason": "hub_and_judges_unreachable", "ssid": "Lab",
                   "at": at.format(&time::format_description::well_known::Rfc3339).expect("text")})
        };
        let b2_report = t0 + Duration::seconds(300);
        let mut kept = kept_event(
            7,
            EventKind::Fallback,
            fallback(b2_report),
            b2_report,
            None,
            300,
        );
        kept.ord = kept.ord.replace(":b1:", ":b2:");
        kept.event.event.boot_id = "b2".to_owned();
        kept.event.event.prev_hash = prev.as_ref().map_or_else(String::new, |last| {
            ck_crypto::sha256_hex(&last.canonical_bytes())
        });
        out.push(kept);
        let mut prev: Option<Event> = None;
        for (seq, kind, payload, received) in [
            (
                1,
                EventKind::Network,
                json!({"entries": [other.clone()]}),
                t0 + Duration::seconds(50),
            ),
            (
                2,
                EventKind::Fallback,
                fallback(t0 + Duration::seconds(51)),
                t0 + Duration::seconds(400),
            ),
            (
                3,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "carol"}),
                t0 + Duration::seconds(450),
            ),
        ] {
            let mut kept = kept_event(
                seq,
                kind,
                payload,
                received,
                None,
                received.unix_timestamp(),
            );
            kept.ord = kept.ord.replace(":b1:", ":b3:");
            kept.event.event.boot_id = "b3".to_owned();
            if let Some(last) = &prev {
                kept.event.event.prev_hash = ck_crypto::sha256_hex(&last.canonical_bytes());
            }
            prev = Some(kept.event.event.clone());
            out.push(kept);
        }
        // The newest event is a plain page load of a fourth boot: with no heartbeat, nobody is
        // signed in on it, though the newest kept event is carol's login.
        let last = t0 + Duration::seconds(600);
        let mut kept = kept_event(
            1,
            EventKind::Network,
            json!({"entries": [other]}),
            last,
            None,
            600,
        );
        kept.ord = kept.ord.replace(":b1:", ":b4:");
        kept.event.event.boot_id = "b4".to_owned();
        out.push(kept);
        out
    }

    /// A network event is kept slim, and everything read of the history is the same as over the full
    /// events, in any order the events arrive.
    #[test]
    #[allow(clippy::too_many_lines)] // One fixture read eight ways.
    fn slim_network_events_read_like_full_ones() {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000 + 100_000).expect("time");
        let all = chained_events();
        let mut full: Vec<KeptEvent> = all.clone();
        full.sort_by(|a, b| a.ord.cmp(&b.ord));
        let full: Vec<StoredEvent> = full.into_iter().map(|kept| kept.event).collect();
        let read = |events: &[StoredEvent],
                    totals: &Totals<'_>,
                    hashes: &Hashes,
                    tally: (usize, usize)| {
            let asked = RefCell::new(Vec::new());
            let ask = |contest, handle: &str| {
                asked.borrow_mut().push((contest, handle.to_owned()));
                Ok(Vec::new())
            };
            let views = submissions::view_with_grace(
                JudgeKind::Codeforces,
                events,
                Some(&ask),
                now,
                &Evidence::new(),
            );
            let summary = summarise(events, totals, Some("b1"), &[], tally, (0, None), hashes);
            // Without a heartbeat the summary reads the boot of the newest event.
            let unheard = summarise(events, totals, None, &[], tally, (0, None), hashes);
            (
                // Every field, with the kept events it lists.
                format!("{summary:?} {unheard:?}"),
                summary.warnings,
                format!("{views:?}"),
                asked.into_inner(),
                chain_warnings(events, hashes),
            )
        };
        let none = Hashes::new();
        let expected = read(&full, &Totals::of(&full), &none, network::counts(&full));
        assert!(
            expected.1.iter().any(|w| w.contains("does not follow")),
            "{:?}",
            expected.1
        );
        assert!(
            expected.1.iter().any(|w| w.contains("lost")),
            "{:?}",
            expected.1
        );
        assert!(!expected.3.is_empty(), "the contests are asked for");
        for seed in 0..8_usize {
            let mut order = all.clone();
            // A fixed shuffle per seed: a step through the events that is coprime with their count.
            let n = order.len();
            let step: usize = [1, 5, 11, 13, 17][seed % 5];
            assert!(
                (2..=step).all(|d| !step.is_multiple_of(d) || !n.is_multiple_of(d)),
                "step {step} shares a factor with {n}"
            );
            let shuffled: Vec<KeptEvent> = (0..n)
                .map(|i| order[(i * step + seed) % n].clone())
                .collect();
            order = shuffled;
            let mut history = StickHistory::default();
            for chunk in order.chunks(3) {
                history.add(chunk.to_vec());
            }
            assert_eq!(history.len(), full.len());
            // Only what a summary reads for itself is kept of the network events.
            let network_kept = history
                .events
                .iter()
                .filter(|item| item.event.kind == EventKind::Network)
                .map(|item| (item.event.boot_id.as_str(), item.event.seq))
                .collect::<Vec<_>>();
            assert_eq!(
                network_kept,
                [("b1", 7), ("b1", 11), ("b2", 2), ("b2", 4), ("b2", 5)],
                "seed {seed}"
            );
            let slim = history
                .events
                .iter()
                .filter(|item| item.event.kind == EventKind::Network)
                .all(|item| {
                    item.event.payload.is_null()
                        || item.event.payload["entries"]
                            .as_array()
                            .is_some_and(|entries| {
                                entries
                                    .iter()
                                    .all(|entry| entry.as_object().is_some_and(|o| o.len() == 2))
                            })
                            && item.event.payload.as_object().is_some_and(|o| o.len() == 1)
                });
            assert!(slim, "seed {seed}");
            let got = read(
                &history.events,
                &history.totals(),
                &history.hashes,
                history.network.counts(),
            );
            assert_eq!(got, expected, "seed {seed}");
            // The pages: the fold's network page and the activity read from its entries are those
            // of the full events.
            assert_eq!(history.network.view(), network::view(&full), "seed {seed}");
            assert_eq!(
                format!(
                    "{:?}",
                    account_watch::activity_of(
                        &history.events,
                        &history.network.view().entries,
                        &[]
                    )
                ),
                format!(
                    "{:?}",
                    account_watch::activity_of(&full, &network::view(&full).entries, &[])
                ),
                "seed {seed}"
            );
        }
    }

    /// A saved history, restored and given the later events, summarises like a history that read
    /// every event; a save of another version is not taken.
    #[test]
    fn a_restored_history_reads_like_a_full_one() {
        let all = chained_events();
        let (early, late) = all.split_at(all.len() / 2);
        let summary = |history: &StickHistory| {
            let tally = history.network.counts();
            let summary = summarise(
                &history.events,
                &history.totals(),
                Some("b1"),
                &[],
                tally,
                (0, None),
                &history.hashes,
            );
            format!(
                "{summary:?} {:?} {:?}",
                chain_warnings(&history.events, &history.hashes),
                history.last_marker()
            )
        };
        let mut saved = StickHistory::default();
        saved.add(early.to_vec());
        let seen = SeenEvents::of(early, STORED_OVERLAP_US);
        let text = saved.to_fold(&seen).expect("fits");
        let (mut restored, restored_seen) = StickHistory::from_fold(&text).expect("this version");
        assert_eq!(restored_seen, seen);
        assert_eq!(restored.bytes(), saved.bytes());
        restored.add(late.to_vec());
        let mut fresh = StickHistory::default();
        fresh.add(all.clone());
        assert_eq!(summary(&restored), summary(&fresh));
        assert_eq!(restored.ords(), fresh.ords());
        assert_eq!(restored.network.view(), fresh.network.view());
        // A repeat of an event the save holds is skipped.
        restored.add(early.to_vec());
        assert_eq!(summary(&restored), summary(&fresh));
        let other = text.replacen("\"version\":2", "\"version\":0", 1);
        assert_ne!(other, text);
        assert!(StickHistory::from_fold(&other).is_none());
        assert!(StickHistory::from_fold("{").is_none());
        assert!(
            StickHistory::default()
                .to_fold(&SeenEvents::default())
                .is_none()
        );
    }

    /// A page load of two contests replaces the older page loads of each: the history shrinks, which
    /// a list read must free from the budget rather than take.
    #[test]
    fn a_newer_page_load_can_shrink_the_history() {
        let page = |path: &str| json!({"host": "codeforces.com", "path": path});
        let load = |seq: u64, entries: Vec<serde_json::Value>| {
            kept_event(
                seq,
                EventKind::Network,
                json!({ "entries": entries }),
                OffsetDateTime::UNIX_EPOCH + Duration::seconds(seq.cast_signed()),
                None,
                seq.cast_signed(),
            )
        };
        let mut history = StickHistory::default();
        history.add(vec![
            load(
                1,
                (0..8)
                    .map(|i| page(&format!("/contest/77/problem/{i}")))
                    .collect(),
            ),
            load(
                2,
                (0..8)
                    .map(|i| page(&format!("/contest/31/problem/{i}")))
                    .collect(),
            ),
        ]);
        let before = history.bytes();
        history.add(vec![load(
            3,
            vec![page("/contest/77"), page("/contest/31")],
        )]);
        assert_eq!(history.events.len(), 1);
        assert!(history.bytes() < before, "{} !< {before}", history.bytes());
        assert_eq!(history.len(), 3);
    }

    /// The load shape of 50 sticks over 5 hours (1,800 network events of 20 entries each per stick)
    /// fits the budget that a full network event overflowed after about 200 events.
    #[test]
    fn five_hours_of_network_events_for_fifty_sticks_fit_the_budget() {
        let entry = |seq: u64, i: u64| {
            json!({
                "t": 1_800_000_000_u64 + seq * 10 + i, "method": "GET",
                "host": format!("site{}.example.org:443", i % 9),
                "path": format!("/problems/{}/{}", seq % 40, i), "status": 200,
                "result": "TCP_MISS/200", "bytes": 800 + i * 37, "ms": 20 + i * 3, "type": "text/html",
            })
        };
        let events = |from: u64, to: u64| -> Vec<KeptEvent> {
            (from..=to)
                .map(|seq| {
                    let entries: Vec<_> = (0..20).map(|i| entry(seq, i)).collect();
                    kept_event(
                        seq,
                        EventKind::Network,
                        json!({ "entries": entries }),
                        OffsetDateTime::UNIX_EPOCH + Duration::seconds(seq.cast_signed()),
                        None,
                        seq.cast_signed(),
                    )
                })
                .collect()
        };
        let full_bytes = kept_event_bytes(&events(1, 1)[0]);
        let mut history = StickHistory::default();
        history.add(events(1, 1800));
        let slim_bytes = history.bytes() / 1800;
        eprintln!("kept bytes per network event: {full_bytes} full, {slim_bytes} folded");
        // Plain page loads are only counted: none is kept, and the folded page (800 different
        // requests here, 500 kept) is held in the budget: 50 sticks fit.
        assert!(history.events.is_empty());
        assert!(50 * history.bytes() <= MAX_KEPT_BYTES);
        assert_eq!(history.network.counts().0, 1800 * 20);
    }

    /// A stick with 2000 stored events: its first list reads them all, and a list after one more
    /// event reads about that one, where it used to read all 2001 again.
    #[test]
    fn a_long_history_is_read_once_and_then_only_its_news() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, mut hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        // Nothing is appended while the list is read here, so a microsecond of overlap is enough; with
        // the default the events of the last minute (all of them, here) would be read again.
        hub.stored_overlap_us = 1;
        let stick = StickId::parse("stick-a").expect("id");
        for seq in 1..=2000u64 {
            append_test_event(
                &store,
                &org,
                &stick,
                seq,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "ana"}),
                t0 + Duration::seconds(i64::try_from(seq).expect("seq")),
            );
        }
        let docs = || store.hooks.event_docs.load(Ordering::Relaxed);
        let calls = || store.hooks.store_calls.load(Ordering::Relaxed);
        *now.locked() = t0 + Duration::seconds(3000);
        let (docs0, calls0) = (docs(), calls());
        assert_eq!(hub.sticks(&org).expect("first")[0].events, 2000);
        let first = (docs() - docs0, calls() - calls0);
        let (docs1, calls1) = (docs(), calls());
        let steady = hub.sticks(&org).expect("steady");
        let steady = (steady[0].events, docs() - docs1, calls() - calls1);
        append_test_event(
            &store,
            &org,
            &stick,
            2001,
            EventKind::Login,
            json!({"platform": "codeforces", "username": "bo"}),
            t0 + Duration::seconds(3001),
        );
        *now.locked() = t0 + Duration::seconds(3002);
        let (docs2, calls2) = (docs(), calls());
        let one_more = hub.sticks(&org).expect("one more");
        let after = (one_more[0].events, docs() - docs2, calls() - calls2);
        assert_eq!(one_more[0].current_user.as_deref(), Some("bo"));
        // What a full read of the stick gives (what each change used to cost).
        let before = store.events(&org, &stick).expect("events").len();
        eprintln!(
            "2000 events: first list {first:?} (docs, store calls); unchanged {steady:?}; \
             one more event {after:?}; the old way read {before} docs"
        );
        assert_eq!(first.0, 2000);
        assert_eq!(steady.1, 0);
        assert_eq!(after.0, 2001);
        assert!(after.1 <= 2, "{after:?}");
    }

    /// Adds sticks `ids` to the organization, each with a heartbeat and `events` logins.
    fn add_test_sticks(
        store: &crate::cosmos_fixture::TestCosmos,
        org: &str,
        ids: std::ops::Range<u32>,
        events: u64,
        t0: OffsetDateTime,
    ) {
        for n in ids {
            let id = StickId::parse(&format!("stick-{n}")).expect("id");
            store
                .add_stick(
                    org,
                    Stick {
                        stick_id: id.clone(),
                        token: Token::new(format!("token-of-stick-{n:03}-padded-out-long")),
                        sessions: crate::StickSessions::default(),
                        credential_scope: None,
                        retired_at: None,
                        archived_at: None,
                        delete_after: None,
                        deleted_at: None,
                        team: format!("T{n}"),
                        site: "Lab".to_owned(),
                        contest: "Spring".to_owned(),
                        machine_number: Some(n),
                        created_by_user_id: None,
                    },
                )
                .expect("add");
            record_test_heartbeat(store, org, &id, "boot-1", 1, t0);
            for seq in 1..=events {
                append_test_event(
                    store,
                    org,
                    &id,
                    seq,
                    EventKind::Login,
                    json!({"platform": "codeforces", "username": format!("u{n}")}),
                    t0,
                );
            }
        }
    }

    /// More sticks than the kept events' budget holds (the old limit was 64 sticks): an unchanged
    /// list reads no events, and a new event reads only its stick, once, kept or not.
    #[test]
    fn an_unchanged_stick_reads_nothing_with_more_sticks_than_fit() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, mut hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        hub.kept_budget = 40_000;
        add_test_sticks(&store, &org, 0..70, 3, t0);
        *now.locked() = t0 + Duration::seconds(5);
        let reads = || store.hooks.event_reads.load(Ordering::Relaxed);
        assert_eq!(hub.sticks(&org).expect("first").len(), 71);
        let kept_of = |n: u32| {
            let key = (
                org.clone(),
                StickId::parse(&format!("stick-{n}")).expect("id"),
            );
            hub.stick_events.locked()[&key].locked().history.is_some()
        };
        let kept: Vec<u32> = (0..70).filter(|n| kept_of(*n)).collect();
        assert!(!kept.is_empty() && kept.len() < 70, "kept {}", kept.len());
        assert!(*hub.kept_bytes.locked() <= hub.kept_budget);
        let not_kept = (0..70).find(|n| !kept_of(*n)).expect("a stick not kept");

        let before = reads();
        let unchanged = hub.sticks(&org).expect("unchanged");
        assert_eq!(reads(), before, "an unchanged list reads no events");
        assert_eq!(unchanged.len(), 71);

        for (n, label) in [(not_kept, "not kept"), (kept[0], "kept")] {
            let id = StickId::parse(&format!("stick-{n}")).expect("id");
            append_test_event(
                &store,
                &org,
                &id,
                4,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "late"}),
                t0 + Duration::seconds(1),
            );
            let before = reads();
            let list = hub.sticks(&org).expect("after one event");
            assert_eq!(reads(), before + 1, "one event on a stick {label}");
            let view = list
                .iter()
                .find(|view| view.stick_id == id.as_str())
                .expect("the stick");
            assert_eq!(view.events, 4, "{label}");
            assert_eq!(view.current_user.as_deref(), Some("late"), "{label}");
        }
    }

    /// When the query for new events fails, a stick the list has seen keeps what it has (no read),
    /// and a stick it has never seen is still read in full.
    #[test]
    fn a_failed_query_for_new_events_reads_only_sticks_never_seen() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        add_test_sticks(&store, &org, 0..3, 2, t0);
        *now.locked() = t0 + Duration::seconds(5);
        assert_eq!(hub.sticks(&org).expect("first").len(), 4);
        store.hooks.fail_new_events.store(true, Ordering::Relaxed);
        add_test_sticks(&store, &org, 3..4, 2, t0);
        let reads = store.hooks.event_reads.load(Ordering::Relaxed);
        let list = hub.sticks(&org).expect("the list without the query");
        assert_eq!(store.hooks.event_reads.load(Ordering::Relaxed), reads + 1);
        assert_eq!(list.len(), 5);
        assert!(
            list.iter()
                .filter(|view| view.stick_id != "stick-a")
                .all(|view| view.events == 2)
        );
    }

    /// A list read that fails part way does not move the organization's mark: an event stored
    /// before a newer one of another stick is still found by the next read.
    #[test]
    fn a_failed_list_read_leaves_the_mark() {
        use std::sync::atomic::Ordering;

        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, mut hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        // An overlap shorter than the time between the two appends below.
        hub.stored_overlap_us = 1;
        add_test_sticks(&store, &org, 0..2, 1, t0);
        *now.locked() = t0 + Duration::seconds(5);
        hub.sticks(&org).expect("first");
        for n in 0..2 {
            let id = StickId::parse(&format!("stick-{n}")).expect("id");
            append_test_event(
                &store,
                &org,
                &id,
                2,
                EventKind::Login,
                json!({"platform": "codeforces", "username": "next"}),
                t0 + Duration::seconds(1),
            );
        }
        store.hooks.fail_event_reads.store(true, Ordering::Relaxed);
        assert!(hub.sticks(&org).is_err());
        store.hooks.fail_event_reads.store(false, Ordering::Relaxed);
        let list = hub.sticks(&org).expect("after the failure");
        for n in 0..2 {
            let view = list
                .iter()
                .find(|view| view.stick_id == format!("stick-{n}"))
                .expect("the stick");
            assert_eq!(view.events, 2, "stick-{n}");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One story: events of every kind, then each panel.
    fn stick_page_panels_read_only_their_kinds_and_show_the_same() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let Some((_dir, hub, store, now, org)) = setup_cache_test_hub(t0) else {
            return;
        };
        *now.locked() = t0 + Duration::seconds(60);
        let stick = StickId::parse("stick-a").expect("id");
        let mixed = [
            (EventKind::Boot, json!({})),
            (
                EventKind::Login,
                json!({"platform": "codeforces", "username": "ana"}),
            ),
            (EventKind::Team, json!({"name": "Alpha"})),
            (
                EventKind::Network,
                json!({"entries": [{"host": "codeforces.com", "method": "GET", "bytes": 10, "blocked": false}]}),
            ),
            (EventKind::Message, json!({"text": "hello"})),
            (EventKind::Devices, json!({})),
            (EventKind::NetworkAlert, json!({"what": "odd"})),
            (
                EventKind::Submission,
                json!({"platform": "codeforces", "username": "ana", "contest_id": 1, "problem": "A", "verdict": "OK"}),
            ),
        ];
        for (seq, (kind, payload)) in mixed.into_iter().enumerate() {
            append_test_event(
                &store,
                &org,
                &stick,
                u64::try_from(seq).expect("seq") + 1,
                kind,
                payload,
                t0 + Duration::seconds(i64::try_from(seq).expect("seq")),
            );
        }
        // A second boot whose first event is a message and whose Boot event is delivered late.
        for (seq, kind, at) in [(1, EventKind::Message, 100), (0, EventKind::Boot, 221)] {
            let at = t0 + Duration::seconds(at);
            store
                .append_event(
                    &org,
                    Event {
                        stick_id: stick.clone(),
                        boot_id: "boot-2".to_owned(),
                        seq,
                        prev_hash: FIRST_PREV_HASH.to_owned(),
                        sent_at: at.into(),
                        kind,
                        payload: json!({"text": "late"}),
                    },
                    at,
                    None,
                    false,
                )
                .expect("append");
        }
        let all = store.events(&org, &stick).expect("all");
        assert_eq!(all.len(), 10);
        let heard = store.boot_first_seen(&org, &stick).expect("heard");
        assert_eq!(heard["boot-2"], t0 + Duration::seconds(100));
        // The list keeps the stick's events: the two pages below are built from them.
        hub.sticks(&org).expect("list");
        assert!(hub.with_kept(&org, &stick, |_| ()).expect("kept").is_some());
        let reads = store
            .hooks
            .event_reads
            .load(std::sync::atomic::Ordering::Relaxed);
        let kinds = [EventKind::Network, EventKind::Message];
        let part = store.events_of_kinds(&org, &stick, &kinds).expect("kinds");
        let want: Vec<_> = all
            .iter()
            .filter(|s| kinds.contains(&s.event.kind))
            .collect();
        assert_eq!(part.len(), 3);
        assert!(part.iter().zip(want).all(|(a, b)| a.event == b.event));

        let old_network = serde_json::to_string(&network::view(&all)).expect("json");
        let new_network = hub.network_of(&org, "stick-a").expect("net").expect("some");
        assert_eq!(
            serde_json::to_string(&new_network).expect("json"),
            old_network
        );

        let old = hub
            .submissions_from(
                &org,
                &stick,
                &all,
                &HashMap::new(),
                &network::view(&all).entries,
            )
            .expect("old");
        let new = hub
            .submissions_of(&org, "stick-a")
            .expect("new")
            .expect("some");
        assert_eq!(
            serde_json::to_string(&new).expect("json"),
            serde_json::to_string(&old).expect("json")
        );
        let thread = hub
            .thread_of_stick(&org, "stick-a")
            .expect("thread")
            .expect("some");
        assert_eq!(thread.iter().filter(|item| item.from == "stick").count(), 2);
        hub.recordings_of_stick(&org, "stick-a")
            .expect("recordings");
        // No panel read a stick's whole history: each of the two built from the kept events only
        // asked the store for what came since.
        assert_eq!(
            store
                .hooks
                .event_reads
                .load(std::sync::atomic::Ordering::Relaxed),
            reads + 2
        );
    }
}
