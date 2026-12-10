use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ck_hub::{Hub, Registry, SecretBox, Stick, Store, router};
use ck_protocol::{
    BootMode, ENROL_SECRET_ID, EVENT_SIGNATURE_DOMAIN, Event, EventKind, FIRST_PREV_HASH,
    HEARTBEAT_PATH, HEARTBEAT_SIGNATURE_DOMAIN, KEY_HEADER, KEY_OFFLINE, KEY_ONLINE, Protection,
    SECRET_ID_HEADER, SESSION_PATH, SESSION_SIGNATURE_DOMAIN, SIGNATURE_HEADER,
    SIGNATURE_VERSION_HEADER, SIGNATURE_VERSION_TAGGED, STICK_HEADER, SessionReply, SessionRequest,
    StickId, Token, UPLOAD_START_SIGNATURE_DOMAIN,
};
use http_body_util::BodyExt;
use time::{Duration, OffsetDateTime};
use tower::ServiceExt;

use crate::cosmos_fixture::TestCosmos;

struct Fixture {
    store: Arc<TestCosmos>,
    org: String,
    stick: StickId,
    initial: Token,
    now: Arc<Mutex<OffsetDateTime>>,
    app: Router,
    log: tempfile::NamedTempFile,
    kek: String,
}

impl Fixture {
    fn new() -> Option<Self> {
        Self::new_with(|hub| hub)
    }

    fn new_with(configure: impl FnOnce(Hub) -> Hub) -> Option<Self> {
        let store = Arc::new(TestCosmos::new()?);
        let org = store
            .ensure_organization("default", "Default")
            .expect("org")
            .id;
        let stick = StickId::parse("test-stick").expect("stick ID");
        let initial = ck_crypto::generate_stick_token();
        let credential: Stick = serde_json::from_value(serde_json::json!({
            "stick_id": stick, "token": initial
        }))
        .expect("stick");
        assert!(store.add_stick(&org, credential).expect("register"));
        let now = Arc::new(Mutex::new(time::macros::datetime!(2026-12-08 10:00 UTC)));
        let clock = Arc::clone(&now);
        let log = tempfile::NamedTempFile::new().expect("log");
        let mut kek = [0; 32];
        getrandom::fill(&mut kek).expect("key");
        let kek = base64::engine::general_purpose::STANDARD.encode(kek);
        let hub = Hub::new(
            Registry::empty(),
            store.clone(),
            Some(log.reopen().expect("open log")),
            Box::new(move || *clock.lock().expect("clock")),
        )
        .with_emulator_session_key(SecretBox::from_base64(&kek).expect("key"));
        let app = router(Arc::new(configure(hub)));
        Some(Self {
            store,
            org,
            stick,
            initial,
            now,
            app,
            log,
            kek,
        })
    }

    fn restart(&mut self) {
        let clock = Arc::clone(&self.now);
        let hub = Hub::new(
            Registry::empty(),
            self.store.clone(),
            None,
            Box::new(move || *clock.lock().expect("clock")),
        )
        .with_emulator_session_key(SecretBox::from_base64(&self.kek).expect("key"));
        self.app = router(Arc::new(hub));
    }

    async fn post(
        &self,
        path: &str,
        body: Vec<u8>,
        signature: &str,
        key: Option<(&str, &str)>,
    ) -> (StatusCode, Vec<u8>) {
        self.post_version(
            path,
            body,
            signature,
            key,
            key.map(|_| SIGNATURE_VERSION_TAGGED),
        )
        .await
    }

    async fn post_version(
        &self,
        path: &str,
        body: Vec<u8>,
        signature: &str,
        key: Option<(&str, &str)>,
        version: Option<&str>,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::post(path)
            .header(STICK_HEADER, self.stick.as_str())
            .header(SIGNATURE_HEADER, signature)
            .header("content-type", "application/json");
        if let Some((id, kind)) = key {
            request = request
                .header(SECRET_ID_HEADER, id)
                .header(KEY_HEADER, kind);
        }
        if let Some(version) = version {
            request = request.header(SIGNATURE_VERSION_HEADER, version);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).expect("request"))
            .await
            .expect("response");
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, body.to_vec())
    }

    async fn session(
        &self,
        boot: &str,
        id: &str,
        secret: &Token,
        offline: &[&str],
    ) -> (StatusCode, Vec<u8>) {
        self.session_from(boot, id, secret, offline, &"ab".repeat(32))
            .await
    }

    async fn session_from(
        &self,
        boot: &str,
        id: &str,
        secret: &Token,
        offline: &[&str],
        fingerprint: &str,
    ) -> (StatusCode, Vec<u8>) {
        let body = self.session_body(boot, id, offline, fingerprint);
        let sig =
            ck_crypto::sign_tagged(SESSION_SIGNATURE_DOMAIN, secret.expose().as_bytes(), &body);
        self.post(SESSION_PATH, body, &sig, None).await
    }

    fn session_body(&self, boot: &str, id: &str, offline: &[&str], fingerprint: &str) -> Vec<u8> {
        let request = SessionRequest {
            stick_id: self.stick.clone(),
            boot_id: boot.to_owned(),
            secret_id: id.to_owned(),
            fingerprint_sha256: fingerprint.to_owned(),
            protection: Protection {
                secure_boot: false,
                verity: true,
                signed_uki: true,
                boot_mode: BootMode::Uefi,
            },
            sent_at: (*self.now.lock().expect("clock")).into(),
            offline_boots: offline.iter().map(|boot| (*boot).to_owned()).collect(),
        };
        serde_json::to_vec(&request).expect("session")
    }

    async fn rotate(&self, boot: &str, offline: &[&str]) -> SessionReply {
        let (status, body) = self
            .session(boot, ENROL_SECRET_ID, &self.initial, offline)
            .await;
        assert_eq!(status, StatusCode::OK);
        let reply: SessionReply = serde_json::from_slice(&body).expect("session reply");
        assert!(reply.is_valid());
        reply
    }

    fn event(&self, boot: &str, seq: u64) -> Vec<u8> {
        self.event_of(
            boot,
            seq,
            EventKind::Login,
            serde_json::json!({"platform": "codeforces", "username": "ana"}),
        )
    }

    fn event_of(
        &self,
        boot: &str,
        seq: u64,
        kind: EventKind,
        payload: serde_json::Value,
    ) -> Vec<u8> {
        let event = Event {
            stick_id: self.stick.clone(),
            boot_id: boot.to_owned(),
            seq,
            prev_hash: FIRST_PREV_HASH.to_owned(),
            sent_at: (*self.now.lock().expect("clock")).into(),
            kind,
            payload,
        };
        serde_json::to_vec(&event).expect("event")
    }

    async fn keyed_event(
        &self,
        boot: &str,
        id: &str,
        kind: &str,
        key: &ck_crypto::BootKey,
    ) -> StatusCode {
        let body = self.event(boot, 1);
        let sig = ck_crypto::sign_tagged(EVENT_SIGNATURE_DOMAIN, key.expose(), &body);
        self.post("/api/v1/events", body, &sig, Some((id, kind)))
            .await
            .0
    }

    fn cloned(&self) -> bool {
        // Every instance uses its own real Cosmos container.
        let hub = Hub::new(
            Registry::empty(),
            self.store.clone(),
            None,
            Box::new(OffsetDateTime::now_utc),
        );
        hub.sticks(&self.org).expect("sticks")[0]
            .cloned_at
            .is_some()
    }
}

#[tokio::test]
async fn reports_and_upload_starts_accept_v1_and_their_own_v2_tag() {
    let Some(f) =
        Fixture::new_with(|hub| hub.with_recordings(Arc::new(ck_hub::MemoryBlobs::default()), 30))
    else {
        return;
    };
    let heartbeat = |boot: &str| {
        serde_json::to_vec(&serde_json::json!({
            "stick_id": f.stick, "boot_id": boot, "seq": 1,
            "sent_at": ck_protocol::Timestamp::from(*f.now.lock().expect("clock")),
            "uptime_s": 45, "hostname": "test", "image_version": "test",
            "config_sha256": "0".repeat(64), "team": "Test", "site": "Lab",
            "recording": {"mode": "low", "state": "recording"},
        }))
        .expect("heartbeat")
    };
    let upload = |file: &str| {
        let start = serde_json::json!({
            "file": file, "kind": "video", "size": 6, "sha256": ck_crypto::sha256_hex(b"sample"),
            "started_at": ck_protocol::Timestamp::from(*f.now.lock().expect("clock")),
            "duration_s": 1,
        });
        serde_json::to_vec(&start).expect("upload start")
    };
    let sign = |domain: &[u8], body: &[u8]| {
        ck_crypto::sign_tagged(domain, f.initial.expose().as_bytes(), body)
    };
    for (path, domain, v1, v2) in [
        (
            HEARTBEAT_PATH,
            HEARTBEAT_SIGNATURE_DOMAIN,
            heartbeat("legacy-boot"),
            heartbeat("tagged-boot"),
        ),
        (
            "/api/v1/events",
            EVENT_SIGNATURE_DOMAIN,
            f.event("legacy-boot", 1),
            f.event("tagged-boot", 1),
        ),
        (
            "/api/v1/recordings",
            UPLOAD_START_SIGNATURE_DOMAIN,
            upload("legacy.mkv"),
            upload("tagged.mkv"),
        ),
    ] {
        let v1_sig = sign(b"", &v1);
        assert_eq!(
            f.post(path, v1, &v1_sig, None).await.0,
            StatusCode::OK,
            "{path}"
        );
        let wrong = sign(SESSION_SIGNATURE_DOMAIN, &v2);
        assert_eq!(
            f.post_version(path, v2.clone(), &wrong, None, Some("2"))
                .await
                .0,
            StatusCode::UNAUTHORIZED,
            "{path}",
        );
        let right = sign(domain, &v2);
        assert_eq!(
            f.post_version(path, v2, &right, None, Some("2")).await.0,
            StatusCode::OK,
            "{path}",
        );
    }
}

#[tokio::test]
async fn a_session_is_always_tagged_and_rejects_an_unsupported_version() {
    let Some(f) = Fixture::new() else { return };
    let body = f.session_body("boot-a", ENROL_SECRET_ID, &[], &"ab".repeat(32));
    let signature = ck_crypto::sign_tagged(
        SESSION_SIGNATURE_DOMAIN,
        f.initial.expose().as_bytes(),
        &body,
    );
    assert_eq!(
        f.post_version(SESSION_PATH, body.clone(), &signature, None, Some("3"))
            .await
            .0,
        StatusCode::UNAUTHORIZED,
    );
    let untagged = ck_crypto::sign(&f.initial, &body);
    assert_eq!(
        f.post(SESSION_PATH, body.clone(), &untagged, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.post_version(SESSION_PATH, body, &signature, None, Some("2"))
            .await
            .0,
        StatusCode::OK,
    );
}

#[tokio::test]
async fn rotation_changes_the_secret_and_binds_the_starting_key() {
    let Some(f) = Fixture::new() else { return };
    let reply = f.rotate("boot-a", &[]).await;
    assert_ne!(reply.next_secret, f.initial);
    let (_, stored) = f.store.stick(&f.stick).expect("read").expect("stored");
    let history = serde_json::to_string(&stored.sessions).expect("history");
    assert_eq!(stored.token, Token::new(""));
    assert!(!history.contains(f.initial.expose()));
    assert!(!history.contains(reply.next_secret.expose()));
    assert!(!history.contains(&reply.boot_nonce));
    assert_ne!(reply.next_secret_id, ENROL_SECRET_ID);
    let key = ck_crypto::boot_key(&f.initial, &reply.boot_nonce, &f.stick, "boot-a").expect("key");
    assert_eq!(
        f.keyed_event("boot-a", &reply.next_secret_id, KEY_ONLINE, &key)
            .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.keyed_event("boot-a", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::OK
    );
    let event = f
        .store
        .last_event_of_boot(&f.org, &f.stick, "boot-a")
        .expect("read event")
        .expect("event");
    assert!(event.online_keyed);
    let (status, _) = f
        .session("boot-b", &reply.next_secret_id, &reply.next_secret, &[])
        .await;
    assert_eq!(status, StatusCode::OK);
    let logged = std::fs::read_to_string(f.log.path()).expect("read log");
    assert!(logged.lines().next().is_some());
    assert!(!logged.contains(f.initial.expose()));
    assert!(!logged.contains(reply.next_secret.expose()));
    assert!(!logged.contains(&reply.boot_nonce));
}

#[tokio::test]
async fn a_lost_reply_returns_the_same_keys_for_five_minutes() {
    let Some(f) = Fixture::new() else { return };
    let first = f.rotate("boot-a", &[]).await;
    *f.now.lock().expect("clock") += Duration::minutes(4);
    let second = f.rotate("boot-a", &[]).await;
    assert!(second.next_secret == first.next_secret && second.boot_nonce == first.boot_nonce);
    assert_eq!(second.next_secret_id, first.next_secret_id);
    assert!(!f.cloned());
    *f.now.lock().expect("clock") += Duration::minutes(1);
    let (status, body) = f
        .session_from("boot-a", ENROL_SECRET_ID, &f.initial, &[], &"cd".repeat(32))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, b"rotated");
}

#[tokio::test]
async fn a_reply_lost_to_a_power_cut_is_recovered_on_the_next_boot_until_the_next_secret_is_used() {
    let Some(f) = Fixture::new() else { return };
    let first = f.rotate("boot-a", &[]).await;
    // The stick never stored the reply: after the power cut it boots again with the old secret.
    *f.now.lock().expect("clock") += Duration::hours(2);
    let again = f.rotate("boot-b", &[]).await;
    assert_eq!(again.next_secret_id, first.next_secret_id);
    assert_eq!(again.next_secret, first.next_secret);
    assert!(!f.cloned());
    // The next secret is now used, so the old one is closed for good.
    let (status, _) = f
        .session("boot-c", &first.next_secret_id, &first.next_secret, &[])
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = f.session("boot-d", ENROL_SECRET_ID, &f.initial, &[]).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, b"rotated");
    assert!(f.cloned());
}

#[tokio::test]
async fn a_lost_reply_is_not_recovered_for_another_machine() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    let (status, _) = f
        .session_from("boot-b", ENROL_SECRET_ID, &f.initial, &[], &"cd".repeat(32))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(f.cloned());
}

#[tokio::test]
async fn the_online_boot_and_lost_reply_survive_hub_restart() {
    let Some(mut f) = Fixture::new() else { return };
    let first = f.rotate("boot-a", &[]).await;
    let key = ck_crypto::boot_key(&f.initial, &first.boot_nonce, &f.stick, "boot-a").expect("key");
    f.restart();
    assert_eq!(
        f.keyed_event("boot-a", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::OK
    );
    let recovered = f.rotate("boot-a", &[]).await;
    assert_eq!(recovered.next_secret_id, first.next_secret_id);
    assert_eq!(recovered.next_secret, first.next_secret);
    assert!(recovered.boot_nonce.as_bytes() == first.boot_nonce.as_bytes() && recovered.is_valid());
    let wrong =
        ck_crypto::boot_key(&f.initial, &first.boot_nonce, &f.stick, "boot-b").expect("key");
    assert_eq!(
        f.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &wrong)
            .await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn either_copy_can_be_first_and_the_second_opens_a_clone_alert() {
    for (first, second) in [("real", "copy"), ("copy", "real")] {
        let Some(f) = Fixture::new() else { return };
        let reply = f.rotate(first, &[]).await;
        // A copy runs on other hardware, so its fingerprint differs from the rotating machine's.
        let (status, body) = f
            .session_from(second, ENROL_SECRET_ID, &f.initial, &[], &"cd".repeat(32))
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body, b"rotated");
        assert!(f.cloned());
        let key = ck_crypto::boot_key(&f.initial, &reply.boot_nonce, &f.stick, first).expect("key");
        assert_eq!(
            f.keyed_event(first, ENROL_SECRET_ID, KEY_ONLINE, &key)
                .await,
            StatusCode::OK
        );
        let stored = f
            .store
            .last_event_of_boot(&f.org, &f.stick, first)
            .expect("read")
            .expect("kept");
        assert_eq!(stored.integrity.as_deref(), Some("cloned"));
    }
}

#[tokio::test]
async fn a_disk_copy_cannot_sign_online_as_the_bound_boot() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    let weak_key = ck_crypto::offline_boot_key(&f.initial, &f.stick, "boot-a");
    assert_eq!(
        f.keyed_event("boot-a", ENROL_SECRET_ID, KEY_ONLINE, &weak_key)
            .await,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        f.store
            .last_event_of_boot(&f.org, &f.stick, "boot-a")
            .expect("read")
            .is_none()
    );
    assert!(!f.cloned());
}

#[tokio::test]
async fn a_rotated_secret_cannot_bind_an_unlisted_boot() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    let key = ck_crypto::offline_boot_key(&f.initial, &f.stick, "unlisted");
    assert_eq!(
        f.keyed_event("unlisted", ENROL_SECRET_ID, KEY_OFFLINE, &key)
            .await,
        StatusCode::CONFLICT
    );
    assert!(f.cloned());
    assert!(
        f.store
            .last_event_of_boot(&f.org, &f.stick, "unlisted")
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn a_listed_offline_boot_verifies_as_weak_after_rotation() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &["offline-a"]).await;
    let key = ck_crypto::offline_boot_key(&f.initial, &f.stick, "offline-a");
    let body = f.event_of(
        "offline-a",
        1,
        EventKind::Submission,
        serde_json::json!({
            "platform": "codeforces", "username": "ana", "contest_id": 7,
            "problem": "A", "submission_id": 10
        }),
    );
    let sig = ck_crypto::sign_tagged(EVENT_SIGNATURE_DOMAIN, key.expose(), &body);
    assert_eq!(
        f.post(
            "/api/v1/events",
            body,
            &sig,
            Some((ENROL_SECRET_ID, KEY_OFFLINE))
        )
        .await
        .0,
        StatusCode::OK
    );

    let stored = f
        .store
        .last_event_of_boot(&f.org, &f.stick, "offline-a")
        .expect("read")
        .expect("kept");
    assert_eq!(stored.integrity.as_deref(), Some("offline-keyed"));
    assert!(!stored.online_keyed);
    assert_eq!(
        f.store
            .submission_events(&f.org)
            .expect("submissions")
            .len(),
        1,
        "an offline submission remains visible as weak evidence",
    );
    assert!(!f.cloned());
}

#[tokio::test]
async fn a_boot_bound_before_rotation_stays_weak_and_cannot_rebind() {
    let Some(f) = Fixture::new() else { return };
    let weak = ck_crypto::offline_boot_key(&f.initial, &f.stick, "earlier");
    assert_eq!(
        f.keyed_event("earlier", ENROL_SECRET_ID, KEY_OFFLINE, &weak)
            .await,
        StatusCode::OK
    );
    let (_, stored) = f.store.stick(&f.stick).expect("read").expect("stored");
    assert_eq!(stored.token, Token::new(""));
    let reply = f.rotate("boot-a", &[]).await;
    let body = f.event("earlier", 2);
    let sig = ck_crypto::sign_tagged(EVENT_SIGNATURE_DOMAIN, weak.expose(), &body);
    assert_eq!(
        f.post(
            "/api/v1/events",
            body,
            &sig,
            Some((ENROL_SECRET_ID, KEY_OFFLINE))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, body) = f
        .session("earlier", &reply.next_secret_id, &reply.next_secret, &[])
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, b"rotated");
}

#[tokio::test]
async fn the_legacy_token_is_refused_after_the_first_session() {
    let Some(f) = Fixture::new() else { return };
    let body = f.event("legacy", 1);
    let sig = ck_crypto::sign(&f.initial, &body);
    assert_eq!(
        f.post("/api/v1/events", body, &sig, None).await.0,
        StatusCode::OK
    );
    f.rotate("boot-a", &[]).await;
    let body = f.event("legacy", 2);
    let sig = ck_crypto::sign(&f.initial, &body);
    assert_eq!(
        f.post("/api/v1/events", body, &sig, None).await.0,
        StatusCode::CONFLICT
    );
    assert!(f.cloned());
}

#[tokio::test]
async fn bad_session_signatures_and_repeated_attempts_are_refused() {
    let Some(f) = Fixture::new() else { return };
    let wrong = ck_crypto::generate_stick_token();
    let mut limited = false;
    for _ in 0..15 {
        let (status, _) = f.session("boot-a", ENROL_SECRET_ID, &wrong, &[]).await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(limited);
    assert!(!f.cloned());
}

/// A power cut after each rotation: the stick never saw the reply and boots again with the old secret.
async fn recover(f: &Fixture, boot: &str, fingerprint: &str) -> (StatusCode, Vec<u8>) {
    f.session_from(boot, ENROL_SECRET_ID, &f.initial, &[], fingerprint)
        .await
}

fn recovered_key(f: &Fixture, reply: &SessionReply, boot: &str) -> ck_crypto::BootKey {
    ck_crypto::boot_key(&f.initial, &reply.boot_nonce, &f.stick, boot).expect("key")
}

#[tokio::test]
async fn a_recovered_boot_keeps_signing_for_the_boot_and_then_expires() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    *f.now.lock().expect("clock") += Duration::hours(2);
    let again = f.rotate("boot-b", &[]).await;
    let key = recovered_key(&f, &again, "boot-b");
    *f.now.lock().expect("clock") += Duration::hours(23);
    assert_eq!(
        f.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::OK
    );
    assert!(!f.cloned());
    *f.now.lock().expect("clock") += Duration::hours(2);
    assert_eq!(
        f.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_recovered_boot_signing_after_the_original_boot_is_a_clone() {
    let Some(f) = Fixture::new() else { return };
    let first = f.rotate("boot-a", &[]).await;
    let (_, body) = recover(&f, "boot-b", &"ab".repeat(32)).await;
    let reply: SessionReply = serde_json::from_slice(&body).expect("reply");
    let original = recovered_key(&f, &first, "boot-a");
    assert_eq!(
        f.keyed_event("boot-a", ENROL_SECRET_ID, KEY_ONLINE, &original)
            .await,
        StatusCode::OK
    );
    assert!(!f.cloned());
    let key = recovered_key(&f, &reply, "boot-b");
    assert_eq!(
        f.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::CONFLICT
    );
    assert!(f.cloned());
}

#[tokio::test]
async fn the_recovered_boots_of_one_rotation_are_capped_and_a_full_list_is_a_clone() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    for boot in ["boot-1", "boot-2", "boot-3", "boot-4"] {
        let (status, _) = recover(&f, boot, &"ab".repeat(32)).await;
        assert_eq!(status, StatusCode::OK, "{boot}");
    }
    assert!(!f.cloned());
    // A boot already on the list asks again without using a place.
    assert_eq!(
        recover(&f, "boot-4", &"ab".repeat(32)).await.0,
        StatusCode::OK
    );
    assert!(!f.cloned());
    let (status, body) = recover(&f, "boot-5", &"ab".repeat(32)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body, b"rotated");
    assert!(f.cloned());
}

#[tokio::test]
async fn expired_unused_recoveries_free_their_places() {
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    for boot in ["boot-1", "boot-2", "boot-3", "boot-4"] {
        assert_eq!(recover(&f, boot, &"ab".repeat(32)).await.0, StatusCode::OK);
    }
    *f.now.lock().expect("clock") += Duration::hours(25);
    assert_eq!(
        recover(&f, "boot-5", &"ab".repeat(32)).await.0,
        StatusCode::OK
    );
    assert!(!f.cloned());
}

#[tokio::test]
async fn a_second_holder_of_a_used_recovery_is_a_clone() {
    // The copy runs on a machine with the same fingerprint (it is a hash, not a secret).
    let Some(f) = Fixture::new() else { return };
    f.rotate("boot-a", &[]).await;
    let real = f.session("boot-b", ENROL_SECRET_ID, &f.initial, &[]).await;
    assert_eq!(real.0, StatusCode::OK);
    let real_reply: SessionReply = serde_json::from_slice(&real.1).expect("reply");
    let real_key = recovered_key(&f, &real_reply, "boot-b");
    let copy = recover(&f, "boot-c", &"ab".repeat(32)).await;
    assert_eq!(copy.0, StatusCode::OK);
    let copy_reply: SessionReply = serde_json::from_slice(&copy.1).expect("reply");
    let copy_key = recovered_key(&f, &copy_reply, "boot-c");
    // The first to sign is taken as the stick; the other holder is the clone.
    assert_eq!(
        f.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &real_key)
            .await,
        StatusCode::OK
    );
    assert!(!f.cloned());
    assert_eq!(
        f.keyed_event("boot-c", ENROL_SECRET_ID, KEY_ONLINE, &copy_key)
            .await,
        StatusCode::CONFLICT
    );
    assert!(f.cloned());
}

#[tokio::test]
async fn a_recovery_after_use_and_the_original_boot_after_use_are_clones() {
    let Some(f) = Fixture::new() else { return };
    let first = f.rotate("boot-a", &[]).await;
    let (_, body) = recover(&f, "boot-b", &"ab".repeat(32)).await;
    let reply: SessionReply = serde_json::from_slice(&body).expect("reply");
    let key = recovered_key(&f, &reply, "boot-b");
    assert_eq!(
        f.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::OK
    );
    // The real stick shows up after the recovered nonce was used.
    let original = recovered_key(&f, &first, "boot-a");
    assert_eq!(
        f.keyed_event("boot-a", ENROL_SECRET_ID, KEY_ONLINE, &original)
            .await,
        StatusCode::CONFLICT
    );
    assert!(f.cloned());
    let Some(g) = Fixture::new() else { return };
    g.rotate("boot-a", &[]).await;
    let (_, body) = recover(&g, "boot-b", &"ab".repeat(32)).await;
    let reply: SessionReply = serde_json::from_slice(&body).expect("reply");
    let key = recovered_key(&g, &reply, "boot-b");
    assert_eq!(
        g.keyed_event("boot-b", ENROL_SECRET_ID, KEY_ONLINE, &key)
            .await,
        StatusCode::OK
    );
    assert_eq!(
        recover(&g, "boot-c", &"ab".repeat(32)).await.0,
        StatusCode::CONFLICT
    );
    assert!(g.cloned());
}

#[tokio::test]
async fn untagged_signatures_are_refused_only_when_the_setting_is_on() {
    for refuse in [false, true] {
        let Some(f) = Fixture::new_with(|hub| hub.with_refused_untagged_signatures(refuse)) else {
            return;
        };
        let sign = |domain: &[u8], body: &[u8]| {
            ck_crypto::sign_tagged(domain, f.initial.expose().as_bytes(), body)
        };
        let (v1, v2) = (f.event("legacy-boot", 1), f.event("tagged-boot", 1));
        let v1_sig = sign(b"", &v1);
        let expected = if refuse {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::OK
        };
        assert_eq!(
            f.post("/api/v1/events", v1, &v1_sig, None).await.0,
            expected,
            "refuse={refuse}"
        );
        let v2_sig = sign(EVENT_SIGNATURE_DOMAIN, &v2);
        assert_eq!(
            f.post_version("/api/v1/events", v2, &v2_sig, None, Some("2"))
                .await
                .0,
            StatusCode::OK,
            "refuse={refuse}"
        );
    }
}
