//! The windows in which a stick's network fallback was open, from the `Fallback` events the Hub kept.

use ck_protocol::{EventKind, FallbackReason, FallbackReport, FallbackState};
use serde::Serialize;
use time::OffsetDateTime;

use crate::store::StoredEvent;

/// How many windows a stick view lists, newest first.
const SHOWN: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FallbackWindow {
    /// `open`; `closed`; or `lost` when the stick rebooted or opened again before it reported a
    /// close, so the end is not known.
    pub state: &'static str,
    /// By the stick's clock.
    #[serde(with = "time::serde::rfc3339")]
    pub opened_at: OffsetDateTime,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub closed_at: Option<OffsetDateTime>,
    pub ssid: Option<String>,
    /// SHA-256 of the access point's address: tells access points apart without storing it.
    pub bssid_sha256: Option<String>,
    pub closed_reason: Option<&'static str>,
    #[serde(skip)]
    boot_id: String,
}

fn at(report: &FallbackReport) -> OffsetDateTime {
    report.at.as_offset_date_time()
}

/// The windows, newest first. Reports are paired by the time the stick put in them, not by when
/// they arrived: a resent event can arrive late. A close with no open before it is ignored.
pub fn windows(stored: &[StoredEvent], boot: Option<&str>) -> Vec<FallbackWindow> {
    let mut reports: Vec<(FallbackReport, &str)> = stored
        .iter()
        .filter(|s| s.event.kind == EventKind::Fallback)
        .filter_map(|s| {
            let report: FallbackReport = serde_json::from_value(s.event.payload.clone()).ok()?;
            Some((report, s.event.boot_id.as_str()))
        })
        .collect();
    reports.sort_by_key(|(report, _)| at(report));

    let mut found: Vec<FallbackWindow> = Vec::new();
    for (report, boot_id) in reports {
        let last_open = found.last_mut().filter(|w| w.state == "open");
        match report.state {
            FallbackState::Opened => {
                if let Some(previous) = last_open {
                    previous.state = "lost";
                }
                found.push(FallbackWindow {
                    state: "open",
                    opened_at: at(&report),
                    closed_at: None,
                    ssid: report.ssid,
                    bssid_sha256: report.bssid_sha256,
                    closed_reason: None,
                    boot_id: boot_id.to_owned(),
                });
            }
            FallbackState::Closed => {
                if let Some(open) = last_open {
                    open.state = "closed";
                    open.closed_at = Some(at(&report));
                    open.closed_reason = Some(match report.reason {
                        FallbackReason::ContestOver => "contest_over",
                        _ => "hub_back",
                    });
                }
            }
            _ => {}
        }
    }
    // Open in an earlier boot: the stick went down with it open, and what became of it is unknown.
    for window in &mut found {
        if window.state == "open" && Some(window.boot_id.as_str()) != boot {
            window.state = "lost";
        }
    }
    found.reverse();
    found.truncate(SHOWN);
    found
}

/// The warning for an organizer while the fallback is open on the stick's current boot.
pub fn open_warning(windows: &[FallbackWindow]) -> Option<String> {
    let open = windows.first().filter(|w| w.state == "open")?;
    Some(format!(
        "The network fallback is open since {}{}: the stick could not reach the Hub or the judges.",
        open.opened_at.time(),
        open.ssid
            .as_deref()
            .map(|s| format!(" on {s}"))
            .unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, FIRST_PREV_HASH, StickId};
    use serde_json::json;

    use super::*;

    fn event(boot: &str, seq: u64, state: &str, reason: &str, minute: i64) -> StoredEvent {
        let at = OffsetDateTime::from_unix_timestamp(1_800_000_000 + minute * 60).expect("time");
        StoredEvent {
            received_at: at,
            integrity: None,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: boot.to_owned(),
                seq,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: at.into(),
                kind: EventKind::Fallback,
                payload: json!({ "state": state, "at": at.format(&time::format_description::well_known::Rfc3339).expect("text"), "reason": reason, "ssid": "Lab" }),
            },
        }
    }

    const OPEN: &str = "hub_and_judges_unreachable";

    #[test]
    fn an_open_window_closes_and_a_late_close_still_pairs() {
        // The close arrived before the open (a resent event): paired by the stick's time.
        let kept = [
            event("b1", 2, "closed", "hub_back", 10),
            event("b1", 1, "opened", OPEN, 0),
        ];
        let shown = windows(&kept, Some("b1"));
        assert_eq!(shown.len(), 1);
        assert_eq!(
            (shown[0].state, shown[0].closed_reason),
            ("closed", Some("hub_back"))
        );
        assert_eq!(open_warning(&shown), None);

        let open = windows(&kept[1..], Some("b1"));
        assert_eq!(open[0].state, "open");
        assert!(open_warning(&open).expect("warning").contains("on Lab"));
    }

    #[test]
    fn a_window_left_open_by_a_reboot_or_a_new_open_is_lost_not_open() {
        let kept = [
            event("b1", 1, "opened", OPEN, 0),
            event("b1", 2, "opened", OPEN, 5),
            event("b1", 3, "closed", "contest_over", 9),
            event("b2", 1, "closed", "hub_back", 20),
            event("b2", 2, "opened", OPEN, 30),
        ];
        let states = |boot| {
            windows(&kept, Some(boot))
                .iter()
                .map(|w| w.state)
                .collect::<Vec<_>>()
        };
        assert_eq!(states("b2"), ["open", "closed", "lost"]);
        // The stick is on a later boot, so the last window cannot still be open.
        assert_eq!(states("b3"), ["lost", "closed", "lost"]);
        // An orphan close alone makes no window.
        assert!(windows(&kept[3..4], Some("b2")).is_empty());
    }
}
