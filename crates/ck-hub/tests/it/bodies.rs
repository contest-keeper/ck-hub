//! Request bodies the tests share.

use ck_protocol::{Heartbeat, RecorderState, RecorderStatus, RecordingMode, StickId};

/// A heartbeat of `stick-a`, boot `boot-1`, sent at `sent_at` (RFC 3339).
pub fn heartbeat_body(seq: u64, sent_at: &str) -> Vec<u8> {
    serde_json::to_vec(&Heartbeat {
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
    })
    .expect("json")
}
