//! Request bodies the tests share.

use ck_protocol::{Heartbeat, RecorderState, RecorderStatus, RecordingMode, StickId};

/// A heartbeat of `stick-a`, boot `boot-1`, sent at `sent_at` (RFC 3339).
pub fn heartbeat_body(seq: u64, sent_at: &str) -> Vec<u8> {
    heartbeat_body_with(seq, sent_at, |_| {})
}

/// The same, after `change` has edited the heartbeat.
pub fn heartbeat_body_with(
    seq: u64,
    sent_at: &str,
    change: impl FnOnce(&mut Heartbeat),
) -> Vec<u8> {
    let mut heartbeat = Heartbeat {
        stick_id: StickId::parse("stick-a").expect("id"),
        boot_id: "boot-1".to_owned(),
        seq,
        sent_at: sent_at.parse().expect("time"),
        uptime_s: 60,
        hostname: "pc".to_owned(),
        image_version: "1".to_owned(),
        config_sha256: "0".repeat(64),
        team: "A".to_owned(),
        site: "Lab".to_owned(),
        recording: RecorderStatus {
            mode: RecordingMode::Off,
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
    };
    change(&mut heartbeat);
    serde_json::to_vec(&heartbeat).expect("json")
}

/// A compact P5 event with 128 devices and the widest valid UTF-8 text fields.
pub fn wide_devices_event(seq: u64) -> serde_json::Value {
    use serde_json::json;

    let wide = "\u{1f642}".repeat(80);
    let devices: Vec<_> = (0..128)
        .map(|index| {
            json!({
                "bus": wide,
                "class": wide,
                "name": wide,
                "vendor_product": "ffff:ffff",
                "serial_sha256": format!("{index:064x}"),
                "allowed": false,
                "blocked": false
            })
        })
        .collect();
    json!({
        "stick_id": "stick-a",
        "boot_id": "boot-1",
        "seq": seq,
        "sent_at": "2026-11-12T10:00:00Z",
        "kind": "devices",
        "payload": { "trigger": "selftest", "policy_in_force": true, "devices": devices },
        "prev_hash": "0".repeat(64)
    })
}

pub fn oversized_login_event() -> Vec<u8> {
    let mut event = wide_devices_event(2);
    event["kind"] = serde_json::json!("login");
    event["payload"] = serde_json::json!({ "username": "x".repeat(64 * 1024) });
    serde_json::to_vec(&event).expect("event")
}
