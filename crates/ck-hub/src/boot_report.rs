//! What a stick says about its own protection, read from the `Boot` event of its current boot.
//! The stick's word only: a changed OS can send any value, so the page says "reported".

use ck_protocol::{BootMode, BootReport, EventKind, Protection};
use serde::Serialize;

use crate::store::StoredEvent;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootProtection {
    /// `full`, `partial` or `none`, from the three flags and the boot mode.
    pub level: &'static str,
    pub secure_boot: bool,
    pub verity: bool,
    pub signed_uki: bool,
    pub boot_mode: &'static str,
    /// What identifies the stick's hardware and image on this boot; 64 hex digits.
    pub fingerprint_sha256: String,
}

/// The protection the stick reported at the start of boot `boot`. `None` when the Hub has no
/// `Boot` event of that boot: never the level of an earlier boot, which could be the stronger one.
pub fn of_boot(stored: &[StoredEvent], boot: Option<&str>) -> Option<BootProtection> {
    let boot = boot?;
    // Resent events can arrive late, so the first one by seq is the stick's own, not the last received.
    let report: BootReport = stored
        .iter()
        .filter(|s| s.event.kind == EventKind::Boot && s.event.boot_id == boot)
        .min_by_key(|s| s.event.seq)
        .and_then(|s| serde_json::from_value(s.event.payload.clone()).ok())?;
    let p = report.protection;
    Some(BootProtection {
        level: protection_level(p),
        secure_boot: p.secure_boot,
        verity: p.verity,
        signed_uki: p.signed_uki,
        boot_mode: match p.boot_mode {
            BootMode::Uefi => "uefi",
            BootMode::Bios => "bios",
            _ => "unknown",
        },
        fingerprint_sha256: report.fingerprint_sha256,
    })
}

pub(crate) fn protection_level(p: Protection) -> &'static str {
    if p.secure_boot && p.verity && p.signed_uki && p.boot_mode == BootMode::Uefi {
        "full"
    } else if p.secure_boot || p.verity || p.signed_uki {
        "partial"
    } else {
        "none"
    }
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, FIRST_PREV_HASH, StickId};
    use serde_json::json;
    use time::OffsetDateTime;

    use super::*;

    fn boot_event(boot: &str, seq: u64, secure: bool) -> StoredEvent {
        let at = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        StoredEvent {
            received_at: at,
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: boot.to_owned(),
                seq,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: at.into(),
                kind: EventKind::Boot,
                payload: json!({
                    "image_version": "1", "fingerprint_sha256": "a".repeat(64), "clean_shutdown": true,
                    "protection": { "secure_boot": secure, "verity": secure, "signed_uki": secure, "boot_mode": "uefi" },
                }),
            },
        }
    }

    #[test]
    fn the_first_boot_event_counts_and_only_of_the_asked_boot() {
        // A later Boot event of the same boot must not upgrade the level, whatever order they arrive in.
        let kept = [boot_event("b1", 2, true), boot_event("b1", 1, false)];
        assert_eq!(of_boot(&kept, Some("b1")).expect("level").level, "none");
        assert_eq!(of_boot(&kept, Some("b2")), None);
        assert_eq!(of_boot(&kept, None), None);
    }
}
