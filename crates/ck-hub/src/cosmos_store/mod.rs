//! The store on Azure Cosmos DB.
//!
//! One container, partitioned by `/pk`. Everything of one organization lives in the partition
//! named by its organization id, so a batch inside that partition is one transaction
//! per organization. Uniqueness comes from the document id: creating an id that exists answers 409.

mod activity;
mod commands;
mod docs;
mod holes;
mod identity;
mod library;
mod notes;
mod offline;
mod org_data;
mod org_reads;
mod participants;
mod pause;
mod privacy;
mod recordings;
mod refusals;
mod retention;
mod roster;
mod sites;
mod sticks;
mod terms;

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;

use azure_data_cosmos::clients::ContainerClient;
use azure_data_cosmos::options::{BatchReplaceOptions, Precondition};
use azure_data_cosmos::{
    AccountEndpoint, AccountReference, CosmosClient, FeedScope, Query, RoutingStrategy,
    TransactionalBatch,
};
use ck_protocol::{CommandAck, Event, EventKind, Heartbeat, StickId, Token};
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::activity::Activity;
use crate::commands::StoredCommand;
use crate::documentation::{DocFile, DocUpload};
use crate::enrol::{NewEnrolmentCode, Redemption};
use crate::judge::{JudgeKind, JudgeSubmission, SubmitEvent};
use crate::lock::Locked;
use crate::notes::OrganizerNote;
use crate::recordings::Recording;
use crate::retention::{Counts, DeletionRecord, RetentionSettings};
use crate::sites::SiteScope;
use crate::store::{
    ApprovedPause, BootSpan, BoundHandle, Contest, EventCursor, Hardware, Hole, Invitation,
    KeptEvent, Member, Membership, NewEvents, NewProfile, NewUser, OfflineSpan, Organization,
    ParticipantsRead, Profile, ProfileSummary, RefusalCounts, RefusalHour, Removal, Role,
    RoleChange, RosterName, Round, ScopedDoc, SeenHeartbeat, Stick, StickHardware, Store,
    StoreError, StoredEvent, TokenPurpose, User, Wallpaper,
};
use crate::terms::TermsAcceptance;

/// How a Hub signs in to Cosmos DB.
pub enum CosmosAuth {
    /// The managed identity of the Container App (the user-assigned one when `client_id` is set).
    ManagedIdentity { client_id: Option<String> },
    /// `az login` or `azd`, for a developer's machine.
    DeveloperTools,
    /// An account key. Only for the local emulator: the real account has keys switched off.
    #[cfg(feature = "cosmos-emulator")]
    Key(String),
}

/// Cosmos DB keeps asking for more attempts than one when two writers meet; this is how many the
/// store makes before it gives up and reports a failure.
const ATTEMPTS: usize = 8;

/// The longest document id Cosmos DB takes, in characters.
const MAX_ID_CHARS: usize = 255;

/// The partition and id the readiness probe reads. Nothing is ever kept there.
const HEALTH_PARTITION: &str = "health";
const HEALTH_ID: &str = "health";

/// The Hub calls the store from `spawn_blocking` threads, so the store owns a small runtime and
/// blocks on it. It must never be called from an async task.
pub struct CosmosStore {
    runtime: tokio::runtime::Runtime,
    container: ContainerClient,
    metrics: Arc<crate::Metrics>,
    judge_revisions: std::sync::Mutex<HashMap<String, u64>>,
    /// Numbers the commands this store queues, to keep those queued at the same instant in order.
    command_seq: std::sync::atomic::AtomicU64,
}

fn failed(error: impl std::fmt::Display) -> StoreError {
    StoreError(error.to_string())
}

fn micros(at: OffsetDateTime) -> i64 {
    i64::try_from(at.unix_timestamp_nanos() / 1000).expect("a time within the years 1700 to 2200")
}

fn from_micros(us: i64) -> Result<OffsetDateTime, StoreError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(us) * 1000).map_err(failed)
}

impl CosmosStore {
    /// Connects to `database`/`container` of the account at `endpoint`. `region` is the Azure
    /// region the Hub runs in, for example `West Europe`.
    pub fn connect(
        endpoint: &str,
        region: &str,
        database: &str,
        container: &str,
        auth: CosmosAuth,
    ) -> Result<Self, StoreError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(failed)?;
        let endpoint: AccountEndpoint = endpoint.parse().map_err(failed)?;
        let account = match auth {
            CosmosAuth::ManagedIdentity { client_id } => {
                let options = azure_identity::ManagedIdentityCredentialOptions {
                    user_assigned_id: client_id.map(azure_identity::UserAssignedId::ClientId),
                    ..Default::default()
                };
                let credential = azure_identity::ManagedIdentityCredential::new(Some(options))
                    .map_err(failed)?;
                AccountReference::with_credential(endpoint, credential)
            }
            CosmosAuth::DeveloperTools => {
                let credential =
                    azure_identity::DeveloperToolsCredential::new(None).map_err(failed)?;
                AccountReference::with_credential(endpoint, Arc::clone(&credential) as _)
            }
            #[cfg(feature = "cosmos-emulator")]
            CosmosAuth::Key(key) => AccountReference::with_authentication_key(
                endpoint,
                azure_core::credentials::Secret::from(key),
            ),
        };
        let strategy = RoutingStrategy::ProximityTo(region.to_owned().into());
        let container = runtime.block_on(async {
            let client = CosmosClient::builder()
                .build(account, strategy)
                .await
                .map_err(failed)?;
            client
                .database_client(database)
                .container_client(container, None)
                .await
                .map_err(failed)
        })?;
        Ok(Self {
            runtime,
            container,
            metrics: Arc::default(),
            judge_revisions: std::sync::Mutex::default(),
            command_seq: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// A client of the local emulator at `endpoint`, signed in with its key.
    #[cfg(feature = "cosmos-emulator")]
    async fn emulator_client(
        endpoint: &str,
        key: &str,
        region: &str,
    ) -> Result<CosmosClient, StoreError> {
        let endpoint: AccountEndpoint = endpoint.parse().map_err(failed)?;
        let account = AccountReference::with_authentication_key(
            endpoint,
            azure_core::credentials::Secret::from(key.to_owned()),
        );
        let strategy = RoutingStrategy::ProximityTo(region.to_owned().into());
        CosmosClient::builder()
            .build(account, strategy)
            .await
            .map_err(failed)
    }

    /// Makes the database and container of a local emulator, so a test starts from nothing.
    #[cfg(feature = "cosmos-emulator")]
    pub fn create_emulator_container(
        endpoint: &str,
        key: &str,
        region: &str,
        database: &str,
        container: &str,
    ) -> Result<(), StoreError> {
        use azure_data_cosmos::models::ContainerProperties;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(failed)?;
        runtime.block_on(async {
            let client = Self::emulator_client(endpoint, key, region).await?;
            // Both fail with 409 when they exist already, which is fine for a test run.
            let _ = client.create_database(database, None).await;
            let _ = client
                .database_client(database)
                .create_container(
                    ContainerProperties::new(container.to_owned(), "/pk".into()),
                    None,
                )
                .await;
            Ok(())
        })
    }

    /// Removes a container made by [`Self::create_emulator_container`], so a test run leaves
    /// nothing behind on the local emulator.
    ///
    /// # Errors
    /// [`StoreError`] when the emulator cannot be reached or refuses.
    #[cfg(feature = "cosmos-emulator")]
    pub fn delete_emulator_container(
        endpoint: &str,
        key: &str,
        region: &str,
        database: &str,
        container: &str,
    ) -> Result<(), StoreError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(failed)?;
        runtime.block_on(async {
            Self::emulator_client(endpoint, key, region)
                .await?
                .database_client(database)
                .container_client(container, None)
                .await
                .map_err(failed)?
                .delete(None)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }

    pub fn metrics(&self) -> Arc<crate::Metrics> {
        Arc::clone(&self.metrics)
    }

    fn failed_operation(&self, error: impl std::fmt::Display) -> StoreError {
        self.metrics.count(crate::metrics::Metric::StoreErrors);
        failed(error)
    }

    fn run<T>(
        &self,
        work: impl Future<Output = azure_data_cosmos::Result<T>>,
    ) -> Result<T, StoreError> {
        self.runtime
            .block_on(work)
            .map_err(|error| self.failed_operation(error))
    }

    /// The document and its `ETag`, or `None` when there is none.
    fn read<T: serde::de::DeserializeOwned>(
        &self,
        pk: &str,
        id: &str,
    ) -> Result<Option<(T, azure_core::http::Etag)>, StoreError> {
        // Cosmos refuses to look for an id longer than it can hold, with a 400: nothing of that
        // length is stored, so it is simply not found (a login with a huge name must be answered
        // as a wrong password, not as a failing store).
        if id.chars().count() > MAX_ID_CHARS {
            return Ok(None);
        }
        let read = self
            .runtime
            .block_on(self.container.read_item(pk.to_owned(), id, None));
        match read {
            Ok(response) => {
                let etag = response
                    .headers()
                    .etag()
                    .cloned()
                    .ok_or_else(|| self.failed_operation("Cosmos DB sent no ETag"))?;
                Ok(Some((
                    response
                        .into_model()
                        .map_err(|error| self.failed_operation(error))?,
                    etag,
                )))
            }
            Err(error) if error.status().is_not_found() => Ok(None),
            Err(error) => Err(self.failed_operation(error)),
        }
    }

    /// Runs `batch` in the partition. `Ok(false)` means another writer got there first (a
    /// precondition or a create that found the document), so the caller reads again.
    fn commit(&self, batch: TransactionalBatch) -> Result<bool, StoreError> {
        let response = self.run(self.container.execute_transactional_batch(batch, None))?;
        // 207 (multi-status) is a batch with a failing operation: nothing of it was applied, yet
        // `is_success` calls it a success, so only a plain 200 counts.
        Ok(response.status().status_code() == azure_core::http::StatusCode::Ok)
    }
}

/// What this store keeps for the boot of a stick. Id `boot:<stick>:<boot>`.
#[derive(Serialize, Deserialize)]
struct BootDoc {
    id: String,
    pk: String,
    seq: u64,
    first_us: i64,
    last_us: i64,
    stick: String,
    boot: String,
}

/// The latest heartbeat of a stick and how many there were. Id `hb:<stick>`.
#[derive(Serialize, Deserialize)]
struct LatestDoc {
    id: String,
    pk: String,
    /// So `delete_stick` finds it with the others.
    stick: String,
    received_us: i64,
    count: u64,
    heartbeat: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    devices_since_us: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<IpAddr>,
}

fn seen_heartbeat(doc: LatestDoc) -> Result<SeenHeartbeat, StoreError> {
    Ok(SeenHeartbeat {
        heartbeat: serde_json::from_value(doc.heartbeat).map_err(failed)?,
        network: doc.network,
        received_at: from_micros(doc.received_us)?,
        devices_since: doc.devices_since_us.map(from_micros).transpose()?,
        count: doc.count,
    })
}

/// Keep the clock anchored across repeats so a missing event eventually becomes visible.
fn device_claim_since(heartbeat: &Heartbeat, latest: Option<&LatestDoc>, at: i64) -> Option<i64> {
    let capability = ck_protocol::capability::DEVICES;
    if !heartbeat.capabilities.iter().any(|name| name == capability) {
        return None;
    }
    let previous = latest.filter(|doc| {
        doc.heartbeat["boot_id"].as_str() == Some(heartbeat.boot_id.as_str())
            && doc.heartbeat["devices_sha256"].as_str() == heartbeat.devices_sha256.as_deref()
            && doc.heartbeat["capabilities"]
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(capability)))
    });
    Some(previous.map_or(at, |doc| doc.devices_since_us.unwrap_or(doc.received_us)))
}

/// Only the masked address is retained, independently of the latest heartbeat snapshot.
#[derive(Serialize)]
struct HeartbeatNetworkDoc<'a> {
    id: String,
    pk: &'a str,
    stick: &'a StickId,
    received_us: i64,
    network: IpAddr,
}

/// One event. Id `ev:<stick>:<boot>:<seq as 20 digits>`, so a repeat is a 409. `ord` sorts the
/// events of a stick the way the other stores do: by when they came, then by id.
#[derive(Serialize, Deserialize)]
struct EventDoc {
    id: String,
    pk: String,
    stick: String,
    boot: String,
    seq: u64,
    received_us: i64,
    ord: String,
    integrity: Option<String>,
    /// Absent in an event stored before the Hub recorded it: unknown, which is not weak.
    #[serde(default)]
    online_keyed: Option<bool>,
    /// When the Hub stored it (a queued event keeps its older `received_us`), so a reader can ask for
    /// what is new. Absent in an event stored before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stored_us: Option<i64>,
    event: serde_json::Value,
}

/// `text` as a part of a document id. Cosmos refuses `/`, `\`, `?` and `#` in an id, and the Hub
/// takes them in an e-mail address or a boot id, so those (and a tab or line break, which it refuses
/// too) become `%XX`.
/// A `%` that two hexadecimal digits follow is written `%25`, so that two texts never share an id;
/// any other text, which is every ordinary address and boot id, is its own id part, as before.
fn id_part(text: &str) -> std::borrow::Cow<'_, str> {
    use std::fmt::Write;
    let hex = |c: Option<char>| c.is_some_and(|c| c.is_ascii_hexdigit());
    let mut out: Option<String> = None;
    for (at, c) in text.char_indices() {
        let escaped = match c {
            '/' | '\\' | '?' | '#' | '\t' | '\n' | '\r' => true,
            '%' => {
                let mut rest = text[at + 1..].chars();
                hex(rest.next()) && hex(rest.next())
            }
            _ => false,
        };
        if escaped {
            let out = out.get_or_insert_with(|| text[..at].to_owned());
            let mut bytes = [0; 4];
            for byte in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(out, "%{byte:02X}");
            }
        } else if let Some(out) = out.as_mut() {
            out.push(c);
        }
    }
    out.map_or(std::borrow::Cow::Borrowed(text), std::borrow::Cow::Owned)
}

/// `prefix`, `:` and `raw` as a document id, when that is within Cosmos's limit of 255 characters.
/// A longer one, which only a user-chosen text can make, is `prefix`, `-h:` and the SHA-256 of `raw`
/// in hexadecimal: an id that short never moves, and a longer one could never have been stored.
/// `suffix` (a fixed tail, such as a sequence number) is kept out of the hash and counted.
fn hashed_id(prefix: &str, raw: &str, suffix: &str) -> String {
    let id = format!("{prefix}:{}{suffix}", id_part(raw));
    if id.chars().count() <= MAX_ID_CHARS {
        id
    } else {
        format!(
            "{prefix}-h:{}{suffix}",
            ck_crypto::sha256_hex(raw.as_bytes())
        )
    }
}

fn boot_id(stick: &StickId, boot: &str) -> String {
    hashed_id(&format!("boot:{}", stick.as_str()), boot, "")
}

fn latest_id(stick: &StickId) -> String {
    format!("hb:{}", stick.as_str())
}

fn heartbeat_network_id(stick: &StickId, boot: &str, seq: u64) -> String {
    hashed_id(&format!("hb-net:{stick}"), boot, &format!(":{seq}"))
}

#[cfg(test)]
#[test]
fn heartbeat_network_ids_escape_and_bound_legacy_boot_ids() {
    let stick = StickId::parse("stick-a").expect("id");
    let slash = heartbeat_network_id(&stick, "boot/1", 1);
    assert_eq!(slash, "hb-net:stick-a:boot%2F1:1");
    assert_ne!(slash, heartbeat_network_id(&stick, "boot%2F1", 1));
    let long = "legacy/".repeat(60);
    let first = heartbeat_network_id(&stick, &long, 1);
    assert!(first.starts_with("hb-net:"));
    assert!(first.chars().count() <= MAX_ID_CHARS);
    assert_ne!(first, heartbeat_network_id(&stick, &long, 2));
}

fn event_id(stick: &StickId, boot: &str, seq: u64) -> String {
    hashed_id(
        &format!("ev:{}", stick.as_str()),
        boot,
        &format!(":{seq:020}"),
    )
}

/// What the list kept of a stick's events, as one text ([`crate::kept_events::StickHistory::to_fold`]).
/// Id `fold:<stick>`. A text, not nested JSON: its keys are many and Cosmos would index each one.
#[derive(Serialize, Deserialize)]
struct FoldDoc {
    id: String,
    pk: String,
    /// So `delete_stick` finds it with the others.
    stick: String,
    fold: String,
}

fn fold_id(stick: &StickId) -> String {
    format!("fold:{}", stick.as_str())
}

fn stored_event(doc: EventDoc) -> Result<StoredEvent, StoreError> {
    // An event stored before #314 has no record either way; it must not read as a weak match.
    // Its `integrity` still tells an offline-keyed or cloned one apart.
    let online_keyed = doc
        .online_keyed
        .unwrap_or_else(|| !crate::stick_sessions::weak_event(doc.integrity.as_deref()));
    Ok(StoredEvent {
        received_at: from_micros(doc.received_us)?,
        event: serde_json::from_value(doc.event).map_err(failed)?,
        integrity: doc.integrity,
        online_keyed,
    })
}

impl CosmosStore {
    fn events_of(
        &self,
        organization: &str,
        stick: &StickId,
        extra: &str,
        boot: Option<&str>,
        // With a limit the newest events are returned, newest first.
        top: Option<u32>,
    ) -> Result<Vec<EventDoc>, StoreError> {
        let text = format!(
            "SELECT {} * FROM c WHERE c.pk = @pk AND c.stick = @stick{extra} ORDER BY c.ord {}",
            top.map_or_else(String::new, |limit| format!("TOP {limit}")),
            if top.is_some() { "DESC" } else { "ASC" },
        );
        let mut query = Query::from(text)
            .with_parameter("@pk", organization)
            .and_then(|q| q.with_parameter("@stick", stick.as_str()))
            .map_err(failed)?;
        if let Some(boot) = boot {
            query = query.with_parameter("@boot", boot).map_err(failed)?;
        }
        self.runtime.block_on(async {
            let mut pages = self
                .container
                .query_items::<EventDoc>(query, FeedScope::partition(organization.to_owned()), None)
                .await
                .map_err(failed)?;
            let mut found = Vec::new();
            while let Some(doc) = pages.try_next().await.map_err(failed)? {
                found.push(doc);
            }
            Ok(found)
        })
    }
}

impl CosmosStore {
    /// The events the Hub stored after `after` (microseconds), in the order of `events_of`.
    fn events_after(
        &self,
        organization: &str,
        stick: &StickId,
        after: i64,
    ) -> Result<Vec<EventDoc>, StoreError> {
        let query = Query::from(
            "SELECT * FROM c WHERE c.pk = @pk AND c.stick = @stick AND STARTSWITH(c.id, 'ev:') \
             AND c.stored_us > @after ORDER BY c.ord ASC",
        )
        .with_parameter("@pk", organization)
        .and_then(|q| q.with_parameter("@stick", stick.as_str()))
        .and_then(|q| q.with_parameter("@after", after))
        .map_err(failed)?;
        self.runtime.block_on(async {
            let mut pages = self
                .container
                .query_items::<EventDoc>(query, FeedScope::partition(organization.to_owned()), None)
                .await
                .map_err(failed)?;
            let mut found = Vec::new();
            while let Some(doc) = pages.try_next().await.map_err(failed)? {
                found.push(doc);
            }
            Ok(found)
        })
    }
}

impl Store for CosmosStore {
    fn commit_stick_sessions(
        &self,
        organization: &str,
        stick: &Stick,
        next: &crate::StickSessions,
    ) -> Result<bool, StoreError> {
        self.x_commit_stick_sessions(organization, stick, next)
    }

    fn saw_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let id = boot_id(stick, boot);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<BootDoc>(organization, &id)? else {
                return Ok(());
            };
            doc.first_us = doc.first_us.min(micros(at));
            doc.last_us = doc.last_us.max(micros(at));
            let batch = TransactionalBatch::new(organization.to_owned()).replace_item(
                id.clone(),
                &doc,
                Some(
                    BatchReplaceOptions::default().with_precondition(Precondition::if_match(etag)),
                ),
            );
            if self.commit(batch.map_err(failed)?)? {
                return Ok(());
            }
        }
        Err(failed(
            "the boot could not be updated: too many writers at once",
        ))
    }

    fn record_heartbeat_from(
        &self,
        organization: &str,
        heartbeat: Heartbeat,
        received_at: OffsetDateTime,
        network: Option<IpAddr>,
        queued: bool,
    ) -> Result<Option<u64>, StoreError> {
        let stick = &heartbeat.stick_id;
        let boot_key = boot_id(stick, &heartbeat.boot_id);
        let latest_key = latest_id(stick);
        let at = micros(received_at);
        let json = serde_json::to_value(&heartbeat).map_err(failed)?;
        let network = network.map(|network| HeartbeatNetworkDoc {
            id: heartbeat_network_id(stick, &heartbeat.boot_id, heartbeat.seq),
            pk: organization,
            stick,
            received_us: at,
            network,
        });
        for _ in 0..ATTEMPTS {
            let boot = self.read::<BootDoc>(organization, &boot_key)?;
            let latest = self.read::<LatestDoc>(organization, &latest_key)?;
            if let Some((doc, _)) = &boot
                && doc.seq >= heartbeat.seq
            {
                // The queue can bring a different receipt late. A retry of the same sequence
                // cannot create a second observation or overwrite the one the Hub already kept.
                if queued && let Some(network) = &network {
                    self.create_doc(organization, &network.id, network)?;
                }
                return Ok(Some(doc.seq));
            }
            // Queued heartbeats do not come in the order of their times.
            let new_boot = BootDoc {
                id: boot_key.clone(),
                pk: organization.to_owned(),
                seq: heartbeat.seq,
                first_us: boot.as_ref().map_or(at, |(doc, _)| doc.first_us.min(at)),
                last_us: boot.as_ref().map_or(at, |(doc, _)| doc.last_us.max(at)),
                stick: stick.as_str().to_owned(),
                boot: heartbeat.boot_id.clone(),
            };
            // A queued heartbeat of an earlier boot is counted but does not replace a later one.
            let new_latest = match &latest {
                Some((doc, _)) if doc.received_us > at => LatestDoc {
                    count: doc.count + 1,
                    id: doc.id.clone(),
                    pk: doc.pk.clone(),
                    stick: stick.as_str().to_owned(),
                    received_us: doc.received_us,
                    heartbeat: doc.heartbeat.clone(),
                    devices_since_us: doc.devices_since_us,
                    network: doc.network,
                },
                _ => LatestDoc {
                    id: latest_key.clone(),
                    pk: organization.to_owned(),
                    stick: stick.as_str().to_owned(),
                    received_us: latest
                        .as_ref()
                        .map_or(at, |(doc, _)| doc.received_us.max(at)),
                    count: latest.as_ref().map_or(0, |(doc, _)| doc.count) + 1,
                    heartbeat: json.clone(),
                    devices_since_us: device_claim_since(
                        &heartbeat,
                        latest.as_ref().map(|(doc, _)| doc),
                        at,
                    ),
                    network: network.as_ref().map(|entry| entry.network),
                },
            };
            let mut batch = TransactionalBatch::new(organization.to_owned());
            // Each document is created when it is new, or replaced only if nobody changed it
            // since it was read: that is what makes two writers of one stick safe.
            batch = match boot {
                Some((_, etag)) => batch.replace_item(
                    boot_key.clone(),
                    &new_boot,
                    Some(
                        BatchReplaceOptions::default()
                            .with_precondition(Precondition::if_match(etag)),
                    ),
                ),
                None => batch.create_item(&new_boot),
            }
            .map_err(failed)?;
            batch = match latest {
                Some((_, etag)) => batch.replace_item(
                    latest_key.clone(),
                    &new_latest,
                    Some(
                        BatchReplaceOptions::default()
                            .with_precondition(Precondition::if_match(etag)),
                    ),
                ),
                None => batch.create_item(&new_latest),
            }
            .map_err(failed)?;
            if let Some(network) = &network {
                // Retention can remove the boot counter before sweeping older network receipts.
                batch = batch.upsert_item(network, None).map_err(failed)?;
            }
            if self.commit(batch)? {
                return Ok(None);
            }
        }
        Err(failed(
            "the heartbeat could not be recorded: too many writers at once",
        ))
    }

    fn heartbeat_networks(
        &self,
        organization: &str,
        stick: &StickId,
        start: OffsetDateTime,
        end: OffsetDateTime,
    ) -> Result<Vec<IpAddr>, StoreError> {
        let receipts = self.query_docs::<serde_json::Value>(
            organization,
            "SELECT TOP 5000 c.network, c.received_us FROM c WHERE c.pk = @pk AND c.stick = @stick \
             AND STARTSWITH(c.id, 'hb-net:') AND c.received_us >= @start AND c.received_us < @end \
             ORDER BY c.received_us",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
                ("@start", micros(start).into()),
                ("@end", micros(end).into()),
            ],
        )?;
        Ok(receipts
            .iter()
            .filter_map(|receipt| receipt["network"].as_str()?.parse().ok())
            .collect())
    }

    fn last_heartbeat(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Option<SeenHeartbeat>, StoreError> {
        self.read::<LatestDoc>(organization, &latest_id(stick))?
            .map(|(doc, _)| seen_heartbeat(doc))
            .transpose()
    }

    fn last_heartbeats(
        &self,
        organization: &str,
    ) -> Result<HashMap<StickId, SeenHeartbeat>, StoreError> {
        self.x_last_heartbeats(organization)
    }

    fn sticks_with_events_since(
        &self,
        organization: &str,
        stored_after: i64,
    ) -> Result<HashMap<StickId, NewEvents>, StoreError> {
        self.x_sticks_with_events_since(organization, stored_after)
    }

    fn events_since(
        &self,
        organization: &str,
        stick: &StickId,
        stored_after: Option<i64>,
    ) -> Result<Vec<KeptEvent>, StoreError> {
        let docs = match stored_after {
            None => self.events_of(
                organization,
                stick,
                " AND STARTSWITH(c.id, 'ev:')",
                None,
                None,
            )?,
            Some(after) => self.events_after(organization, stick, after)?,
        };
        docs.into_iter()
            .map(|doc| {
                let (ord, stored_us) = (doc.ord.clone(), doc.stored_us);
                Ok(KeptEvent {
                    ord,
                    stored_us,
                    event: stored_event(doc)?,
                })
            })
            .collect()
    }

    fn stick_fold(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Option<String>, StoreError> {
        Ok(self
            .read::<FoldDoc>(organization, &fold_id(stick))?
            .map(|(doc, _)| doc.fold))
    }

    fn put_stick_fold(
        &self,
        organization: &str,
        stick: &StickId,
        fold: &str,
    ) -> Result<(), StoreError> {
        let id = fold_id(stick);
        let doc = FoldDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            stick: stick.as_str().to_owned(),
            fold: fold.to_owned(),
        };
        self.upsert_doc(organization, &id, &doc)
    }

    fn delete_stick_fold(&self, organization: &str, stick: &StickId) -> Result<(), StoreError> {
        self.delete_doc(organization, &fold_id(stick)).map(|_| ())
    }

    fn holes_of_sticks(
        &self,
        organization: &str,
    ) -> Result<HashMap<StickId, Vec<Hole>>, StoreError> {
        self.x_holes_of_sticks(organization)
    }

    fn boot_spans_of_sticks(
        &self,
        organization: &str,
        heard_since: OffsetDateTime,
    ) -> Result<HashMap<StickId, Vec<BootSpan>>, StoreError> {
        self.x_boot_spans_of_sticks(organization, heard_since)
    }

    fn boot_spans(
        &self,
        organization: &str,
        stick: &StickId,
        heard_since: OffsetDateTime,
    ) -> Result<Vec<BootSpan>, StoreError> {
        let query = Query::from(
            "SELECT * FROM c WHERE c.pk = @pk AND c.stick = @stick AND STARTSWITH(c.id, 'boot:') \
             AND c.last_us >= @since",
        )
        .with_parameter("@pk", organization)
        .and_then(|q| q.with_parameter("@stick", stick.as_str()))
        .and_then(|q| q.with_parameter("@since", micros(heard_since)))
        .map_err(failed)?;
        let docs: Vec<BootDoc> = self.runtime.block_on(async {
            let mut pages = self
                .container
                .query_items::<BootDoc>(query, FeedScope::partition(organization.to_owned()), None)
                .await
                .map_err(failed)?;
            let mut found = Vec::new();
            while let Some(doc) = pages.try_next().await.map_err(failed)? {
                found.push(doc);
            }
            Ok::<_, StoreError>(found)
        })?;
        docs.into_iter()
            .map(|doc| {
                Ok(BootSpan {
                    boot_id: doc.boot,
                    first_seen: from_micros(doc.first_us)?,
                    last_seen: from_micros(doc.last_us)?,
                })
            })
            .collect()
    }

    fn heartbeat_seq_of_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
    ) -> Result<Option<u64>, StoreError> {
        Ok(self
            .read::<BootDoc>(organization, &boot_id(stick, boot))?
            .map(|(doc, _)| doc.seq))
    }

    fn append_event(
        &self,
        organization: &str,
        event: Event,
        received_at: OffsetDateTime,
        integrity: Option<String>,
        online_keyed: bool,
    ) -> Result<bool, StoreError> {
        let id = event_id(&event.stick_id, &event.boot_id, event.seq);
        let at = micros(received_at);
        let doc = EventDoc {
            ord: format!("{at:020}:{id}"),
            id: id.clone(),
            pk: organization.to_owned(),
            stick: event.stick_id.as_str().to_owned(),
            boot: event.boot_id.clone(),
            seq: event.seq,
            received_us: at,
            integrity,
            online_keyed: Some(online_keyed),
            stored_us: Some(micros(OffsetDateTime::now_utc())),
            event: serde_json::to_value(&event).map_err(failed)?,
        };
        let created = self.runtime.block_on(self.container.create_item(
            organization.to_owned(),
            &id,
            &doc,
            None,
        ));
        match created {
            Ok(_) => Ok(true),
            // The same stick, boot and sequence is kept once; the first copy stays.
            Err(error) if error.status().is_conflict() => Ok(false),
            Err(error) => Err(self.failed_operation(error)),
        }
    }

    fn last_event_of_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
    ) -> Result<Option<StoredEvent>, StoreError> {
        // The highest sequence of a boot, whatever order the events came in.
        let query = Query::from(
            "SELECT TOP 1 * FROM c WHERE c.pk = @pk AND c.stick = @stick AND c.boot = @boot \
             AND STARTSWITH(c.id, 'ev:') ORDER BY c.seq DESC",
        )
        .with_parameter("@pk", organization)
        .and_then(|q| q.with_parameter("@stick", stick.as_str()))
        .and_then(|q| q.with_parameter("@boot", boot))
        .map_err(failed)?;
        let found: Option<EventDoc> = self.runtime.block_on(async {
            let mut pages = self
                .container
                .query_items::<EventDoc>(query, FeedScope::partition(organization.to_owned()), None)
                .await
                .map_err(failed)?;
            pages.try_next().await.map_err(failed)
        })?;
        found.map(stored_event).transpose()
    }

    fn event_count(&self, organization: &str, stick: &StickId) -> Result<u64, StoreError> {
        let query = Query::from(
            "SELECT VALUE COUNT(1) FROM c WHERE c.pk = @pk AND c.stick = @stick \
             AND STARTSWITH(c.id, 'ev:')",
        )
        .with_parameter("@pk", organization)
        .and_then(|q| q.with_parameter("@stick", stick.as_str()))
        .map_err(failed)?;
        let count: Option<u64> = self.runtime.block_on(async {
            let mut pages = self
                .container
                .query_items::<u64>(query, FeedScope::partition(organization.to_owned()), None)
                .await
                .map_err(failed)?;
            pages.try_next().await.map_err(failed)
        })?;
        Ok(count.unwrap_or(0))
    }

    fn event_cursor(&self, organization: &str, stick: &StickId) -> Result<EventCursor, StoreError> {
        let len = self.event_count(organization, stick)?;
        if len == 0 {
            return Ok(EventCursor { len: 0, last: None });
        }
        let last = self
            .events_of(
                organization,
                stick,
                " AND STARTSWITH(c.id, 'ev:')",
                None,
                Some(1),
            )?
            .into_iter()
            .next()
            .map(|doc| -> Result<_, StoreError> {
                Ok((
                    doc.boot,
                    doc.seq,
                    from_micros(doc.received_us)?.unix_timestamp_nanos(),
                ))
            })
            .transpose()?;
        Ok(EventCursor { len, last })
    }

    fn events_of_kinds(
        &self,
        organization: &str,
        stick: &StickId,
        kinds: &[EventKind],
    ) -> Result<Vec<StoredEvent>, StoreError> {
        // The names come from the enum, never from a request, so they are safe to put in the text.
        let names = kinds
            .iter()
            .filter_map(|kind| serde_json::to_value(kind).ok())
            .filter_map(|name| name.as_str().map(|name| format!("'{name}'")))
            .collect::<Vec<_>>()
            .join(", ");
        self.events_of(
            organization,
            stick,
            &format!(" AND STARTSWITH(c.id, 'ev:') AND c.event.kind IN ({names})"),
            None,
            None,
        )?
        .into_iter()
        .map(stored_event)
        .collect()
    }

    fn boot_first_seen(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<HashMap<String, OffsetDateTime>, StoreError> {
        #[derive(serde::Deserialize)]
        struct Row {
            boot: String,
            first: i64,
        }
        self.query_docs::<Row>(
            organization,
            "SELECT c.boot AS boot, MIN(c.received_us) AS first FROM c WHERE c.pk = @pk \
             AND c.stick = @stick AND STARTSWITH(c.id, 'ev:') GROUP BY c.boot",
            &[
                ("@pk", organization.into()),
                ("@stick", stick.as_str().into()),
            ],
        )?
        .into_iter()
        .map(|row| Ok((row.boot, from_micros(row.first)?)))
        .collect()
    }

    fn roster_events(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        self.events_of(
            organization,
            stick,
            " AND c.event.kind IN ('login', 'submission')",
            None,
            None,
        )?
        .into_iter()
        .map(stored_event)
        .collect()
    }

    fn bound_handle(
        &self,
        organization: &str,
        stick: &StickId,
        contest: &str,
        round: Round,
        first: Option<&BoundHandle>,
    ) -> Result<Option<BoundHandle>, StoreError> {
        self.x_bound_handle(organization, stick, contest, round, first)
    }

    fn events(&self, organization: &str, stick: &StickId) -> Result<Vec<StoredEvent>, StoreError> {
        self.events_of(
            organization,
            stick,
            " AND STARTSWITH(c.id, 'ev:')",
            None,
            None,
        )?
        .into_iter()
        .map(stored_event)
        .collect()
    }

    fn device_events(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        // Each report can be 160 KiB, so only the newest ones are read.
        let mut newest = self.events_of(
            organization,
            stick,
            " AND c.event.kind = 'devices'",
            None,
            Some(crate::device_inventory::MAX_DEVICE_REPORTS),
        )?;
        // The boot report lists what was present at boot, so a flood of change reports must not trim it.
        let boots = self.events_of(
            organization,
            stick,
            " AND c.event.kind = 'devices' AND c.event.payload.trigger = 'boot'",
            None,
            Some(crate::device_inventory::MAX_BOOT_REPORTS),
        )?;
        let known: std::collections::HashSet<_> = newest.iter().map(|doc| doc.id.clone()).collect();
        newest.extend(boots.into_iter().filter(|doc| !known.contains(&doc.id)));
        newest.sort_by(|a, b| a.ord.cmp(&b.ord));
        newest.into_iter().map(stored_event).collect()
    }

    fn add_judge_submissions(
        &self,
        organization: &str,
        judge: &str,
        submissions: &[JudgeSubmission],
        received_at: OffsetDateTime,
    ) -> Result<usize, StoreError> {
        self.x_add_judge_submissions(organization, judge, submissions, received_at)
    }

    fn judge_revision(&self, organization: &str) -> Result<u64, StoreError> {
        Ok(self
            .judge_revisions
            .locked()
            .get(organization)
            .copied()
            .unwrap_or(0))
    }

    fn judge_submissions(
        &self,
        organization: &str,
        judge: &str,
        contest_id: u64,
    ) -> Result<Vec<JudgeSubmission>, StoreError> {
        self.x_judge_submissions(organization, judge, contest_id)
    }

    fn put_participants_read(
        &self,
        organization: &str,
        read: &ParticipantsRead,
    ) -> Result<(), StoreError> {
        self.x_put_participants_read(organization, read)
    }

    fn participants_read(
        &self,
        organization: &str,
        judge: JudgeKind,
        contest_id: u64,
    ) -> Result<Option<ParticipantsRead>, StoreError> {
        self.x_participants_read(organization, judge, contest_id)
    }

    fn submission_events(&self, organization: &str) -> Result<Vec<SubmitEvent>, StoreError> {
        self.x_submission_events(organization)
    }

    fn create_user(&self, user: NewUser) -> Result<Option<User>, StoreError> {
        self.x_create_user(user)
    }

    fn user_by_email(&self, email: &str) -> Result<Option<User>, StoreError> {
        self.x_user_by_email(email)
    }

    fn user(&self, id: &str) -> Result<Option<User>, StoreError> {
        self.x_user(id)
    }

    fn create_organization_with_data_key(
        &self,
        slug: &str,
        name: &str,
        data_key: Option<&crate::OrganizationDataKey>,
    ) -> Result<Option<Organization>, StoreError> {
        self.x_create_organization(slug, name, data_key)
    }

    fn organization_data_key(
        &self,
        organization: &str,
    ) -> Result<Option<crate::OrganizationDataKey>, StoreError> {
        self.x_organization_data_key(organization)
    }

    fn set_organization_data_key_if_missing(
        &self,
        organization: &str,
        key: &crate::OrganizationDataKey,
    ) -> Result<crate::OrganizationDataKey, StoreError> {
        self.x_set_organization_data_key_if_missing(organization, key)
    }

    fn ping(&self) -> Result<(), StoreError> {
        // A point read of an id nobody writes: "not found" is an answer, so the database is up.
        self.read::<serde_json::Value>(HEALTH_PARTITION, HEALTH_ID)
            .map(|_| ())
    }

    fn ensure_organization(&self, slug: &str, name: &str) -> Result<Organization, StoreError> {
        self.x_ensure_organization(slug, name)
    }

    fn organization_by_slug(&self, slug: &str) -> Result<Option<Organization>, StoreError> {
        self.x_organization_by_slug(slug)
    }

    fn add_member(
        &self,
        organization_id: &str,
        user_id: &str,
        role: Role,
    ) -> Result<bool, StoreError> {
        self.x_add_member(organization_id, user_id, role)
    }

    fn membership(&self, organization_id: &str, user_id: &str) -> Result<Option<Role>, StoreError> {
        self.x_membership(organization_id, user_id)
    }

    fn memberships(&self, user_id: &str) -> Result<Vec<Membership>, StoreError> {
        self.x_memberships(user_id)
    }

    fn create_session(
        &self,
        token_hash: &str,
        user_id: &str,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_create_session(token_hash, user_id, expires_at)
    }

    fn session(&self, token_hash: &str) -> Result<Option<(String, OffsetDateTime)>, StoreError> {
        self.x_session(token_hash)
    }

    fn delete_session(&self, token_hash: &str) -> Result<(), StoreError> {
        self.x_delete_session(token_hash)
    }

    fn delete_expired_sessions(&self, now: OffsetDateTime) -> Result<(), StoreError> {
        self.x_delete_expired_sessions(now)
    }

    fn mark_email_verified(&self, user_id: &str, at: OffsetDateTime) -> Result<(), StoreError> {
        self.x_mark_email_verified(user_id, at)
    }

    fn set_password_hash(&self, user_id: &str, password_hash: &str) -> Result<(), StoreError> {
        self.x_set_password_hash(user_id, password_hash)
    }

    fn delete_sessions_of(&self, user_id: &str) -> Result<(), StoreError> {
        self.x_delete_sessions_of(user_id)
    }

    fn put_email_token(
        &self,
        token_hash: &str,
        user_id: &str,
        purpose: TokenPurpose,
        expires_at: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_put_email_token(token_hash, user_id, purpose, expires_at)
    }

    fn take_email_token(
        &self,
        token_hash: &str,
        purpose: TokenPurpose,
        now: OffsetDateTime,
    ) -> Result<Option<String>, StoreError> {
        self.x_take_email_token(token_hash, purpose, now)
    }

    fn delete_expired_email_tokens(&self, now: OffsetDateTime) -> Result<(), StoreError> {
        self.x_delete_expired_email_tokens(now)
    }

    fn delete_unverified_users_before(&self, before: OffsetDateTime) -> Result<(), StoreError> {
        self.x_delete_unverified_users_before(before)
    }

    fn delete_stale_pending_users_before(
        &self,
        before: OffsetDateTime,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_delete_stale_pending_users_before(before, now)
    }

    fn put_invitation(
        &self,
        organization_id: &str,
        email: &str,
        role: Role,
        token_hash: &str,
        invited_by: Option<&str>,
        expires_at: OffsetDateTime,
    ) -> Result<Invitation, StoreError> {
        self.x_put_invitation(
            organization_id,
            email,
            role,
            token_hash,
            invited_by,
            expires_at,
        )
    }

    fn invitation_for_token(&self, token_hash: &str) -> Result<Option<Invitation>, StoreError> {
        self.x_invitation_for_token(token_hash)
    }

    fn take_invitation(
        &self,
        token_hash: &str,
        now: OffsetDateTime,
    ) -> Result<Option<Invitation>, StoreError> {
        self.x_take_invitation(token_hash, now)
    }

    fn invitations_of(&self, organization_id: &str) -> Result<Vec<Invitation>, StoreError> {
        self.x_invitations_of(organization_id)
    }

    fn delete_invitation(&self, organization_id: &str, id: &str) -> Result<bool, StoreError> {
        self.x_delete_invitation(organization_id, id)
    }

    fn delete_expired_invitations(&self, now: OffsetDateTime) -> Result<(), StoreError> {
        self.x_delete_expired_invitations(now)
    }

    fn members_of(&self, organization_id: &str) -> Result<Vec<Member>, StoreError> {
        self.x_members_of(organization_id)
    }

    fn remove_member(&self, organization_id: &str, user_id: &str) -> Result<Removal, StoreError> {
        self.x_remove_member(organization_id, user_id)
    }

    fn set_member_role(
        &self,
        organization_id: &str,
        user_id: &str,
        role: Role,
    ) -> Result<RoleChange, StoreError> {
        self.x_set_member_role(organization_id, user_id, role)
    }

    fn approve_user(&self, user_id: &str) -> Result<(), StoreError> {
        self.x_approve_user(user_id)
    }

    fn set_totp(&self, user_id: &str, sealed: Option<&str>) -> Result<(), StoreError> {
        self.x_set_totp(user_id, sealed)
    }

    fn pending_users(&self) -> Result<Vec<User>, StoreError> {
        self.x_pending_users()
    }

    fn open_invitations_for(
        &self,
        email: &str,
        now: OffsetDateTime,
    ) -> Result<Vec<Invitation>, StoreError> {
        self.x_open_invitations_for(email, now)
    }

    fn set_staff(&self, user_id: &str, staff: bool) -> Result<(), StoreError> {
        self.x_set_staff(user_id, staff)
    }

    fn open_offline(&self, organization: &str, span: &OfflineSpan) -> Result<bool, StoreError> {
        self.x_open_offline(organization, span)
    }

    fn close_offline(
        &self,
        organization: &str,
        stick: &StickId,
        to: OffsetDateTime,
        hub_outage: bool,
    ) -> Result<Option<OfflineSpan>, StoreError> {
        self.x_close_offline(organization, stick, to, hub_outage)
    }

    fn offline_spans(
        &self,
        organization: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<OfflineSpan>, StoreError> {
        self.x_offline_spans(organization, since)
    }

    fn open_offline_spans(&self, organization: &str) -> Result<Vec<OfflineSpan>, StoreError> {
        self.x_open_offline_spans(organization)
    }

    fn add_pause(&self, organization: &str, pause: &ApprovedPause) -> Result<bool, StoreError> {
        self.x_add_pause(organization, pause)
    }

    fn end_pause(
        &self,
        organization: &str,
        stick: &StickId,
        at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_end_pause(organization, stick, at)
    }

    fn pauses(
        &self,
        organization: &str,
        since: OffsetDateTime,
    ) -> Result<Vec<ApprovedPause>, StoreError> {
        self.x_pauses(organization, since)
    }

    fn delete_offline_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_delete_offline_before(organization, before)
    }

    fn add_hole(&self, organization: &str, hole: &Hole) -> Result<bool, StoreError> {
        self.x_add_hole(organization, hole)
    }

    fn replace_hole(
        &self,
        organization: &str,
        seen: &Hole,
        hole: &Hole,
    ) -> Result<bool, StoreError> {
        self.x_replace_hole(organization, seen, hole)
    }

    fn holes(
        &self,
        organization: &str,
        stick: &StickId,
        open_only: bool,
    ) -> Result<Vec<Hole>, StoreError> {
        self.x_holes(organization, stick, open_only)
    }

    fn event_of_boot(
        &self,
        organization: &str,
        stick: &StickId,
        boot: &str,
        seq: u64,
    ) -> Result<Option<StoredEvent>, StoreError> {
        self.read::<EventDoc>(organization, &event_id(stick, boot, seq))?
            .map(|(doc, _)| stored_event(doc))
            .transpose()
    }

    fn organizations(&self) -> Result<Vec<Organization>, StoreError> {
        self.x_organizations()
    }

    fn add_stick(&self, organization: &str, stick: Stick) -> Result<bool, StoreError> {
        self.x_add_stick(organization, &stick)
    }

    fn retire_stick(
        &self,
        organization: &str,
        id: &StickId,
        file: Option<&Stick>,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_retire_stick(organization, id, file, now)
    }

    fn record_hardware_write(
        &self,
        organization: &str,
        hardware: &Hardware,
        stick: Option<&StickId>,
        now: OffsetDateTime,
    ) -> Result<u32, StoreError> {
        self.x_record_hardware_write(organization, hardware, stick, now)
    }

    fn hardware(&self, organization: &str) -> Result<Vec<StickHardware>, StoreError> {
        self.x_hardware(organization)
    }

    fn record_expected_config(
        &self,
        organization: &str,
        stick: &StickId,
        sha256: &str,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_record_expected_config(organization, stick, sha256, now)
    }

    fn expected_configs(&self, organization: &str) -> Result<Vec<(StickId, String)>, StoreError> {
        self.x_expected_configs(organization)
    }

    fn archive_stick(
        &self,
        organization: &str,
        id: &StickId,
        file: Option<&Stick>,
        now: OffsetDateTime,
        delete_after: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_archive_stick(organization, id, file, now, delete_after)
    }

    fn restore_stick(&self, organization: &str, id: &StickId) -> Result<bool, StoreError> {
        self.x_restore_stick(organization, id)
    }

    fn sticks_due_for_deletion(
        &self,
        organization: &str,
        now: OffsetDateTime,
    ) -> Result<Vec<StickId>, StoreError> {
        self.x_sticks_due_for_deletion(organization, now)
    }

    fn delete_stick(
        &self,
        organization: &str,
        id: &StickId,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_delete_stick(organization, id, now)
    }

    fn add_refusals(
        &self,
        organization: &str,
        stick: &StickId,
        hour: OffsetDateTime,
        counts: RefusalCounts,
    ) -> Result<(), StoreError> {
        self.x_add_refusals(organization, stick, hour, counts)
    }

    fn refusals(
        &self,
        organization: &str,
        stick: &StickId,
        since: OffsetDateTime,
    ) -> Result<Vec<RefusalHour>, StoreError> {
        self.x_refusals(organization, stick, since)
    }

    fn delete_refusals_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_delete_refusals_before(organization, before)
    }

    fn stick(&self, id: &StickId) -> Result<Option<(String, Stick)>, StoreError> {
        self.x_stick(id)
    }

    fn sticks(&self, organization: &str) -> Result<Vec<Stick>, StoreError> {
        self.x_sticks(organization)
    }

    fn put_profile(
        &self,
        organization: &str,
        profile: NewProfile,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_put_profile(organization, profile, now)
    }

    fn profiles(&self, organization: &str) -> Result<Vec<ProfileSummary>, StoreError> {
        self.x_profiles(organization)
    }

    fn profile(&self, organization: &str, id: &str) -> Result<Option<Profile>, StoreError> {
        self.x_profile(organization, id)
    }

    fn profile_wallpaper(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Wallpaper>, StoreError> {
        self.x_profile_wallpaper(organization, id)
    }

    fn delete_profile(&self, organization: &str, id: &str) -> Result<bool, StoreError> {
        self.x_delete_profile(organization, id)
    }

    fn doc_upload(&self, org: &str, id: &str) -> Result<Option<DocUpload>, StoreError> {
        self.x_doc_upload(org, id)
    }

    fn doc_uploads(&self, org: &str) -> Result<Vec<DocUpload>, StoreError> {
        self.x_doc_uploads(org)
    }

    fn reserve_doc(&self, org: &str, upload: &DocUpload) -> Result<Option<DocUpload>, StoreError> {
        self.x_reserve_doc(org, upload)
    }

    fn publish_doc(
        &self,
        org: &str,
        upload: &DocUpload,
        sha: &str,
    ) -> Result<Option<DocUpload>, StoreError> {
        self.x_publish_doc(org, upload, sha)
    }

    fn forget_doc(&self, org: &str, upload: &DocUpload) -> Result<bool, StoreError> {
        self.x_forget_doc(org, upload)
    }

    fn contest_docs(&self, org: &str, contest: &str) -> Result<Option<Vec<DocFile>>, StoreError> {
        self.x_contest_docs(org, contest)
    }

    fn save_contest_docs(
        &self,
        org: &str,
        contest: &str,
        files: &[DocFile],
    ) -> Result<bool, StoreError> {
        self.x_save_contest_docs(org, contest, files)
    }

    fn contest_names(&self, org: &str, contest: &str) -> Result<Vec<RosterName>, StoreError> {
        self.x_contest_names(org, contest)
    }

    fn save_contest_names(
        &self,
        org: &str,
        contest: &str,
        names: &[RosterName],
    ) -> Result<bool, StoreError> {
        self.x_save_contest_names(org, contest, names)
    }

    fn put_contest(&self, organization: &str, contest: &Contest) -> Result<(), StoreError> {
        self.x_put_contest(organization, contest)
    }

    fn contest(&self, organization: &str, name: &str) -> Result<Option<Contest>, StoreError> {
        self.x_contest(organization, name)
    }

    fn contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError> {
        self.x_contests(organization)
    }

    fn delete_contest(&self, organization: &str, name: &str) -> Result<bool, StoreError> {
        self.x_delete_contest(organization, name)
    }

    fn contest_password(
        &self,
        organization: &str,
        name: &str,
        fresh: &str,
    ) -> Result<String, StoreError> {
        self.x_contest_password(organization, name, fresh)
    }

    fn put_site_list(
        &self,
        organization: &str,
        scope: &SiteScope,
        sites: Option<&[String]>,
    ) -> Result<(), StoreError> {
        self.x_put_site_list(organization, scope, sites)
    }

    fn site_list(
        &self,
        organization: &str,
        scope: &SiteScope,
    ) -> Result<Option<Vec<String>>, StoreError> {
        self.x_site_list(organization, scope)
    }

    fn site_lists(&self, organization: &str) -> Result<Vec<(SiteScope, Vec<String>)>, StoreError> {
        self.x_site_lists(organization)
    }

    fn queue_command(&self, organization: &str, command: StoredCommand) -> Result<(), StoreError> {
        self.x_queue_command(organization, command)
    }

    fn pending_commands(
        &self,
        organization: &str,
        stick: &StickId,
        now: OffsetDateTime,
    ) -> Result<Vec<StoredCommand>, StoreError> {
        self.x_pending_commands(organization, stick, now)
    }

    fn mark_commands_delivered(
        &self,
        organization: &str,
        ids: &[String],
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_mark_commands_delivered(organization, ids, now)
    }

    fn record_command_ack(
        &self,
        organization: &str,
        stick: &StickId,
        ack: &CommandAck,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_record_command_ack(organization, stick, ack, now)
    }

    fn commands_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<StoredCommand>, StoreError> {
        self.x_commands_of(organization, stick, limit, "")
    }

    fn messages_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<StoredCommand>, StoreError> {
        self.x_commands_of(organization, stick, limit, "AND c.action = 'message'")
    }

    fn command(&self, organization: &str, id: &str) -> Result<Option<StoredCommand>, StoreError> {
        self.x_command(organization, id)
    }

    fn add_terms_acceptance(
        &self,
        organization: &str,
        entry: &TermsAcceptance,
    ) -> Result<(), StoreError> {
        self.x_add_terms_acceptance(organization, entry)
    }

    fn terms_acceptances(&self, organization: &str) -> Result<Vec<TermsAcceptance>, StoreError> {
        self.x_terms_acceptances(organization)
    }

    fn add_activity(&self, organization: &str, entry: Activity) -> Result<(), StoreError> {
        self.x_add_activity(organization, entry)
    }

    fn activity_of(&self, organization: &str, limit: u32) -> Result<Vec<Activity>, StoreError> {
        self.x_activity_of(organization, limit)
    }

    fn delete_activity_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_delete_activity_before(organization, before)
    }

    fn add_organizer_note(
        &self,
        organization: &str,
        stick: &StickId,
        note: &OrganizerNote,
    ) -> Result<(), StoreError> {
        self.x_add_organizer_note(organization, stick, note)
    }

    fn remove_organizer_note(&self, organization: &str, note: &str) -> Result<(), StoreError> {
        self.delete_doc(organization, &format!("onote:{note}"))
            .map(|_| ())
    }

    fn add_contest_note(
        &self,
        organization: &str,
        contest: &str,
        note: &OrganizerNote,
    ) -> Result<(), StoreError> {
        self.x_add_contest_note(organization, contest, note)
    }

    fn contest_notes_of(
        &self,
        organization: &str,
        contest: &str,
        limit: u32,
    ) -> Result<Vec<OrganizerNote>, StoreError> {
        self.x_contest_notes_of(organization, contest, limit)
    }

    fn organizer_notes_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<OrganizerNote>, StoreError> {
        self.x_organizer_notes_of(organization, stick, limit)
    }

    fn delete_commands_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_delete_commands_before(organization, before)
    }

    fn add_enrolment_code(
        &self,
        organization: &str,
        code: NewEnrolmentCode,
    ) -> Result<bool, StoreError> {
        self.x_add_enrolment_code(organization, &code)
    }

    fn redeem_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
    ) -> Result<Redemption, StoreError> {
        self.x_redeem_enrolment_code(code_hash, now, stick, token)
    }

    fn claim_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
    ) -> Result<Redemption, StoreError> {
        self.x_claim_enrolment_code(code_hash, now, stick, token)
    }

    fn delete_enrolment_codes_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        self.x_delete_enrolment_codes_before(organization, before)
    }

    fn add_recording(&self, organization: &str, recording: &Recording) -> Result<bool, StoreError> {
        self.x_add_recording(organization, recording)
    }

    fn recording(&self, organization: &str, id: &str) -> Result<Option<Recording>, StoreError> {
        self.x_recording(organization, id)
    }

    fn recordings_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<Recording>, StoreError> {
        self.x_recordings_of(organization, stick, limit)
    }

    fn recording_of_file(
        &self,
        organization: &str,
        stick: &StickId,
        file: &str,
    ) -> Result<Option<Recording>, StoreError> {
        self.x_recording_of_file(organization, stick, file)
    }

    fn upload_totals(&self, organization: &str, stick: &StickId) -> Result<(u64, u64), StoreError> {
        self.x_upload_totals(organization, stick)
    }

    fn evidence_recordings_of(
        &self,
        organization: &str,
        stick: &StickId,
        limit: u32,
    ) -> Result<Vec<Recording>, StoreError> {
        self.x_evidence_recordings_of(organization, stick, limit)
    }

    fn last_recording_upload(
        &self,
        organization: &str,
        stick: &StickId,
    ) -> Result<Option<OffsetDateTime>, StoreError> {
        self.x_last_recording_upload(organization, stick)
    }

    fn advance_recording(
        &self,
        organization: &str,
        id: &str,
        index: u32,
    ) -> Result<bool, StoreError> {
        self.x_advance_recording(organization, id, index)
    }

    fn complete_recording(
        &self,
        organization: &str,
        id: &str,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_complete_recording(organization, id, now, expires_at)
    }

    fn due_recordings(
        &self,
        organization: &str,
        now: OffsetDateTime,
        abandoned_before: OffsetDateTime,
    ) -> Result<Vec<Recording>, StoreError> {
        self.x_due_recordings(organization, now, abandoned_before)
    }

    fn delete_recording(&self, organization: &str, id: &str) -> Result<(), StoreError> {
        self.x_delete_recording(organization, id)
    }

    fn replace_recording(
        &self,
        organization: &str,
        old_id: &str,
        new_id: &str,
        now: OffsetDateTime,
        expires_at: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        self.x_replace_recording(organization, old_id, new_id, now, expires_at)
    }

    fn privacy_notice(&self, organization: &str) -> Result<Option<String>, StoreError> {
        self.x_privacy_notice(organization)
    }

    fn put_privacy_notice(&self, organization: &str, text: Option<&str>) -> Result<(), StoreError> {
        self.x_put_privacy_notice(organization, text)
    }

    fn retention(&self, organization: &str) -> Result<RetentionSettings, StoreError> {
        self.x_retention(organization)
    }

    fn put_retention(
        &self,
        organization: &str,
        settings: &RetentionSettings,
    ) -> Result<(), StoreError> {
        self.x_put_retention(organization, settings)
    }

    fn contestant_docs(
        &self,
        organization: &str,
        stick: &StickId,
        window: crate::judge::RoundWindow,
        who: &crate::store::ContestantKey<'_>,
    ) -> Result<Vec<ScopedDoc>, StoreError> {
        self.x_contestant_docs(organization, stick, window, who)
    }

    fn delete_contestant_doc(
        &self,
        organization: &str,
        doc: &ScopedDoc,
    ) -> Result<bool, StoreError> {
        self.x_delete_contestant_doc(organization, doc)
    }

    fn delete_roster_binding(
        &self,
        organization: &str,
        stick: &StickId,
        contest: &str,
        round: Round,
    ) -> Result<bool, StoreError> {
        self.x_delete_roster_binding(organization, stick, contest, round)
    }

    fn delete_stick_data_before(
        &self,
        organization: &str,
        stick: &StickId,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<Counts, StoreError> {
        self.x_delete_stick_data_before(organization, stick, before, limit)
    }

    fn judge_rounds(&self, organization: &str) -> Result<Vec<(JudgeKind, u64)>, StoreError> {
        self.x_judge_rounds(organization)
    }

    fn delete_judge_data_before(
        &self,
        organization: &str,
        judge: JudgeKind,
        contest_id: u64,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<Counts, StoreError> {
        self.x_delete_judge_data_before(organization, judge, contest_id, before, limit)
    }

    fn add_deletion_record(
        &self,
        organization: &str,
        record: &DeletionRecord,
    ) -> Result<(), StoreError> {
        self.x_add_deletion_record(organization, record)
    }

    fn deletion_records(
        &self,
        organization: &str,
        limit: u32,
    ) -> Result<Vec<DeletionRecord>, StoreError> {
        self.x_deletion_records(organization, limit)
    }
}

#[cfg(test)]
#[test]
fn event_doc_without_online_keyed_is_not_weak_but_a_stored_false_stays() {
    let doc = |field: &str, integrity: &str| -> EventDoc {
        serde_json::from_str(&format!(
            r#"{{"id":"e","pk":"o","stick":"03c9f556","boot":"b","seq":1,"received_us":0,"ord":"0",
            "integrity":{integrity},{field}"event":{{"stick_id":"03c9f556","boot_id":"b","seq":1,
            "prev_hash":"{}","sent_at":"2026-01-01T00:00:00Z","kind":"login","payload":{{}}}}}}"#,
            ck_protocol::FIRST_PREV_HASH,
            field = field,
            integrity = integrity,
        ))
        .expect("doc")
    };
    let keyed = |field: &str, integrity: &str| {
        stored_event(doc(field, integrity))
            .expect("event")
            .online_keyed
    };
    assert!(keyed("", "null"));
    assert!(!keyed("", r#""offline-keyed""#));
    assert!(!keyed("", r#""cloned;x""#));
    assert!(keyed(r#""online_keyed":true,"#, "null"));
    assert!(!keyed(r#""online_keyed":false,"#, "null"));
}
