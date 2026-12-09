//! The latest self-test a stick reported, from the `SelfTest` events the Hub kept.

use ck_protocol::{EventKind, SelfTestReport, SelfTestTrigger};
use serde::Serialize;
use time::OffsetDateTime;

use crate::store::StoredEvent;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailedCheck {
    pub name: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelfTestView {
    /// `green`, `amber` or `red`: red when a check failed; amber when every check passed but the
    /// result is from an earlier boot or holds no check; green otherwise.
    pub status: &'static str,
    pub trigger: &'static str,
    pub checks: usize,
    pub failing: Vec<FailedCheck>,
    /// When the Hub received it.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// `false` when the result is from an earlier boot than the stick's current one.
    pub this_boot: bool,
}

/// The newest valid report: of the current boot when there is one (highest seq, since resent events
/// can arrive late), else the latest received of an earlier boot.
pub fn latest(stored: &[StoredEvent], boot: Option<&str>) -> Option<SelfTestView> {
    // Only reports that read: an unreadable newer one must not hide an older result.
    let tests = || {
        stored
            .iter()
            .filter(|s| s.event.kind == EventKind::SelfTest)
            .filter_map(|s| {
                let report: SelfTestReport =
                    serde_json::from_value(s.event.payload.clone()).ok()?;
                Some((s, report))
            })
    };
    let this_boot = tests()
        .filter(|(s, _)| Some(s.event.boot_id.as_str()) == boot)
        .max_by_key(|(s, _)| s.event.seq);
    let ((newest, report), this_boot) = match this_boot {
        Some(found) => (found, true),
        None => (tests().max_by_key(|(s, _)| s.received_at)?, false),
    };
    let failing: Vec<FailedCheck> = report
        .checks
        .iter()
        .filter(|c| !c.ok)
        .map(|c| FailedCheck {
            name: c.name.clone(),
            detail: c.detail.clone(),
        })
        .collect();
    let status = if !failing.is_empty() {
        "red"
    } else if !this_boot || report.checks.is_empty() {
        "amber"
    } else {
        "green"
    };
    Some(SelfTestView {
        status,
        trigger: match report.trigger {
            SelfTestTrigger::Boot => "boot",
            SelfTestTrigger::Command => "command",
            SelfTestTrigger::Schedule => "schedule",
            _ => "other",
        },
        checks: report.checks.len(),
        failing,
        at: newest.received_at,
        this_boot,
    })
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, FIRST_PREV_HASH, StickId};
    use serde_json::{Value, json};

    use super::*;

    fn event(boot: &str, seq: u64, seconds: i64, payload: Value) -> StoredEvent {
        let at = OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds).expect("time");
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
                kind: EventKind::SelfTest,
                payload,
            },
        }
    }

    fn report(oks: &[bool]) -> Value {
        let checks: Vec<Value> = oks
            .iter()
            .enumerate()
            .map(|(n, ok)| json!({ "name": format!("c{n}"), "ok": ok, "detail": (!ok).then_some("broken"), "duration_ms": 1 }))
            .collect();
        json!({ "trigger": "command", "checks": checks })
    }

    #[test]
    fn colour_and_the_check_that_failed() {
        let one = |payload| [event("b1", 2, 0, payload)];
        let green = latest(&one(report(&[true, true])), Some("b1")).expect("report");
        assert_eq!((green.status, green.checks), ("green", 2));
        let red = latest(&one(report(&[true, false])), Some("b1")).expect("report");
        assert_eq!(red.status, "red");
        assert_eq!(red.failing[0].name, "c1");
        assert_eq!(red.failing[0].detail.as_deref(), Some("broken"));
        // Nothing was checked: not green.
        assert_eq!(
            latest(&one(report(&[])), Some("b1"))
                .expect("report")
                .status,
            "amber"
        );
        // Not a self-test the protocol knows: nothing is shown, and it hides no older result.
        assert_eq!(latest(&one(json!({ "checks": 3 })), Some("b1")), None);
        let kept = [
            event("b1", 1, 0, report(&[false])),
            event("b1", 2, 5, json!({ "checks": 3 })),
        ];
        assert_eq!(latest(&kept, Some("b1")).expect("report").status, "red");
    }

    #[test]
    fn the_current_boot_wins_by_seq_and_an_earlier_boot_is_amber() {
        // A resent seq 3 arrives before seq 5 in the log; seq 5 is still the newest.
        let kept = [
            event("b2", 5, 10, report(&[false])),
            event("b2", 3, 20, report(&[true])),
        ];
        assert_eq!(latest(&kept, Some("b2")).expect("report").status, "red");
        // A new boot that has not run one yet shows the old result, marked old.
        let old = latest(&kept, Some("b3")).expect("report");
        assert!(!old.this_boot);
        let passed = [event("b2", 3, 20, report(&[true]))];
        assert_eq!(latest(&passed, Some("b3")).expect("report").status, "amber");
        assert_eq!(latest(&passed, None).expect("report").status, "amber");
        assert_eq!(latest(&[], Some("b3")), None);
    }
}
