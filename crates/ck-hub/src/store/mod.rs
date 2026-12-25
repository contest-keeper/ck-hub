//! Where the Hub keeps what sticks report.
//!
//! The rules (what to accept, what is a warning) live in the Hub. A store only keeps and returns
//! data, so the rules are the ones the contract tests check on Cosmos DB.
//!
//! Events are append-only: a store never changes or deletes one.

use ck_protocol::{CommandAck, Event, EventKind, Heartbeat, StickId, Token};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::activity::Activity;
use crate::commands::StoredCommand;
use crate::documentation::{DocFile, DocUpload};
use crate::enrol::{NewEnrolmentCode, Redemption};
use crate::judge::{JudgeKind, JudgeSubmission, SubmitEvent};
use crate::notes::OrganizerNote;
use crate::recordings::Recording;
use crate::retention::{Counts, DeletionRecord, RetentionSettings};
use crate::sites::SiteScope;
use crate::terms::TermsAcceptance;

#[derive(Debug, thiserror::Error)]
#[error("the store failed: {0}")]
pub struct StoreError(pub String);

/// What a member of an organization may do. Each role may do everything the ones below it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Everything an admin may do, and invites admins.
    Owner,
    /// Manages sticks, and sees everything a viewer sees.
    Admin,
    /// Only looks at the dashboard.
    Viewer,
}

impl Role {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Viewer => "viewer",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Owner => 3,
            Self::Admin => 2,
            Self::Viewer => 1,
        }
    }

    /// Whether someone with this role may invite or remove someone with `other`: only a lower role.
    #[must_use]
    pub fn may_manage(self, other: Role) -> bool {
        self.rank() > other.rank()
    }

    /// Whether someone with this role may do what `needed` asks for.
    #[must_use]
    pub fn allows(self, needed: Role) -> bool {
        self.rank() >= needed.rank()
    }
}

/// The physical disk a stick was written to, as Forge reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Hardware {
    /// A SHA-256 (64 hex digits) of the disk's serial number and size.
    pub fingerprint: String,
    /// The last characters of the serial number, for a person to match with a stick in hand.
    #[serde(default)]
    pub serial_hint: String,
}

/// What the Hub keeps about one physical disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickHardware {
    pub fingerprint: String,
    pub serial_hint: String,
    /// How many times the disk was written for this organization.
    pub write_count: u32,
    pub first_written_at: OffsetDateTime,
    pub last_written_at: OffsetDateTime,
    /// The stick id of the latest write, once that stick enrolled or was registered.
    pub current_stick_id: Option<StickId>,
}

/// A stick the admin made. The Hub keeps its secret to check what the stick signs. It reads as
/// an entry of the admin tool's registry file, whose other fields are ignored.
#[derive(Debug, Clone, Deserialize)]
pub struct Stick {
    pub stick_id: StickId,
    pub token: Token,
    #[serde(skip)]
    pub sessions: crate::StickSessions,
    #[serde(default)]
    pub credential_scope: Option<crate::CredentialScope>,
    #[serde(skip)]
    pub retired_at: Option<OffsetDateTime>,
    /// Set while the stick is archived: its credential does not work until it is restored.
    #[serde(skip)]
    pub archived_at: Option<OffsetDateTime>,
    /// When an archived stick is deleted for good.
    #[serde(skip)]
    pub delete_after: Option<OffsetDateTime>,
    /// Set on the tombstone a deleted stick leaves, so its id is not registered or shown again.
    #[serde(skip)]
    pub deleted_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub team: String,
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub contest: String,
    #[serde(default)]
    pub machine_number: Option<u32>,
    /// The user whose enrolment code made this stick; `None` for sticks made another way and for
    /// sticks stored before this field existed.
    #[serde(default)]
    pub created_by_user_id: Option<String>,
}

impl Stick {
    pub(crate) fn activated(&self) -> bool {
        self.sessions.encrypted() || !self.token.expose().is_empty()
    }
}

/// An account. The password is only ever kept as an Argon2 hash. `email` is what the person logs
/// in with; accounts made before organizations existed keep their old name there.
#[derive(Debug, Clone)]
pub struct User {
    pub id: String,
    pub email: String,
    pub password_hash: String,
    /// When the owner of the address confirmed it. `None` until then.
    pub email_verified_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    /// Platform staff make organizations. They do not see inside them.
    pub is_platform_staff: bool,
    /// Signed up by itself and neither invited nor approved yet: it cannot log in.
    pub pending: bool,
    /// The authenticator secret, sealed with the Hub's key. `None` until two-factor is turned on.
    pub totp: Option<String>,
}

/// What a store needs to make an account. The store picks the id.
#[derive(Debug, Clone)]
pub struct NewUser {
    pub email: String,
    pub password_hash: String,
    pub email_verified_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    pub pending: bool,
}

/// What a mailed one-time token may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenPurpose {
    Verify,
    Reset,
}

impl TokenPurpose {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verify => "verify",
            Self::Reset => "reset",
        }
    }
}

/// A club or contest team. Everything sticks report belongs to one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Organization {
    pub id: String,
    pub slug: String,
    pub name: String,
}

/// An invitation to join an organization. The hash of its token is never given back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub id: String,
    pub organization_id: String,
    pub email: String,
    pub role: Role,
    pub invited_by: Option<String>,
    pub expires_at: OffsetDateTime,
}

/// A person in an organization, with their role there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub user_id: String,
    pub email: String,
    pub role: Role,
}

/// An organization a user belongs to, and the role they have in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    pub organization: Organization,
    pub role: Role,
}

/// The latest heartbeat of a stick, when it arrived and how many there have been.
#[derive(Debug, Clone)]
pub struct SeenHeartbeat {
    pub heartbeat: Heartbeat,
    /// First Hub receipt of this boot's current device digest claim, including an absent digest.
    pub devices_since: Option<OffsetDateTime>,
    /// The masked client network observed by the Hub for this heartbeat, when known.
    pub network: Option<std::net::IpAddr>,
    pub received_at: OffsetDateTime,
    pub count: u64,
}

/// A time a stick inside its contest window sent no heartbeat (W1 1.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineSpan {
    pub stick_id: StickId,
    /// When the last heartbeat before the silence arrived.
    pub from: OffsetDateTime,
    /// When the first heartbeat after it arrived; `None` while the stick is still silent.
    pub to: Option<OffsetDateTime>,
    /// The Hub was down or unreachable during it, so it is not held against the contestant.
    pub hub_outage: bool,
}

/// A time an organiser approved for a stick (W5c): a pause, or a power cut. Alerts and flags that
/// fall inside it are shown as approved, never deleted. Only an organiser's action makes one: what
/// a stick reports about a pause is not trusted for this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedPause {
    pub stick_id: StickId,
    pub from: OffsetDateTime,
    /// The planned end.
    pub until: OffsetDateTime,
    /// When the organiser ended it early.
    pub ended_at: Option<OffsetDateTime>,
    pub reason: Option<String>,
    pub by_email: String,
}

impl ApprovedPause {
    /// When it really ends: the planned end, or the early end.
    #[must_use]
    pub fn end(&self) -> OffsetDateTime {
        self.ended_at
            .map_or(self.until, |ended| ended.min(self.until))
    }

    /// Whether `at` is inside it (the end excluded).
    #[must_use]
    pub fn covers(&self, at: OffsetDateTime) -> bool {
        self.from <= at && at < self.end()
    }

    /// Whether it overlaps `from` to `to` (open ended when `to` is `None`).
    #[must_use]
    pub fn overlaps(&self, from: OffsetDateTime, to: Option<OffsetDateTime>) -> bool {
        self.from
            < to.unwrap_or(OffsetDateTime::new_utc(
                time::Date::MAX,
                time::Time::MIDNIGHT,
            ))
            && from < self.end()
    }
}

/// Events of one boot of a stick that the stick made and the Hub does not have (W1 1.4). The
/// Hub asks for them again with `resend`; the record stays after the hole is settled, so the
/// holes that were never filled can be flagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hole {
    pub stick_id: StickId,
    pub boot_id: String,
    /// The first sequence of the hole when it was recorded. With the stick and the boot it names
    /// the record, so it never changes, while `from_seq` moves up as events arrive.
    pub found_from: u64,
    /// The first and last sequence still missing.
    pub from_seq: u64,
    pub to_seq: u64,
    /// How many times the Hub asked the stick for it.
    pub attempts: u32,
    /// When the Hub last asked, or when it found the hole: the stick gets a minute either way.
    pub last_asked: OffsetDateTime,
    pub state: HoleState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoleState {
    /// Still missing, and the Hub may ask for it.
    Open,
    /// Every event of it arrived.
    Filled,
    /// The stick said with `queue_gap` that it cannot send them.
    Lost,
    /// The Hub asked as often as it asks and stopped.
    GaveUp,
}

/// When one boot of a stick was first and last heard from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootSpan {
    pub boot_id: String,
    pub first_seen: OffsetDateTime,
    pub last_seen: OffsetDateTime,
}

/// Why the Hub refused a body a known stick sent, counted per stick and hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalReason {
    /// The signature did not match, or the stick's credential was not valid for it.
    BadSignature,
    /// A sequence the Hub already had. The stick counts it as sent, so nothing is lost.
    Replay,
    /// A body that cannot be read or kept.
    Malformed,
    /// A body that waited in the ingress queue and was refused. The proxy answered 202 for it, so
    /// the stick no longer has it to send again.
    Queued,
}

/// How many bodies of one stick were refused, per reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusalCounts {
    pub bad_signature: u64,
    pub replay: u64,
    pub malformed: u64,
    pub queued: u64,
}

impl RefusalCounts {
    pub fn add(&mut self, reason: RefusalReason, count: u64) {
        let slot = match reason {
            RefusalReason::BadSignature => &mut self.bad_signature,
            RefusalReason::Replay => &mut self.replay,
            RefusalReason::Malformed => &mut self.malformed,
            RefusalReason::Queued => &mut self.queued,
        };
        *slot = slot.saturating_add(count);
    }

    pub fn merge(&mut self, other: &Self) {
        self.add(RefusalReason::BadSignature, other.bad_signature);
        self.add(RefusalReason::Replay, other.replay);
        self.add(RefusalReason::Malformed, other.malformed);
        self.add(RefusalReason::Queued, other.queued);
    }

    #[must_use]
    pub fn total(&self) -> u64 {
        self.lost().saturating_add(self.replay)
    }

    /// The refusals whose body the Hub may never get: every reason but a replay.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.bad_signature
            .saturating_add(self.malformed)
            .saturating_add(self.queued)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// The refusals of one stick in the hour that starts at `hour`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusalHour {
    pub hour: OffsetDateTime,
    pub counts: RefusalCounts,
}

/// The longest judge comment a refused participants read keeps.
pub const MAX_PARTICIPANTS_REASON: usize = 200;

/// What the Hub learned the last time it asked a judge for a contest's participants (W3 3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ParticipantsOutcome {
    Known,
    /// The judge refused, with its short comment.
    Refused {
        reason: String,
    },
}

impl ParticipantsOutcome {
    /// A refusal with the judge's comment, made safe to keep and show (see [`Self::safe`]).
    #[must_use]
    pub fn refused(comment: &str) -> Self {
        Self::Refused {
            reason: safe_reason(comment),
        }
    }

    /// The same outcome with a reason safe to keep and show. Both stores keep only this, so a
    /// refusal built without [`ParticipantsOutcome::refused`] is made safe too.
    #[must_use]
    pub fn safe(&self) -> Self {
        match self {
            Self::Known => Self::Known,
            Self::Refused { reason } => Self::refused(reason),
        }
    }
}

/// The reason a judge gave, cut to [`MAX_PARTICIPANTS_REASON`] characters, with control characters
/// as spaces. A reason that may hold a judge call's address or query, which carries its API key,
/// is replaced.
fn safe_reason(comment: &str) -> String {
    let lower = comment.to_ascii_lowercase();
    let leaks = lower.contains("://")
        || lower.contains("apikey=")
        || lower.contains("apisig=")
        || (lower.contains('?') && lower.contains('='));
    if leaks {
        return "the judge refused".to_owned();
    }
    comment
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_PARTICIPANTS_REASON)
        .collect()
}

impl ParticipantsRead {
    pub fn last_success(&self) -> Option<OffsetDateTime> {
        match self.outcome {
            ParticipantsOutcome::Known => Some(self.read_at),
            ParticipantsOutcome::Refused { .. } => self.last_success_at,
        }
    }

    /// The read as the stores keep it: see [`ParticipantsOutcome::safe`].
    #[must_use]
    pub fn safe(&self) -> Self {
        Self {
            outcome: self.outcome.safe(),
            ..self.clone()
        }
    }
}

/// The last participants read of one contest on one judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantsRead {
    pub judge: JudgeKind,
    pub contest_id: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub read_at: OffsetDateTime,
    pub outcome: ParticipantsOutcome,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_success_at: Option<OffsetDateTime>,
}

/// Lightweight cursor describing a stick's stored event stream without loading all events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventCursor {
    pub len: u64,
    pub last: Option<(String, u64, i128)>,
}

/// A stored event with its place in the stick's order (`ord`) and when the Hub stored it.
#[derive(Debug, Clone)]
pub struct KeptEvent {
    pub ord: String,
    pub stored_us: Option<i64>,
    pub event: StoredEvent,
}

/// The events of one stick the Hub stored after a given time: how many, and the latest time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewEvents {
    pub newest: i64,
    pub count: u64,
}

/// An event as the Hub received it, with what was wrong with its place in the chain, if anything.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredEvent {
    pub received_at: OffsetDateTime,
    pub event: Event,
    pub integrity: Option<String>,
    /// Recorded when the Hub verified this body with an online boot key. An event stored before it was
    /// recorded reads as keyed unless its `integrity` says it was offline-keyed or cloned.
    pub online_keyed: bool,
}

/// What removing a member did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    Removed,
    NotMember,
    /// The member is the only owner, so nothing was removed.
    LastOwner,
}

/// What changing a member's role did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleChange {
    Changed,
    NotMember,
    /// The member is the only owner, so the role was kept.
    LastOwner,
}

/// Who a contestant deletion is about, beyond the stick: what is kept by contest and handle.
#[derive(Debug, Clone, Copy)]
pub struct ContestantKey<'a> {
    pub contest: &'a str,
    pub round: Option<Round>,
    /// The judge handle bound to the stick, or the first one it was seen with.
    pub handle: Option<&'a str>,
}

/// One document of a contestant deletion scope, found by the preview's query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedDoc {
    /// The name the preview counts it under, such as `events` or `recording_uploads`.
    pub kind: &'static str,
    pub id: String,
}

/// The first login or submission seen for a stick in its contest window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundHandle {
    pub handle: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub source: EventKind,
}

/// Every method fails with [`StoreError`] when the data cannot be read or written.
pub trait Store: Send + Sync {
    fn commit_stick_sessions(
        &self,
        organization: &str,
        stick: &Stick,
        next: &crate::StickSessions,
    ) -> Result<bool, StoreError>;

    /// Widens when a boot was heard from, for a heartbeat that came late through the queue and is
    /// older than one already recorded.
    fn saw_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        at: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Accepts a newer sequence for its boot, keeps it as the stick's latest heartbeat and counts
    /// it atomically. Returns the highest sequence of that boot when the heartbeat is a replay.
    fn record_heartbeat(
        &self,
        organization: &str,
        heartbeat: Heartbeat,
        received_at: OffsetDateTime,
    ) -> Result<Option<u64>, StoreError> {
        self.record_heartbeat_from(organization, heartbeat, received_at, None, false)
    }

    /// Records a heartbeat and its trusted, masked network. The queue also preserves the
    /// first receipt of a sequence that arrived before the current heartbeat.
    fn record_heartbeat_from(
        &self,
        organization: &str,
        heartbeat: Heartbeat,
        received_at: OffsetDateTime,
        network: Option<std::net::IpAddr>,
        queued: bool,
    ) -> Result<Option<u64>, StoreError>;

    /// The masked networks heartbeats came from in the half-open window, oldest first.
    fn heartbeat_networks(
        &self,
        organization: &str,
        stick: &StickId,
        start: OffsetDateTime,
        end: OffsetDateTime,
    ) -> Result<Vec<std::net::IpAddr>, StoreError>;

    /// Whether the stick kept reporting from another network in the window: see
    /// [`crate::flags::network_moved`].
    fn heartbeat_network_changed(
        &self,
        organization: &str,
        stick: &StickId,
        start: OffsetDateTime,
        end: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        Ok(crate::flags::network_moved(&self.heartbeat_networks(
            organization,
            stick,
            start,
            end,
        )?))
    }

    fn last_heartbeat(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Option<SeenHeartbeat>, StoreError>;

    /// [`Store::last_heartbeat`] of every stick of the organization that has sent one, in one read.
    fn last_heartbeats(
        &self,
        organization: &str,
    ) -> Result<std::collections::HashMap<StickId, SeenHeartbeat>, StoreError>;

    /// The sticks of the organization that stored an event after `stored_after` (microseconds), each
    /// with how many and the latest such time, in one read bounded by the new events, not by the history.
    fn sticks_with_events_since(
        &self,
        organization: &str,
        stored_after: i64,
    ) -> Result<std::collections::HashMap<StickId, NewEvents>, StoreError>;

    /// [`Store::holes`] (all states) of every stick of the organization that has any, in one read.
    fn holes_of_sticks(
        &self,
        organization: &str,
    ) -> Result<std::collections::HashMap<StickId, Vec<Hole>>, StoreError>;

    /// [`Store::boot_spans`] of every stick of the organization that has any, in one read.
    fn boot_spans_of_sticks(
        &self,
        organization: &str,
        heard_since: OffsetDateTime,
    ) -> Result<std::collections::HashMap<StickId, Vec<BootSpan>>, StoreError>;

    /// The boots of `stick` last heard from at or after `heard_since`, with the times they were
    /// first and last heard from. Boots recorded before the times were kept are left out.
    fn boot_spans(
        &self,
        organization: &str,
        stick: &StickId,
        heard_since: OffsetDateTime,
    ) -> Result<Vec<BootSpan>, StoreError>;

    /// The highest heartbeat sequence ever accepted from `stick` in `boot`, if any.
    fn heartbeat_seq_of_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
    ) -> Result<Option<u64>, StoreError>;

    /// Adds an event after the ones already kept for its stick.
    /// Returns false when the store already had this event (same stick, boot and sequence).
    fn append_event(
        &self,
        organization: &str,
        event: Event,
        received_at: OffsetDateTime,
        integrity: Option<String>,
        online_keyed: bool,
    ) -> Result<bool, StoreError>;

    /// The newest event of `stick` in `boot`, if any.
    fn last_event_of_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
    ) -> Result<Option<StoredEvent>, StoreError>;

    /// Every event of the stick, in the order they were received.
    fn events(&self, organization: &str, stick: &StickId) -> Result<Vec<StoredEvent>, StoreError>;

    /// The newest device reports in receipt order, including reports recovered from the queue.
    fn device_events(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<StoredEvent>, StoreError>;

    /// The stick's events of these kinds only, in the order `events` gives them (an indexed query).
    fn events_of_kinds(
        &self,
        organization: &str,
        stick: &StickId,
        kinds: &[EventKind],
    ) -> Result<Vec<StoredEvent>, StoreError>;

    /// When the Hub first received an event of each boot of the stick, of any kind.
    fn boot_first_seen(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<std::collections::HashMap<String, OffsetDateTime>, StoreError>;

    /// The stick's login and submission reports.
    fn roster_events(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<StoredEvent>, StoreError>;

    /// Reads the stick's binding or creates it if a first sighting is now available.
    fn bound_handle(
        &self,
        organization: &str,
        stick: &StickId,
        contest: &str,
        round: Round,
        first: Option<&BoundHandle>,
    ) -> Result<Option<BoundHandle>, StoreError>;

    /// How many events the stick has stored.
    fn event_count(&self, organization: &str, stick: &StickId) -> Result<u64, StoreError>;

    /// The events of `stick` in the order [`Store::events`] has them; with `stored_after` only those the
    /// Hub stored after that time (microseconds). An event stored before the Hub recorded that time has
    /// none and is only in a read of everything.
    fn events_since(
        &self,
        organization: &str,
        stick: &StickId,
        stored_after: Option<i64>,
    ) -> Result<Vec<KeptEvent>, StoreError>;

    /// The saved fold of the stick's history, as [`StickHistory::to_fold`](crate::kept_events::StickHistory) made it.
    fn stick_fold(&self, organization: &str, stick: &StickId)
    -> Result<Option<String>, StoreError>;

    /// Keeps the fold of the stick's history, replacing the last one.
    fn put_stick_fold(
        &self,
        organization: &str,
        stick: &StickId,
        fold: &str,
    ) -> Result<(), StoreError>;

    /// Removes the stick's saved fold, when its events are deleted. Not an error if there is none.
    fn delete_stick_fold(&self, organization: &str, stick: &StickId) -> Result<(), StoreError>;

    /// Returns the stored event count and a marker for the latest event of `stick`.
    fn event_cursor(&self, organization: &str, stick: &StickId) -> Result<EventCursor, StoreError>;

    /// Keeps the submissions the judge reported that are not kept yet. Returns how many were new.
    fn add_judge_submissions(
        &self,
        organization: &str,
        judge: &str,
        submissions: &[JudgeSubmission],
        received_at: OffsetDateTime,
    ) -> Result<usize, StoreError>;

    /// Monotonic per-organization counter incremented when new judge submissions are persisted.
    fn judge_revision(&self, organization: &str) -> Result<u64, StoreError>;

    /// Every kept submission of one contest, oldest first.
    fn judge_submissions(
        &self,
        organization: &str,
        judge: &str,
        contest_id: u64,
    ) -> Result<Vec<JudgeSubmission>, StoreError>;

    /// Keeps `read` as the last participants read of its judge and contest, replacing the one
    /// before it. A refusal reason is kept as [`ParticipantsRead::safe`] makes it.
    fn put_participants_read(
        &self,
        organization: &str,
        read: &ParticipantsRead,
    ) -> Result<(), StoreError>;

    /// The last participants read of `contest_id` on `judge`, if there was one.
    fn participants_read(
        &self,
        organization: &str,
        judge: JudgeKind,
        contest_id: u64,
    ) -> Result<Option<ParticipantsRead>, StoreError>;

    /// What every stick of the organization reported as submitted to Codeforces, in the order
    /// the Hub received it. Events that are not well-formed Codeforces submits are left out.
    fn submission_events(&self, organization: &str) -> Result<Vec<SubmitEvent>, StoreError>;

    /// Adds an account. Returns `None`, and changes nothing, when the email is taken. Capitals
    /// do not matter.
    fn create_user(&self, user: NewUser) -> Result<Option<User>, StoreError>;

    /// The account with this email, whatever its capitals.
    fn user_by_email(&self, email: &str) -> Result<Option<User>, StoreError>;

    fn user(&self, id: &str) -> Result<Option<User>, StoreError>;

    /// Adds an organization. Returns `None`, and changes nothing, when the slug is taken.
    fn create_organization(
        &self,
        slug: &str,
        name: &str,
    ) -> Result<Option<Organization>, StoreError> {
        self.create_organization_with_data_key(slug, name, None)
    }

    /// Creates the organization and its wrapped key together.
    fn create_organization_with_data_key(
        &self,
        slug: &str,
        name: &str,
        data_key: Option<&crate::OrganizationDataKey>,
    ) -> Result<Option<Organization>, StoreError>;

    fn organization_data_key(
        &self,
        organization: &str,
    ) -> Result<Option<crate::OrganizationDataKey>, StoreError>;

    /// Returns the key already kept when two requests provision the same organization.
    fn set_organization_data_key_if_missing(
        &self,
        organization: &str,
        key: &crate::OrganizationDataKey,
    ) -> Result<crate::OrganizationDataKey, StoreError>;

    /// Reads one document, to show the database answers. Used by the readiness probe.
    fn ping(&self) -> Result<(), StoreError>;

    /// The organization with this slug, made if there is none.
    fn ensure_organization(&self, slug: &str, name: &str) -> Result<Organization, StoreError>;

    fn organization_by_slug(&self, slug: &str) -> Result<Option<Organization>, StoreError>;

    /// Makes `user_id` a member. Returns false, and changes nothing, for a member already.
    fn add_member(
        &self,
        organization_id: &str,
        user_id: &str,
        role: Role,
    ) -> Result<bool, StoreError>;

    fn membership(&self, organization_id: &str, user_id: &str) -> Result<Option<Role>, StoreError>;

    /// Every organization the user belongs to, ordered by slug.
    fn memberships(&self, user_id: &str) -> Result<Vec<Membership>, StoreError>;

    /// Starts a session. `token_hash` is a hash of the token the browser holds, never the token.
    fn create_session(
        &self,
        token_hash: &str,
        user_id: &str,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// The user id a session belongs to and when it ends, if there is such a session.
    fn session(&self, token_hash: &str) -> Result<Option<(String, OffsetDateTime)>, StoreError>;

    fn delete_session(&self, token_hash: &str) -> Result<(), StoreError>;

    /// Removes every session that ended at or before `now`.
    fn delete_expired_sessions(&self, now: OffsetDateTime) -> Result<(), StoreError>;

    fn mark_email_verified(&self, user_id: &str, at: OffsetDateTime) -> Result<(), StoreError>;

    fn set_password_hash(&self, user_id: &str, password_hash: &str) -> Result<(), StoreError>;

    /// Ends every session of the account.
    fn delete_sessions_of(&self, user_id: &str) -> Result<(), StoreError>;

    /// Keeps a hash of a mailed token. It replaces the account's earlier token of the same purpose.
    fn put_email_token(
        &self,
        token_hash: &str,
        user_id: &str,
        purpose: TokenPurpose,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Uses up a token: the account it was made for, if it exists, has this purpose and has not
    /// ended by `now`. A token of another purpose is left alone; an ended one is removed.
    fn take_email_token(
        &self,
        token_hash: &str,
        purpose: TokenPurpose,
        now: OffsetDateTime,
    ) -> Result<Option<String>, StoreError>;

    /// Removes every token that ended at or before `now`.
    fn delete_expired_email_tokens(&self, now: OffsetDateTime) -> Result<(), StoreError>;

    /// Removes accounts nobody confirmed that were made before `before`, with their tokens and
    /// sessions.
    fn delete_unverified_users_before(&self, before: OffsetDateTime) -> Result<(), StoreError>;

    /// Removes accounts still waiting for approval that were made before `before`, unless they
    /// have an open invitation (at `now`) or a membership. Tokens and sessions go with them.
    fn delete_stale_pending_users_before(
        &self,
        before: OffsetDateTime,
        now: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Keeps an invitation. It replaces the open one for the same organization and address (capitals
    /// do not matter).
    fn put_invitation(
        &self,
        organization_id: &str,
        email: &str,
        role: Role,
        token_hash: &str,
        invited_by: Option<&str>,
        expires_at: OffsetDateTime,
    ) -> Result<Invitation, StoreError>;

    /// The invitation a token belongs to, without using it up. Ended ones are returned too.
    fn invitation_for_token(&self, token_hash: &str) -> Result<Option<Invitation>, StoreError>;

    /// Uses up an invitation: it is gone afterwards, and given back only if it has not ended by `now`.
    fn take_invitation(
        &self,
        token_hash: &str,
        now: OffsetDateTime,
    ) -> Result<Option<Invitation>, StoreError>;

    /// The open invitations of an organization, ordered by address.
    fn invitations_of(&self, organization_id: &str) -> Result<Vec<Invitation>, StoreError>;

    /// Returns false when the organization has no invitation with this id.
    fn delete_invitation(&self, organization_id: &str, id: &str) -> Result<bool, StoreError>;

    /// Removes every invitation that ended at or before `now`.
    fn delete_expired_invitations(&self, now: OffsetDateTime) -> Result<(), StoreError>;

    /// Everyone in the organization, ordered by email.
    fn members_of(&self, organization_id: &str) -> Result<Vec<Member>, StoreError>;

    /// Removes the member, unless that would leave the organization without an owner. The check
    /// and the removal are one step, so two owners leaving at once cannot both succeed.
    fn remove_member(&self, organization_id: &str, user_id: &str) -> Result<Removal, StoreError>;

    /// Sets the member's role, unless that would leave the organization without an owner. Checked
    /// in one step with removals, so a lowering and a removal at once cannot leave zero owners.
    fn set_member_role(
        &self,
        organization_id: &str,
        user_id: &str,
        role: Role,
    ) -> Result<RoleChange, StoreError>;

    fn set_staff(&self, user_id: &str, staff: bool) -> Result<(), StoreError>;

    /// Lets a waiting account log in from now on.
    fn approve_user(&self, user_id: &str) -> Result<(), StoreError>;

    /// Keeps the sealed authenticator secret of the account, or removes it with `None`.
    fn set_totp(&self, user_id: &str, sealed: Option<&str>) -> Result<(), StoreError>;

    /// Confirmed accounts still waiting for approval, ordered by email.
    fn pending_users(&self) -> Result<Vec<User>, StoreError>;

    /// The invitations of every organization for this address (capitals do not matter) that have
    /// not ended by `now`.
    fn open_invitations_for(
        &self,
        email: &str,
        now: OffsetDateTime,
    ) -> Result<Vec<Invitation>, StoreError>;

    /// Keeps `span` as the open silence of its stick. Returns false, and changes nothing, when
    /// the stick already has one open.
    fn open_offline(&self, organization: &str, span: &OfflineSpan) -> Result<bool, StoreError>;

    /// Closes the open silence of `stick` at `to`. Returns the closed span, or `None` when none
    /// was open.
    fn close_offline(
        &self,
        organization: &str,
        stick: &StickId,
        to: OffsetDateTime,
        hub_outage: bool,
    ) -> Result<Option<OfflineSpan>, StoreError>;

    /// The silences of every stick of the organization that are open or began at or after
    /// `since`, newest first.
    fn offline_spans(
        &self,
        organization: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<OfflineSpan>, StoreError>;

    /// The open silences of every stick of the organization.
    fn open_offline_spans(&self, organization: &str) -> Result<Vec<OfflineSpan>, StoreError>;

    /// Keeps `pause` as approved. `false` when the stick already has one that began at the same
    /// time.
    fn add_pause(&self, organization: &str, pause: &ApprovedPause) -> Result<bool, StoreError>;

    /// Ends the pause of `stick` that covers `at`, at `at`. `false` when none does.
    fn end_pause(
        &self,
        organization: &str,
        stick: &StickId,
        at: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// The approved pauses of every stick of the organization that end at or after `since`.
    fn pauses(
        &self,
        organization: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<ApprovedPause>, StoreError>;

    /// Forgets the closed silences that began before `before`.
    fn delete_offline_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Keeps a new hole. `false`, and nothing changes, when the stick already has a hole of
    /// that boot recorded from `found_from`.
    fn add_hole(&self, organization: &str, hole: &Hole) -> Result<bool, StoreError>;

    /// Replaces a hole kept with [`add_hole`](Self::add_hole), named by its stick, boot and
    /// `found_from`, only if `seen` is what is kept now. `false` when it changed in between (the
    /// caller reads again) or is gone.
    fn replace_hole(
        &self,
        organization: &str,
        seen: &Hole,
        hole: &Hole,
    ) -> Result<bool, StoreError>;

    /// The holes of `stick`, the open ones only when `open_only`, by boot and then sequence.
    fn holes(
        &self,
        organization: &str,
        stick: &StickId,
        open_only: bool,
    ) -> Result<Vec<Hole>, StoreError>;

    /// The event `seq` of `boot`, if the store has it.
    fn event_of_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        seq: u64,
    ) -> Result<Option<StoredEvent>, StoreError>;

    /// Every organization, ordered by slug.
    fn organizations(&self) -> Result<Vec<Organization>, StoreError>;

    /// Adds a stick to an organization. Returns false, and changes nothing, when its id is
    /// already known to any organization: a stick's secret is never replaced, and an id belongs
    /// to one organization.
    fn add_stick(&self, organization: &str, stick: Stick) -> Result<bool, StoreError>;

    /// Retires a credential in its own organization, preserving the first retirement time.
    /// A matching entry from the trusted registry allows the store to retain a file-only stick.
    fn retire_stick(
        &self,
        organization: &str,
        id: &StickId,
        file: Option<&Stick>,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// Counts one more write of the disk and returns how many there are now. With `stick`, that
    /// stick id becomes the disk's current one. The rows are kept when a stick is deleted.
    fn record_hardware_write(
        &self,
        organization: &str,
        hardware: &Hardware,
        stick: Option<&StickId>,
        now: OffsetDateTime,
    ) -> Result<u32, StoreError>;

    /// Every disk the organization wrote sticks to.
    fn hardware(&self, organization: &str) -> Result<Vec<StickHardware>, StoreError>;

    /// Keeps the hash of the settings file Forge wrote for a stick, replacing an earlier one.
    fn record_expected_config(
        &self,
        organization: &str,
        stick: &StickId,
        sha256: &str,
        now: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// The settings hash Forge wrote for each stick of the organization that has one.
    fn expected_configs(&self, organization: &str) -> Result<Vec<(StickId, String)>, StoreError>;

    /// Archives a stick of the organization until `delete_after`. As with retiring, a matching
    /// entry from the trusted registry file lets the store keep a file-only stick. A stick that is
    /// deleted or already archived changes nothing. Returns whether the stick was found.
    fn archive_stick(
        &self,
        organization: &str,
        id: &StickId,
        file: Option<&Stick>,
        now: OffsetDateTime,
        delete_after: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// Brings an archived stick back. Returns whether an archived stick was found.
    fn restore_stick(&self, organization: &str, id: &StickId) -> Result<bool, StoreError>;

    /// Archived sticks of the organization whose time is up at `now`.
    fn sticks_due_for_deletion(
        &self,
        organization: &str,
        now: OffsetDateTime,
    ) -> Result<Vec<StickId>, StoreError>;

    /// Deletes an archived stick and everything kept about it (heartbeats, events, commands,
    /// recording rows), leaving only a tombstone with its id. Returns false when the stick is not
    /// archived: only an archived stick can be deleted.
    fn delete_stick(
        &self,
        organization: &str,
        id: &StickId,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// Adds `counts` to the refusals of `stick` in the hour that starts at `hour`.
    fn add_refusals(
        &self,
        organization: &str,
        stick: &StickId,
        hour: OffsetDateTime,
        counts: RefusalCounts,
    ) -> Result<(), StoreError>;

    /// The refusals of `stick` in the hours that start at or after `since`, oldest first.
    fn refusals(
        &self,
        organization: &str,
        stick: &StickId,
        since: OffsetDateTime,
    ) -> Result<Vec<RefusalHour>, StoreError>;

    /// Forgets the refusal hours that start before `before`.
    fn delete_refusals_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// The stick with this id and the organization it belongs to.
    fn stick(&self, id: &StickId) -> Result<Option<(String, Stick)>, StoreError>;

    /// Every stick of the organization.
    fn sticks(&self, organization: &str) -> Result<Vec<Stick>, StoreError>;

    /// Keeps a profile of the organization, replacing the one with the same id. Another
    /// organization's profile with that id is a different profile and is not touched.
    fn put_profile(
        &self,
        organization: &str,
        profile: NewProfile,
        now: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// The organization's profiles, by name.
    fn profiles(&self, organization: &str) -> Result<Vec<ProfileSummary>, StoreError>;

    fn profile(&self, organization: &str, id: &str) -> Result<Option<Profile>, StoreError>;

    /// The picture of a profile, if it has one.
    fn profile_wallpaper(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Wallpaper>, StoreError>;

    /// Returns whether there was such a profile.
    fn delete_profile(&self, organization: &str, id: &str) -> Result<bool, StoreError>;

    /// Reads an organization document even if the upload is still pending.
    fn doc_upload(&self, org: &str, id: &str) -> Result<Option<DocUpload>, StoreError>;
    fn doc_uploads(&self, org: &str) -> Result<Vec<DocUpload>, StoreError>;
    fn reserve_doc(&self, org: &str, upload: &DocUpload) -> Result<Option<DocUpload>, StoreError>;
    fn publish_doc(
        &self,
        org: &str,
        upload: &DocUpload,
        sha: &str,
    ) -> Result<Option<DocUpload>, StoreError>;
    fn forget_doc(&self, org: &str, upload: &DocUpload) -> Result<bool, StoreError>;
    fn contest_docs(&self, org: &str, contest: &str) -> Result<Option<Vec<DocFile>>, StoreError>;
    fn save_contest_docs(
        &self,
        org: &str,
        contest: &str,
        files: &[DocFile],
    ) -> Result<bool, StoreError>;
    fn contest_names(&self, org: &str, contest: &str) -> Result<Vec<RosterName>, StoreError>;
    /// `false` when the contest does not exist.
    fn save_contest_names(
        &self,
        org: &str,
        contest: &str,
        names: &[RosterName],
    ) -> Result<bool, StoreError>;

    /// Keeps a contest of the organization, replacing the one with the same name.
    fn put_contest(&self, organization: &str, contest: &Contest) -> Result<(), StoreError>;

    /// One contest, by its exact name within the organization.
    fn contest(&self, organization: &str, name: &str) -> Result<Option<Contest>, StoreError>;

    /// The organization's contests, by name.
    fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError>;

    /// Returns whether there was such a contest. Its admin password goes with it.
    fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError>;

    /// The admin password of a contest's sticks: keeps `fresh` unless one is kept, and returns the
    /// one kept. One step, so two readers at once cannot be told different passwords.
    fn contest_password(
        &self,
        organization: &str,
        name: &str,
        fresh: &str,
    ) -> Result<String, StoreError>;

    /// Keeps a list of sites of a contest or stick of the organization, replacing what was kept;
    /// `None` removes it. Deleting a stick removes its lists.
    fn put_site_list(
        &self,
        organization: &str,
        scope: &SiteScope,
        sites: Option<&[String]>,
    ) -> Result<(), StoreError>;

    /// One kept list. An empty one is a list too: as a firewall it blocks every site.
    fn site_list(
        &self,
        organization: &str,
        scope: &SiteScope,
    ) -> Result<Option<Vec<String>>, StoreError>;

    /// Every kept list of the organization.
    fn site_lists(&self, organization: &str) -> Result<Vec<(SiteScope, Vec<String>)>, StoreError>;

    /// Keeps an acceptance of the terms and DPA. Acceptances are only added and listed.
    fn add_terms_acceptance(
        &self,
        organization: &str,
        entry: &TermsAcceptance,
    ) -> Result<(), StoreError>;

    /// The organization's acceptances, newest first.
    fn terms_acceptances(&self, organization: &str) -> Result<Vec<TermsAcceptance>, StoreError>;

    /// Keeps an entry of the organization's activity log.
    fn add_activity(&self, organization: &str, entry: Activity) -> Result<(), StoreError>;

    /// The newest entries of the organization's activity log, newest first.
    fn activity_of(&self, organization: &str, limit: u32) -> Result<Vec<Activity>, StoreError>;

    /// Removes the organization's entries made before `before`. Deleting a stick leaves them.
    fn delete_activity_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Keeps a note of an organizer about a stick. Notes are only added and listed.
    fn add_organizer_note(
        &self,
        organization: &str,
        stick: &StickId,
        note: &OrganizerNote,
    ) -> Result<(), StoreError>;

    /// Takes back a note just added, when the command it was written for was refused.
    fn remove_organizer_note(&self, organization: &str, note: &str) -> Result<(), StoreError>;

    /// Keeps a note about a contest; they go when the contest is deleted.
    fn add_contest_note(
        &self,
        organization: &str,
        contest: &str,
        note: &OrganizerNote,
    ) -> Result<(), StoreError>;

    /// The newest notes about a contest, newest first.
    fn contest_notes_of(
        &self,
        organization: &str,
        contest: &str,
        limit: u32,
    ) -> Result<Vec<OrganizerNote>, StoreError>;

    /// The newest notes about a stick, newest first. They go when the stick is deleted or past the retention.
    fn organizer_notes_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<OrganizerNote>, StoreError>;

    /// Keeps a signed command of the organization for its stick to pick up.
    fn queue_command(&self, organization: &str, command: StoredCommand) -> Result<(), StoreError>;

    /// The stick's commands that are not finished and not expired at `now`, oldest first.
    fn pending_commands(
        &self,
        organization: &str,
        stick: &StickId,
        now: OffsetDateTime,
    ) -> Result<Vec<StoredCommand>, StoreError>;

    /// Marks queued commands as delivered. A command in another state is left as it is.
    fn mark_commands_delivered(
        &self,
        organization: &str,
        ids: &[String],
        now: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Settles the command an ack names, when it is the stick's and still open. Returns whether it
    /// changed anything: the first ack decides, a later one changes nothing.
    fn record_command_ack(
        &self,
        organization: &str,
        stick: &StickId,
        ack: &CommandAck,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// The newest commands of a stick, newest first.
    fn commands_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<StoredCommand>, StoreError>;

    /// The newest message commands of a stick, newest first. Other commands take no place in
    /// `limit`.
    fn messages_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<StoredCommand>, StoreError>;

    fn command(&self, organization: &str, id: &str) -> Result<Option<StoredCommand>, StoreError>;

    /// Removes the organization's commands created before `before`.
    fn delete_commands_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Keeps a one-time enrolment code (its hash) for a stick of the organization. When
    /// `code.stick_id` is set, pre-registers that stick with an empty secret in the same step;
    /// returns false, and changes nothing, when that stick id is already taken.
    fn add_enrolment_code(
        &self,
        organization: &str,
        code: NewEnrolmentCode,
    ) -> Result<bool, StoreError>;

    /// Uses up the code with this hash and registers a new stick, in one step, in the organization
    /// the code was made for. A code that is unknown, used or expired changes nothing. When the stick
    /// id is taken the code is not used up.
    fn redeem_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
    ) -> Result<Redemption, StoreError>;

    /// As in normal redemption, with a bounded retry for the same unretired credential.
    fn claim_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
    ) -> Result<Redemption, StoreError>;

    /// Removes the organization's old codes, keeping recent claims for recovery.
    fn delete_enrolment_codes_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError>;

    /// Keeps a new recording. Returns false, and keeps nothing, when the stick already has a
    /// recording of that file name.
    fn add_recording(&self, organization: &str, recording: &Recording) -> Result<bool, StoreError>;

    fn recording(&self, organization: &str, id: &str) -> Result<Option<Recording>, StoreError>;

    /// The newest recordings of a stick, newest first.
    fn recordings_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<Recording>, StoreError>;

    /// The recording of a stick with this file name.
    fn recording_of_file(
        &self,
        organization: &str,
        stick: &StickId,
        file: &str,
    ) -> Result<Option<Recording>, StoreError>;

    /// How many uploads of a stick are unfinished, and the bytes of all its recordings together.
    fn upload_totals(&self, organization: &str, stick: &StickId) -> Result<(u64, u64), StoreError>;

    /// The newest logs and pictures of a stick, newest first: videos do not use up the limit.
    fn evidence_recordings_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<Recording>, StoreError>;

    fn last_recording_upload(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Option<OffsetDateTime>, StoreError>;

    /// Moves an upload past chunk `index`, only if `index` is the next one it expects and it is not
    /// complete. Returns whether it changed anything.
    fn advance_recording(
        &self,
        organization: &str,
        id: &str,
        index: u32,
    ) -> Result<bool, StoreError>;

    /// Marks an upload complete, once.
    fn complete_recording(
        &self,
        organization: &str,
        id: &str,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// Recordings that are complete and expired at `now`, and uploads created before
    /// `abandoned_before` that never completed. At most a few hundred.
    fn due_recordings(
        &self,
        organization: &str,
        now: OffsetDateTime,
        abandoned_before: OffsetDateTime,
    ) -> Result<Vec<Recording>, StoreError>;

    fn delete_recording(&self, organization: &str, id: &str) -> Result<(), StoreError>;

    /// Atomically replaces a completed recording (`old_id`) with a staged replacement (`new_id`),
    /// transferring the target file name and `created_at` to `new_id`, marking it complete, and
    /// releasing `new_id`'s staging file-name lock. Returns `false` if either row is missing or changed.
    fn replace_recording(
        &self,
        organization: &str,
        old_id: &str,
        new_id: &str,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<bool, StoreError>;

    /// The saved privacy notice of an organization (W7 7.4), if it wrote one.
    fn privacy_notice(&self, organization: &str) -> Result<Option<String>, StoreError>;

    /// Saves the notice, or removes it with `None`.
    fn put_privacy_notice(&self, organization: &str, text: Option<&str>) -> Result<(), StoreError>;

    /// The retention setting of an organization (W7 7.2); the default until one is saved.
    fn retention(&self, organization: &str) -> Result<RetentionSettings, StoreError>;

    fn put_retention(
        &self,
        organization: &str,
        settings: &RetentionSettings,
    ) -> Result<(), StoreError>;

    /// The documents attributable to this stick in the contest window: what the preview counts and
    /// what a contestant deletion removes. The one query for both, so they cannot differ.
    fn contestant_docs(
        &self,
        organization: &str,
        stick: &StickId,
        window: crate::judge::RoundWindow,
        who: &ContestantKey<'_>,
    ) -> Result<Vec<ScopedDoc>, StoreError>;

    /// Removes one document that `contestant_docs` returned (a recording with its file-name lock).
    /// `false` when it was already gone.
    fn delete_contestant_doc(
        &self,
        organization: &str,
        doc: &ScopedDoc,
    ) -> Result<bool, StoreError>;

    /// Removes the binding of a stick to a judge handle in one contest round. `false` when there
    /// was none.
    fn delete_roster_binding(
        &self,
        organization: &str,
        stick: &StickId,
        contest: &str,
        round: Round,
    ) -> Result<bool, StoreError>;

    /// Deletes up to `limit` documents of `stick` that are older than `before`: events, boots, the
    /// latest heartbeat, holes, closed silences, refusal counts and commands. Counts per kind.
    fn delete_stick_data_before(
        &self,
        organization: &str,
        stick: &StickId,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<Counts, StoreError>;

    /// The judge rounds the organization keeps submissions or participants reads of.
    fn judge_rounds(&self, organization: &str) -> Result<Vec<(JudgeKind, u64)>, StoreError>;

    /// Deletes up to `limit` submissions of one judge round received before `before`, and the
    /// participants read of that round when it was made before `before`. Counts per kind.
    fn delete_judge_data_before(
        &self,
        organization: &str,
        judge: JudgeKind,
        contest_id: u64,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<Counts, StoreError>;

    /// Keeps what a retention run deleted: counts, never content.
    fn add_deletion_record(
        &self,
        organization: &str,
        record: &DeletionRecord,
    ) -> Result<(), StoreError>;

    /// The newest records first.
    fn deletion_records(
        &self,
        organization: &str,
        limit: u32,
    ) -> Result<Vec<DeletionRecord>, StoreError>;
}

/// One round of a judge a contest follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub judge: JudgeKind,
    pub round_id: u64,
}

/// A contest of an organization. Its sticks are those whose `contest` text is its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contest {
    pub name: String,
    pub default_profile_id: Option<String>,
    pub rounds: Vec<Round>,
    /// The language its sticks show the privacy notice and How-to in first. `None` is English.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_language: Option<String>,
    /// Optional start time typed by the organiser. Used when the profile and judge give no window.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub starts_at: Option<OffsetDateTime>,
    /// Optional end time typed by the organiser. Used when the profile and judge give no window.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub ends_at: Option<OffsetDateTime>,
}

impl Contest {
    /// The organiser's typed window on this contest, when both bounds are set and `ends_at > starts_at`.
    pub fn window(&self) -> Option<crate::judge::RoundWindow> {
        let (start, end) = self.starts_at.zip(self.ends_at)?;
        // Reject inverted or zero-length stored windows so callers never see an invalid span.
        (end > start).then_some(crate::judge::RoundWindow { start, end })
    }
}

/// A line of the optional CSV of names an organiser uploaded for a contest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RosterName {
    pub handle: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

/// A picture kept with a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wallpaper {
    pub name: String,
    pub data: Vec<u8>,
}

/// A profile to keep: what Keeper Forge sends, already checked.
#[derive(Debug, Clone, PartialEq)]
pub struct NewProfile {
    pub id: String,
    pub name: String,
    pub settings: serde_json::Value,
    pub wallpaper: Option<Wallpaper>,
}

/// A kept profile without its picture's bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub settings: serde_json::Value,
    pub wallpaper_name: Option<String>,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSummary {
    pub id: String,
    pub name: String,
    pub updated_at: OffsetDateTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contest_stored_with_the_removed_rehearsal_flag_still_loads() {
        let old = r#"{"name":"Spring","default_profile_id":null,"rounds":[],"rehearsal":true}"#;
        assert_eq!(serde_json::from_str::<Contest>(old).unwrap().name, "Spring");
    }

    #[test]
    fn a_refusal_keeps_no_address_and_at_most_200_characters() {
        let generic = ParticipantsOutcome::Refused {
            reason: "the judge refused".to_owned(),
        };
        for leaked in [
            "failed: https://codeforces.com/api/contest.standings?apiKey=k&apiSig=s",
            "see http://judge.example/x",
            "FTP://host",
            "failed contest.standings?contestId=7&time=1",
            "bad APIKEY=k",
            "check APISIG=s",
        ] {
            assert_eq!(ParticipantsOutcome::refused(leaked), generic, "{leaked}");
        }
        let ParticipantsOutcome::Refused { reason } =
            ParticipantsOutcome::refused(&"é".repeat(300))
        else {
            panic!("a refusal");
        };
        assert_eq!(reason.chars().count(), MAX_PARTICIPANTS_REASON);
        // A marker past the first 200 characters still replaces the whole reason.
        let late = format!("{} https://judge.example/?apiKey=k", "é".repeat(250));
        assert_eq!(ParticipantsOutcome::refused(&late), generic);
        for kept in ["", "contestId: not found", "Contest «7» is private"] {
            assert_eq!(
                ParticipantsOutcome::refused(kept),
                ParticipantsOutcome::Refused {
                    reason: kept.to_owned()
                },
                "{kept}"
            );
        }
        // The judge's own words about the key name it, but hold no key.
        assert_eq!(
            ParticipantsOutcome::refused("apiKey: Incorrect API key"),
            ParticipantsOutcome::Refused {
                reason: "apiKey: Incorrect API key".to_owned()
            }
        );
        assert_eq!(
            ParticipantsOutcome::refused("contest\nnot\u{1b} found"),
            ParticipantsOutcome::Refused {
                reason: "contest not  found".to_owned()
            }
        );
    }

    #[test]
    fn a_refusal_built_directly_is_made_safe() {
        let built = ParticipantsOutcome::Refused {
            reason: "failed contest.standings?apiKey=k".to_owned(),
        };
        assert_eq!(built.safe(), ParticipantsOutcome::refused("x?y=z"));
        assert_eq!(
            ParticipantsOutcome::Known.safe(),
            ParticipantsOutcome::Known
        );
    }
}
