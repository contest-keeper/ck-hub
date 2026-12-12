use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ck_crypto::BootKey;
use ck_protocol::{
    ENROL_SECRET_ID, KEY_HEADER, KEY_OFFLINE, KEY_ONLINE, SECRET_ID_HEADER,
    SESSION_SIGNATURE_DOMAIN, SIGNATURE_VERSION_HEADER, SIGNATURE_VERSION_TAGGED, SessionReply,
    SessionRequest, StickId, Token, is_valid_secret_id,
};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use time::{Duration, OffsetDateTime};

use crate::CredentialScope;
use crate::hub::{Hub, Rejection};
use crate::key_vault::{KeyVault, KeyWrapping, WrappedKey};
use crate::lock::Locked;
use crate::secrets::SecretBox;
use crate::store::Stick;

const RECOVERY: Duration = Duration::minutes(5);
const SESSION_ATTEMPTS: u32 = 10;
const ROTATED: &str = "rotated";
const OFFLINE_KEYED: &str = "offline-keyed";
const CLONED: &str = "cloned";
/// Boots that may receive a nonce by recovering one rotation. A stick needs one per lost reply, so a
/// handful is generous; a full list of live entries is a clone. Expired unused entries are dropped and
/// a boot already on the list only has its time refreshed.
const MAX_RECOVERED_BOOTS: usize = 4;
/// How long a recovered boot's online nonce keeps signing. The stick signs online for the whole boot
/// (it never gets another nonce), so this must outlast the longest boot, not just the recovery.
const RECOVERED_NONCE_LIFETIME: Duration = Duration::hours(24);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickSessions {
    envelope: Option<WrappedKey>,
    secrets: BTreeMap<String, SavedSecret>,
    boots: BTreeMap<String, String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub(crate) cloned_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SavedSecret {
    ciphertext: String,
    rotation: Option<Rotation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Rotation {
    boot: String,
    next: String,
    #[serde(with = "time::serde::rfc3339")]
    time: OffsetDateTime,
    /// The machine fingerprint that asked for this rotation, to recognise a retry after a lost reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fingerprint: Option<String>,
    /// Additional boots that received a nonce by recovering this rotation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recovered_boots: Vec<RecoveredBoot>,
    /// The Hub has accepted a message signed with the original boot's online key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    boot_used: bool,
}

/// A boot that took the nonce of a rotation by recovering it. Documents written before the time and
/// use were kept hold a plain boot id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RecoveredBootRepr")]
struct RecoveredBoot {
    boot: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    at: Option<OffsetDateTime>,
    /// The Hub has accepted a message signed with this boot's online key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    used: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RecoveredBootRepr {
    Plain(String),
    Full {
        boot: String,
        #[serde(default, with = "time::serde::rfc3339::option")]
        at: Option<OffsetDateTime>,
        #[serde(default)]
        used: bool,
    },
}

impl From<RecoveredBootRepr> for RecoveredBoot {
    fn from(repr: RecoveredBootRepr) -> Self {
        match repr {
            RecoveredBootRepr::Plain(boot) => Self {
                boot,
                at: None,
                used: false,
            },
            RecoveredBootRepr::Full { boot, at, used } => Self { boot, at, used },
        }
    }
}

impl RecoveredBoot {
    /// A legacy entry has no time and counts from the rotation.
    fn expired(&self, rotation_time: OffsetDateTime, now: OffsetDateTime) -> bool {
        self.at.unwrap_or(rotation_time) + RECOVERED_NONCE_LIFETIME <= now
    }
}

impl Rotation {
    fn recovered(&self, boot: &str, now: OffsetDateTime) -> Option<&RecoveredBoot> {
        self.recovered_boots
            .iter()
            .find(|entry| entry.boot == boot && !entry.expired(self.time, now))
    }

    fn issued_online_nonce(&self, boot: &str, now: OffsetDateTime) -> bool {
        boot == self.boot || self.recovered(boot, now).is_some()
    }

    /// A used nonce closes the lost-reply window: the stick that takes the next secret afterwards,
    /// or anyone else, is a second holder.
    fn recovered_used(&self) -> bool {
        self.recovered_boots.iter().any(|entry| entry.used)
    }
}

impl StickSessions {
    pub(crate) fn encrypted(&self) -> bool {
        self.envelope.is_some()
    }

    pub(crate) fn enrol_not_rotated(&self) -> bool {
        self.secrets
            .get(ENROL_SECRET_ID)
            .is_some_and(|saved| saved.rotation.is_none())
    }

    pub(crate) fn prune(&mut self, before: OffsetDateTime, limit: usize) -> usize {
        let mut removed = 0;
        self.secrets.retain(|_, secret| {
            let expired = removed < limit
                && secret
                    .rotation
                    .as_ref()
                    .is_some_and(|rotation| rotation.time < before);
            removed += usize::from(expired);
            !expired
        });
        self.boots.retain(|_, id| self.secrets.contains_key(id));
        removed
    }
}

struct DataKey {
    cipher: SecretBox,
    nonce_key: [u8; 32],
}

fn session_mac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

impl DataKey {
    fn boot_nonce(&self, stick: &StickId, secret_id: &str, boot: &str) -> String {
        // The wrapped key keeps this nonce pseudorandom to anyone with a copy of the stick.
        // Deriving it from the committed rotation lets a replacement Hub give the same answer.
        let message = format!("ck-hub-boot-nonce-v1\n{stick}\n{secret_id}\n{boot}");
        URL_SAFE_NO_PAD.encode(session_mac(&self.nonce_key, message.as_bytes()))
    }
}

#[derive(Default)]
pub(crate) struct Sessions {
    pub(crate) key_wrapping: Option<Arc<KeyWrapping>>,
    /// Refuse a message that has its own signature tag but was signed untagged (version 1).
    refuse_untagged: bool,
    data_keys: Mutex<HashMap<StickId, (WrappedKey, Arc<DataKey>)>>,
    /// Unwrapped organization recording identities: each unwrap is a Key Vault round trip, and a
    /// page of screenshots would make one per thumbnail.
    org_identities: Mutex<HashMap<String, (std::time::Instant, age::x25519::Identity)>>,
}

const ORG_IDENTITY_TTL: std::time::Duration = std::time::Duration::from_secs(300);

impl Sessions {
    pub(crate) fn organization_identity(
        &self,
        store: &dyn crate::store::Store,
        organization: &str,
    ) -> Result<age::x25519::Identity, crate::store::StoreError> {
        if let Some((at, identity)) = self.org_identities.locked().get(organization)
            && at.elapsed() < ORG_IDENTITY_TTL
        {
            return Ok(identity.clone());
        }
        let identity = crate::org_data::organization_identity(
            store,
            self.key_wrapping.as_deref(),
            organization,
        )?;
        self.org_identities.locked().insert(
            organization.to_owned(),
            (std::time::Instant::now(), identity.clone()),
        );
        Ok(identity)
    }

    fn create_data_key(&self, stick: &StickId) -> Result<(WrappedKey, Arc<DataKey>), Rejection> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| Rejection::Unavailable)?;
        let wrapping = self.key_wrapping.as_ref().ok_or(Rejection::Unavailable)?;
        let wrapped = wrapping.wrap(stick.as_str(), &URL_SAFE_NO_PAD.encode(bytes))?;
        Self::data_key_from(wrapped, &bytes)
    }

    fn data_key_from(
        wrapped: WrappedKey,
        bytes: &[u8],
    ) -> Result<(WrappedKey, Arc<DataKey>), Rejection> {
        let cipher =
            SecretBox::from_base64(&STANDARD.encode(bytes)).map_err(|_| Rejection::Unavailable)?;
        let nonce_key = session_mac(bytes, b"ck-hub-session-nonce-key-v1");
        Ok((wrapped, Arc::new(DataKey { cipher, nonce_key })))
    }

    fn data_key(&self, stick: &StickId, envelope: &WrappedKey) -> Result<Arc<DataKey>, Rejection> {
        if let Some((saved, key)) = self.data_keys.locked().get(stick)
            && saved == envelope
        {
            return Ok(Arc::clone(key));
        }
        let wrapping = self.key_wrapping.as_ref().ok_or(Rejection::Unavailable)?;
        let value = wrapping.unwrap(stick.as_str(), envelope)?;
        self.cache_data_key(stick, envelope, &value)
    }

    fn cache_data_key(
        &self,
        stick: &StickId,
        envelope: &WrappedKey,
        value: &str,
    ) -> Result<Arc<DataKey>, Rejection> {
        let bytes = URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|_| Rejection::Unavailable)?;
        let (wrapped, key) = Self::data_key_from(envelope.clone(), &bytes)?;
        self.data_keys
            .locked()
            .insert(stick.clone(), (wrapped, Arc::clone(&key)));
        Ok(key)
    }

    fn seal_enrol(
        &self,
        id: &StickId,
        state: &mut StickSessions,
        token: &Token,
    ) -> Result<Arc<DataKey>, Rejection> {
        if let Some(wrapped) = &state.envelope {
            return self.data_key(id, wrapped);
        }
        let (wrapped, key) = self.create_data_key(id)?;
        let ciphertext = key
            .cipher
            .seal(&secret_aad(id, ENROL_SECRET_ID), token.expose())
            .ok_or(Rejection::Unavailable)?;
        state.secrets.insert(
            ENROL_SECRET_ID.to_owned(),
            SavedSecret {
                ciphertext,
                rotation: None,
            },
        );
        state.envelope = Some(wrapped.clone());
        self.data_keys
            .locked()
            .insert(id.clone(), (wrapped, Arc::clone(&key)));
        Ok(key)
    }

    pub(crate) fn secret(&self, stick: &Stick, id: &str) -> Result<Token, Rejection> {
        let Some(envelope) = &stick.sessions.envelope else {
            // Neither a guessed ID nor a pre-registered stick can supply the enrolment secret.
            return if id == ENROL_SECRET_ID && !stick.token.expose().is_empty() {
                Ok(stick.token.clone())
            } else {
                Err(Rejection::Unauthorized)
            };
        };
        let saved = stick
            .sessions
            .secrets
            .get(id)
            .ok_or(Rejection::Unauthorized)?;
        let key = self.data_key(&stick.stick_id, envelope)?;
        key.cipher
            .open(&secret_aad(&stick.stick_id, id), &saved.ciphertext)
            .map(Token::new)
            .ok_or(Rejection::Unavailable)
    }

    fn data_key_of(&self, stick: &Stick) -> Result<Arc<DataKey>, Rejection> {
        let envelope = stick
            .sessions
            .envelope
            .as_ref()
            .ok_or(Rejection::Unavailable)?;
        self.data_key(&stick.stick_id, envelope)
    }

    pub(crate) fn forget_stick(&self, stick: &StickId) {
        self.data_keys.locked().remove(stick);
    }
}

fn secret_aad(stick: &StickId, id: &str) -> String {
    format!("ck-session-secret-v1/{stick}/{id}")
}

#[derive(Clone, Default)]
pub(crate) struct SessionHeaders {
    pub(crate) secret: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) version: Option<String>,
}

impl SessionHeaders {
    pub(crate) fn read(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            secret: get(SECRET_ID_HEADER),
            key: get(KEY_HEADER),
            version: get(SIGNATURE_VERSION_HEADER),
        }
    }

    pub(crate) fn domain<'a>(&self, tagged: &'a [u8]) -> Result<&'a [u8], Rejection> {
        match self.version.as_deref() {
            None | Some("1") => Ok(b""),
            Some(SIGNATURE_VERSION_TAGGED) => Ok(tagged),
            _ => Err(Rejection::Unauthorized),
        }
    }
}

pub(crate) struct Verified {
    pub(crate) organization: String,
    pub(crate) id: StickId,
    pub(crate) contest: String,
    pub(crate) scope: Option<CredentialScope>,
    pub(crate) key: Option<BootKey>,
    pub(crate) weak: Option<&'static str>,
    pub(crate) online_keyed: bool,
}

impl Hub {
    /// Configures the Key Vault key used to wrap stick and organization data keys.
    ///
    /// # Errors
    /// The URI is not an Azure Key Vault org-data-kek URI or there is no managed identity.
    pub fn with_org_data_kek(
        mut self,
        url: &str,
        client_id: Option<String>,
    ) -> Result<Self, String> {
        self.sessions.key_wrapping =
            Some(Arc::new(KeyWrapping::Vault(KeyVault::new(url, client_id)?)));
        Ok(self)
    }

    /// Refuses untagged (version 1) signatures on the messages that have a tag: reports, uploads' starts
    /// and events. Off by default, because sticks built before the tag sign without it.
    #[must_use]
    pub fn with_refused_untagged_signatures(mut self, refuse: bool) -> Self {
        self.sessions.refuse_untagged = refuse;
        self
    }

    /// Uses an ephemeral key-encryption key with the local Cosmos emulator.
    #[cfg(feature = "cosmos-emulator")]
    #[must_use]
    pub fn with_emulator_session_key(mut self, key: SecretBox) -> Self {
        if !matches!(
            self.sessions.key_wrapping.as_deref(),
            Some(KeyWrapping::Vault(_))
        ) {
            self.sessions.key_wrapping = Some(Arc::new(KeyWrapping::Emulator(Box::new(key))));
        }
        self
    }

    pub(crate) fn rotate_session(
        &self,
        stick_header: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
        source: &crate::source::Source,
    ) -> Result<SessionReply, Rejection> {
        if self.source_blocked("stick-session", source, SESSION_ATTEMPTS, 60) {
            return Err(Rejection::TooManyRequests);
        }
        let request: SessionRequest = serde_json::from_slice(body)
            .map_err(|_| Rejection::BadRequest("the session request cannot be read"))?;
        if !request.is_valid() || stick_header.is_some_and(|head| head != request.stick_id.as_str())
        {
            return Err(Rejection::BadRequest("the session request is not valid"));
        }
        let result = self.rotate_verified_session(&request, signature, body);
        if matches!(result, Err(Rejection::Unauthorized)) {
            self.source_failed("stick-session", source, 60);
        }
        result
    }

    #[allow(clippy::too_many_lines)] // Rotation and retry are decided against the same snapshot.
    fn rotate_verified_session(
        &self,
        request: &SessionRequest,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<SessionReply, Rejection> {
        let id = &request.stick_id;
        let _only_writer = self.write_lock(id);
        let now = (self.clock)();
        let (org, stick) = self.credential_record(id)?.ok_or(Rejection::Unauthorized)?;
        let secret = self.sessions.secret(&stick, &request.secret_id)?;
        if !signature.is_some_and(|sig| {
            ck_crypto::verify_tagged(
                SESSION_SIGNATURE_DOMAIN,
                secret.expose().as_bytes(),
                body,
                sig,
            )
        }) || stick
            .credential_scope
            .as_ref()
            .is_some_and(|scope| !scope.accepts_at(now, Duration::ZERO))
        {
            return Err(Rejection::Unauthorized);
        }
        self.rate_limiter("stick-session", SESSION_ATTEMPTS, 60)
            .check(id.as_str(), now, Rejection::TooManyRequests)?;
        let state = &stick.sessions;
        if let Some(rotation) = state
            .secrets
            .get(&request.secret_id)
            .and_then(|saved| saved.rotation.as_ref())
        {
            // A reply lost to a power cut leaves the stick on this secret with a new boot id. While nothing
            // has used the next secret yet, the same machine may take it again; a copy on another machine
            // (another fingerprint) and every use after the next secret was seen remain clones.
            let lost_reply = state.cloned_at.is_none()
                && !rotation.recovered_used()
                && !rotation.boot_used
                && rotation.fingerprint.as_deref() == Some(request.fingerprint_sha256.as_str())
                && state
                    .secrets
                    .get(&rotation.next)
                    .is_some_and(|next| next.rotation.is_none())
                && !state.boots.values().any(|bound| bound == &rotation.next)
                && state
                    .boots
                    .get(&request.boot_id)
                    .is_none_or(|bound| bound == &request.secret_id);
            if !rotation.recovered_used()
                && (rotation.boot == request.boot_id && now < rotation.time + RECOVERY
                    || lost_reply)
            {
                if lost_reply && rotation.boot != request.boot_id {
                    let mut next = state.clone();
                    let rotated = next
                        .secrets
                        .get_mut(&request.secret_id)
                        .and_then(|saved| saved.rotation.as_mut())
                        .ok_or(Rejection::Unavailable)?;
                    let rotation_time = rotated.time;
                    // Expired nonces nobody used are dropped so they do not fill the list.
                    rotated
                        .recovered_boots
                        .retain(|entry| entry.used || !entry.expired(rotation_time, now));
                    let issued = &mut rotated.recovered_boots;
                    let known = issued
                        .iter()
                        .position(|entry| entry.boot == request.boot_id);
                    match known {
                        Some(at) => issued[at].at = Some(now),
                        None if issued.len() >= MAX_RECOVERED_BOOTS => {
                            return Err(self.mark_clone(&org, &stick)?);
                        }
                        None => issued.push(RecoveredBoot {
                            boot: request.boot_id.clone(),
                            at: Some(now),
                            used: false,
                        }),
                    }
                    for boot in std::iter::once(&request.boot_id).chain(&request.offline_boots) {
                        next.boots
                            .entry(boot.clone())
                            .or_insert_with(|| request.secret_id.clone());
                    }
                    self.commit_boot_state(&org, &stick, &next)?;
                }
                let next_secret = self.sessions.secret(&stick, &rotation.next)?;
                let boot_nonce = self.sessions.data_key_of(&stick)?.boot_nonce(
                    id,
                    &request.secret_id,
                    &request.boot_id,
                );
                return Ok(SessionReply {
                    next_secret,
                    next_secret_id: rotation.next.clone(),
                    boot_nonce,
                    hub_time: now.into(),
                });
            }
            return Err(self.mark_clone(&org, &stick)?);
        }
        // A boot keeps the first key the Hub saw, even when a newer secret is valid.
        if state
            .boots
            .get(&request.boot_id)
            .is_some_and(|bound| bound != &request.secret_id)
        {
            return Err(self.mark_clone(&org, &stick)?);
        }
        let mut next = state.clone();
        let key = self.sessions.seal_enrol(id, &mut next, &secret)?;
        let next_secret = ck_crypto::generate_stick_token();
        let next_id = ck_crypto::sha256_hex(next_secret.expose().as_bytes())[..32].to_owned();
        let old = next
            .secrets
            .get_mut(&request.secret_id)
            .ok_or(Rejection::Unavailable)?;
        old.rotation = Some(Rotation {
            boot: request.boot_id.clone(),
            next: next_id.clone(),
            time: now,
            fingerprint: Some(request.fingerprint_sha256.clone()),
            recovered_boots: Vec::new(),
            boot_used: false,
        });
        next.secrets.insert(
            next_id.clone(),
            SavedSecret {
                ciphertext: key
                    .cipher
                    .seal(&secret_aad(id, &next_id), next_secret.expose())
                    .ok_or(Rejection::Unavailable)?,
                rotation: None,
            },
        );
        for boot in std::iter::once(&request.boot_id).chain(&request.offline_boots) {
            next.boots
                .entry(boot.clone())
                .or_insert_with(|| request.secret_id.clone());
        }
        self.commit_boot_state(&org, &stick, &next)?;
        let boot_nonce = key.boot_nonce(id, &request.secret_id, &request.boot_id);
        Ok(SessionReply {
            next_secret,
            next_secret_id: next_id,
            boot_nonce,
            hub_time: now.into(),
        })
    }

    fn commit_boot_state(
        &self,
        org: &str,
        stick: &Stick,
        state: &StickSessions,
    ) -> Result<(), Rejection> {
        if self.store.commit_stick_sessions(org, stick, state)? {
            Ok(())
        } else {
            // Somebody changed the credential after it was checked; the caller can retry.
            Err(Rejection::Unavailable)
        }
    }

    /// The first message signed with a recovered boot's nonce is recorded. After that the original
    /// boot or a second recovered boot signing online means two holders of one rotation: a clone.
    fn note_recovered_use(
        &self,
        org: &str,
        stick: &Stick,
        secret_id: &str,
        boot: &str,
    ) -> Result<(), Rejection> {
        let Some(rotation) = stick
            .sessions
            .secrets
            .get(secret_id)
            .and_then(|saved| saved.rotation.as_ref())
        else {
            return Ok(());
        };
        let other_used = rotation
            .recovered_boots
            .iter()
            .any(|entry| entry.used && entry.boot != boot);
        if rotation.boot == boot {
            if rotation.recovered_used() {
                return Err(self.mark_clone(org, stick)?);
            }
            if !rotation.boot_used {
                let mut next = stick.sessions.clone();
                if let Some(rotation) = next
                    .secrets
                    .get_mut(secret_id)
                    .and_then(|saved| saved.rotation.as_mut())
                {
                    rotation.boot_used = true;
                }
                self.commit_boot_state(org, stick, &next)?;
            }
            return Ok(());
        }
        // The original boot signed first, so a recovered nonce is a second holder.
        if other_used || rotation.boot_used {
            return Err(self.mark_clone(org, stick)?);
        }
        if rotation
            .recovered_boots
            .iter()
            .any(|entry| entry.boot == boot && !entry.used)
        {
            let mut next = stick.sessions.clone();
            if let Some(entry) = next
                .secrets
                .get_mut(secret_id)
                .and_then(|saved| saved.rotation.as_mut())
                .and_then(|rotation| {
                    rotation
                        .recovered_boots
                        .iter_mut()
                        .find(|entry| entry.boot == boot)
                })
            {
                entry.used = true;
            }
            self.commit_boot_state(org, stick, &next)?;
        }
        Ok(())
    }

    fn mark_clone(&self, org: &str, stick: &Stick) -> Result<Rejection, Rejection> {
        if stick.sessions.cloned_at.is_none() {
            let mut next = stick.sessions.clone();
            next.cloned_at = Some((self.clock)());
            self.commit_boot_state(org, stick, &next)?;
        }
        Ok(Rejection::Conflict(ROTATED.to_owned()))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SignedMessage<'a> {
    pub(crate) stick: Option<&'a str>,
    pub(crate) signature: Option<&'a str>,
    pub(crate) body: &'a [u8],
    pub(crate) session: &'a SessionHeaders,
    pub(crate) domain: &'a [u8],
    pub(crate) boot: Option<&'a str>,
    pub(crate) announces_session: bool,
    /// Sent from the stick's queue: signed earlier, possibly by a boot before the current one.
    pub(crate) queued: bool,
}

impl Hub {
    pub(crate) fn authenticate_message(
        &self,
        message: SignedMessage<'_>,
        received_at: OffsetDateTime,
        grace: Duration,
    ) -> Result<Verified, Rejection> {
        let (Some(stick_id), Some(signature)) = (message.stick, message.signature) else {
            return Err(Rejection::BadRequest("a header is missing"));
        };
        let id = StickId::parse(stick_id)
            .map_err(|_| Rejection::BadRequest("the stick header is not a stick id"))?;
        let domain = message.session.domain(message.domain)?;
        // A message with no tag of its own (an upload's chunk, status or completion) is always version 1.
        if self.sessions.refuse_untagged && !message.domain.is_empty() && domain.is_empty() {
            return Err(Rejection::Unauthorized);
        }
        let _only_writer = self.write_lock(&id);
        let (organization, stick) = self
            .credential_record(&id)?
            .ok_or(Rejection::Unauthorized)?;
        if stick
            .credential_scope
            .as_ref()
            .is_some_and(|scope| !scope.accepts_at(received_at, grace))
        {
            return Err(Rejection::Unauthorized);
        }
        let state = &stick.sessions;
        let key = match (
            message.session.secret.as_deref(),
            message.session.key.as_deref(),
        ) {
            (None, None) if !message.announces_session => {
                let token = self.sessions.secret(&stick, ENROL_SECRET_ID)?;
                if !ck_crypto::verify_tagged(
                    domain,
                    token.expose().as_bytes(),
                    message.body,
                    signature,
                ) {
                    return Err(Rejection::Unauthorized);
                }
                check_contest(stick.credential_scope.as_ref(), message.body)?;
                // A verified token may never authenticate a message sent after its first rotation.
                if let Some(rotation) = state
                    .secrets
                    .get(ENROL_SECRET_ID)
                    .and_then(|saved| saved.rotation.as_ref())
                    && received_at >= rotation.time
                {
                    return Err(self.mark_clone(&organization, &stick)?);
                }
                None
            }
            (Some(secret_id), Some(mode)) if is_valid_secret_id(secret_id) => {
                Some(self.authenticate_boot(
                    &organization,
                    &stick,
                    secret_id,
                    mode,
                    &message,
                    domain,
                    signature,
                    received_at,
                )?)
            }
            // Partial or malformed session headers must never downgrade to token authentication.
            _ => return Err(Rejection::Unauthorized),
        };
        let weak = if state.cloned_at.is_some() {
            Some(CLONED)
        } else if message.session.key.as_deref() == Some(KEY_OFFLINE) {
            Some(OFFLINE_KEYED)
        } else {
            None
        };
        Ok(Verified {
            organization,
            id,
            contest: stick.contest,
            scope: stick.credential_scope,
            key,
            weak,
            online_keyed: message.session.key.as_deref() == Some(KEY_ONLINE),
        })
    }

    #[allow(clippy::too_many_arguments)] // The signature and its signed context are checked together.
    fn authenticate_boot(
        &self,
        org: &str,
        stick: &Stick,
        secret_id: &str,
        mode: &str,
        message: &SignedMessage<'_>,
        domain: &[u8],
        signature: &str,
        received_at: OffsetDateTime,
    ) -> Result<BootKey, Rejection> {
        let state = &stick.sessions;
        let verifies =
            |key: &BootKey| ck_crypto::verify_tagged(domain, key.expose(), message.body, signature);
        let bound_to = |boot: &str| state.boots.get(boot).is_some_and(|id| id == secret_id);
        if mode == KEY_ONLINE {
            let rotation = state
                .secrets
                .get(secret_id)
                .and_then(|saved| saved.rotation.as_ref())
                .ok_or(Rejection::Unauthorized)?;
            // A queued message is judged at the time the Hub queue received it, not when it is replayed.
            let now = received_at;
            let candidates = match message.boot {
                Some(boot) if rotation.issued_online_nonce(boot, now) => [Some(boot), None],
                Some(_) => return Err(Rejection::Unauthorized),
                // Uploads do not declare a boot. Try the original and the latest recovery only
                // to bound the number of keys tried for each request.
                None => [
                    Some(rotation.boot.as_str()),
                    rotation
                        .recovered_boots
                        .last()
                        .filter(|entry| !entry.expired(rotation.time, now))
                        .map(|entry| entry.boot.as_str()),
                ],
            };
            let secret = self.sessions.secret(stick, secret_id)?;
            let data_key = self.sessions.data_key_of(stick)?;
            for boot in candidates
                .into_iter()
                .flatten()
                .filter(|boot| bound_to(boot))
            {
                let nonce = data_key.boot_nonce(&stick.stick_id, secret_id, boot);
                let key = ck_crypto::boot_key(&secret, &nonce, &stick.stick_id, boot)
                    .ok_or(Rejection::Unavailable)?;
                if verifies(&key) {
                    check_contest(stick.credential_scope.as_ref(), message.body)?;
                    // A queued message may come from an older boot of the same stick after a
                    // recovered boot went live, so only live messages count as a second holder.
                    // shortcut: a clone sending only through the queue is not flagged; add a time
                    // bound on queued messages if that matters.
                    if !message.queued {
                        self.note_recovered_use(org, stick, secret_id, boot)?;
                    }
                    return Ok(key);
                }
            }
            return Err(Rejection::Unauthorized);
        }
        if mode != KEY_OFFLINE {
            return Err(Rejection::Unauthorized);
        }
        let secret = self.sessions.secret(stick, secret_id)?;
        let boot_key = |boot| ck_crypto::offline_boot_key(&secret, &stick.stick_id, boot);
        let Some(boot) = message.boot else {
            // Upload calls have no boot in their signed content. Only a bound boot key can sign them.
            let key = state
                .boots
                .iter()
                .filter(|(_, id)| id.as_str() == secret_id)
                .map(|(boot, _)| boot_key(boot))
                .find(verifies)
                .ok_or(Rejection::Unauthorized)?;
            check_contest(stick.credential_scope.as_ref(), message.body)?;
            return Ok(key);
        };
        if !ck_protocol::event::is_valid_boot_id(boot) {
            return Err(Rejection::Unauthorized);
        }
        let key = boot_key(boot);
        if !verifies(&key) {
            return Err(Rejection::Unauthorized);
        }
        check_contest(stick.credential_scope.as_ref(), message.body)?;
        if !bound_to(boot) {
            // A valid historical credential can authenticate only boots bound before rotation.
            if state.boots.contains_key(boot)
                || state
                    .secrets
                    .get(secret_id)
                    .is_some_and(|saved| saved.rotation.is_some())
            {
                return Err(self.mark_clone(org, stick)?);
            }
            let mut next = state.clone();
            // A registry-only stick must not be copied to Cosmos with its plaintext token.
            self.sessions
                .seal_enrol(&stick.stick_id, &mut next, &secret)?;
            next.boots.insert(boot.to_owned(), secret_id.to_owned());
            self.commit_boot_state(org, stick, &next)?;
        }
        Ok(key)
    }
}

fn check_contest(scope: Option<&CredentialScope>, body: &[u8]) -> Result<(), Rejection> {
    if let Some(scope) = scope
        && body.trim_ascii_start().starts_with(b"{")
    {
        let claim: crate::hub::ContestAssertion = serde_json::from_slice(body)
            .map_err(|_| Rejection::BadRequest("the contest identity cannot be read"))?;
        if !scope.agrees_with(claim.contest_id.as_ref()) {
            return Err(Rejection::Unauthorized);
        }
    }
    Ok(())
}

/// Weak authentication is independent of queue and chain integrity and stays with the event.
pub(crate) fn event_integrity(weak: Option<&str>, chain: Option<&str>) -> Option<String> {
    match (weak, chain) {
        (Some(weak), Some(chain)) => Some(format!("{weak};{chain}")),
        (Some(value), None) | (None, Some(value)) => Some(value.to_owned()),
        (None, None) => None,
    }
}

pub(crate) fn cloned_event(integrity: Option<&str>) -> bool {
    integrity.and_then(|value| value.split(';').next()) == Some(CLONED)
}

pub(crate) fn weak_event(integrity: Option<&str>) -> bool {
    matches!(
        integrity.and_then(|value| value.split(';').next()),
        Some(OFFLINE_KEYED | CLONED)
    )
}

pub(crate) fn chain_integrity(integrity: Option<&str>) -> Option<&str> {
    if weak_event(integrity) {
        integrity.and_then(|value| value.split_once(';').map(|(_, chain)| chain))
    } else {
        integrity
    }
}

#[cfg(all(test, feature = "cosmos-emulator"))]
mod tests {
    use ck_protocol::{
        EVENT_SIGNATURE_DOMAIN, Event, EventKind, FIRST_PREV_HASH, HEARTBEAT_SIGNATURE_DOMAIN,
        Protection, UPLOAD_START_SIGNATURE_DOMAIN,
    };
    use serde_json::json;

    use super::*;
    use crate::cosmos_fixture::TestCosmos;
    use crate::source::Source;
    use crate::{Registry, Store};

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "shares a rotation across live, queued and upload checks"
    )]
    fn issued_online_keys_work_after_recovery_without_using_offline_only_keys() {
        let Some(store) = TestCosmos::new() else {
            return;
        };
        let store = Arc::new(store);
        let org = store
            .ensure_organization("default", "Default")
            .expect("org")
            .id;
        let stick_id = StickId::parse("test-stick").expect("stick ID");
        let initial = ck_crypto::generate_stick_token();
        let stick: Stick = serde_json::from_value(json!({
            "stick_id": stick_id, "token": initial,
        }))
        .expect("stick");
        assert!(store.add_stick(&org, stick).expect("register"));

        let now = time::macros::datetime!(2026-12-09 12:00 UTC);
        let mut wrapping = [0; 32];
        getrandom::fill(&mut wrapping).expect("generate wrapping key");
        let hub = Hub::new(Registry::empty(), store, None, Box::new(move || now))
            .with_emulator_session_key(
                SecretBox::from_base64(&STANDARD.encode(wrapping)).expect("wrapping key"),
            );
        let header = Some(stick_id.as_str());
        let session = SessionHeaders {
            secret: Some(ENROL_SECRET_ID.into()),
            key: Some(KEY_ONLINE.into()),
            version: Some(SIGNATURE_VERSION_TAGGED.into()),
        };
        let rotate = |boot: &str, offline_boots: Vec<String>| {
            let request = SessionRequest {
                stick_id: stick_id.clone(),
                boot_id: boot.into(),
                secret_id: ENROL_SECRET_ID.into(),
                fingerprint_sha256: "ab".repeat(32),
                protection: Protection::default(),
                sent_at: now.into(),
                offline_boots,
            };
            let body = serde_json::to_vec(&request).expect("session request");
            let signature = ck_crypto::sign_tagged(
                SESSION_SIGNATURE_DOMAIN,
                initial.expose().as_bytes(),
                &body,
            );
            let reply = hub
                .rotate_session(header, Some(&signature), &body, &Source("test".into()))
                .expect("session reply");
            ck_crypto::boot_key(&initial, &reply.boot_nonce, &stick_id, boot).expect("online key")
        };
        let original_key = rotate("first", vec!["offline".into()]);
        let previous_key = rotate("recovered-a", Vec::new());
        let current_key = rotate("recovered-b", Vec::new());
        let heartbeat = |boot: &str,
                         seq,
                         key: &BootKey,
                         session: &SessionHeaders,
                         domain: &[u8]| {
            let body = serde_json::to_vec(&json!({
                "stick_id": stick_id, "boot_id": boot, "seq": seq, "sent_at": ck_protocol::Timestamp::from(now),
                "uptime_s": 45, "hostname": "test", "image_version": "test",
                "config_sha256": "0".repeat(64), "team": "Test", "site": "Lab",
                "recording": {"mode": "low", "state": "recording"}, "screen_unlock": false,
                "capabilities": [ck_protocol::capability::SESSION],
            }))
            .expect("heartbeat");
            let signature = ck_crypto::sign_tagged(domain, key.expose(), &body);
            hub.accept_heartbeat_with(header, Some(&signature), &body, session, None, |_| {})
                .map(|(seq, _)| seq)
        };
        let v1 = SessionHeaders {
            version: None,
            ..session.clone()
        };
        assert_eq!(heartbeat("recovered-b", 1, &current_key, &v1, b""), Ok(1));
        assert_eq!(
            heartbeat(
                "recovered-b",
                2,
                &current_key,
                &session,
                HEARTBEAT_SIGNATURE_DOMAIN
            ),
            Ok(2),
        );

        for (boot, key) in [("first", &original_key), ("recovered-a", &previous_key)] {
            let body = serde_json::to_vec(&Event {
                stick_id: stick_id.clone(),
                boot_id: boot.into(),
                seq: 1,
                prev_hash: FIRST_PREV_HASH.into(),
                sent_at: now.into(),
                kind: EventKind::Login,
                payload: json!({"platform": "codeforces", "username": "ana"}),
            })
            .expect("queued event");
            let signature = ck_crypto::sign_tagged(EVENT_SIGNATURE_DOMAIN, key.expose(), &body);
            assert_eq!(
                hub.replay_event_with(header, Some(&signature), &body, now, &session),
                Ok(1)
            );
        }

        let (_, saved) = hub
            .store
            .stick(&stick_id)
            .expect("read stick")
            .expect("stick");
        assert_eq!(
            saved.sessions.boots.get("offline").map(String::as_str),
            Some(ENROL_SECRET_ID)
        );
        let rotation = saved.sessions.secrets[ENROL_SECRET_ID]
            .rotation
            .as_ref()
            .expect("rotation");
        assert!(!rotation.issued_online_nonce("offline", now));
        let offline_key = ck_crypto::offline_boot_key(&initial, &stick_id, "offline");
        assert_eq!(
            heartbeat(
                "offline",
                1,
                &offline_key,
                &session,
                HEARTBEAT_SIGNATURE_DOMAIN
            ),
            Err(Rejection::Unauthorized)
        );

        // Upload requests do not identify their boot and are signed when sent, never queued. The
        // current boot keeps working; the original boot signing after a recovered boot went live is
        // a second holder of the rotation.
        let body = b"{}";
        for (key, accepted) in [
            (&current_key, true),
            (&previous_key, false),
            (&original_key, false),
        ] {
            let signature =
                ck_crypto::sign_tagged(UPLOAD_START_SIGNATURE_DOMAIN, key.expose(), body);
            let result = hub.authenticate_message(
                SignedMessage {
                    stick: header,
                    signature: Some(&signature),
                    body,
                    session: &session,
                    domain: UPLOAD_START_SIGNATURE_DOMAIN,
                    boot: None,
                    announces_session: false,
                    queued: false,
                },
                now,
                Duration::ZERO,
            );
            assert_eq!(result.is_ok(), accepted);
        }
    }
}

#[cfg(test)]
mod recovered_boot_format {
    use super::*;

    #[test]
    fn a_recovered_boot_stored_as_a_plain_id_still_reads_and_expires_from_the_rotation() {
        let stored =
            r#"{"boot":"a","next":"n","time":"2026-12-08T10:00:00Z","recovered_boots":["b"]}"#;
        let rotation: Rotation = serde_json::from_str(stored).expect("legacy rotation");
        assert_eq!(rotation.recovered_boots.len(), 1);
        assert!(!rotation.recovered_boots[0].used);
        let at = time::macros::datetime!(2026-12-08 10:00 UTC);
        assert!(rotation.issued_online_nonce("b", at + Duration::hours(1)));
        assert!(!rotation.issued_online_nonce("b", at + Duration::hours(25)));
        let json = serde_json::to_string(&rotation).expect("write");
        assert_eq!(
            serde_json::from_str::<Rotation>(&json).expect("read"),
            rotation
        );
    }
}
