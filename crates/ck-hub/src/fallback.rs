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
    pub closed_reason: Option<&'static str>,
    #[serde(skip)]
    boot_id: String,
}

fn at(report: &FallbackReport) -> OffsetDateTime {
    report.at.as_offset_date_time()
}

/// The windows, newest first. Reports are ordered by boot (the first one the Hub received of it) and
/// then by seq, never by the stick's clock, which can restart at a reboot; so a resent event that
/// arrives late still pairs, and a repeat of one is ignored. A close with no open before it is ignored.
pub fn windows(stored: &[StoredEvent], boot: Option<&str>) -> Vec<FallbackWindow> {
    let mut reports: Vec<(&StoredEvent, FallbackReport)> = Vec::new();
    for item in stored
        .iter()
        .filter(|s| s.event.kind == EventKind::Fallback)
    {
        let Ok(report) = serde_json::from_value(item.event.payload.clone()) else {
            continue;
        };
        let repeat = reports.iter().any(|(seen, _)| {
            (&seen.event.boot_id, seen.event.seq) == (&item.event.boot_id, item.event.seq)
        });
        if !repeat {
            reports.push((item, report));
        }
    }
    let first_seen = |boot: &str| {
        reports
            .iter()
            .filter(|(s, _)| s.event.boot_id == boot)
            .map(|(s, _)| s.received_at)
            .min()
    };
    let mut order: Vec<_> = reports
        .iter()
        .map(|(s, _)| {
            (
                first_seen(&s.event.boot_id),
                s.event.boot_id.clone(),
                s.event.seq,
            )
        })
        .collect();
    let mut keyed: Vec<_> = reports.into_iter().zip(order.drain(..)).collect();
    keyed.sort_by(|(_, a), (_, b)| a.cmp(b));
    let reports = keyed
        .into_iter()
        .map(|((s, report), _)| (report, s.event.boot_id.as_str()));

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
                        FallbackReason::HubBack => "hub_back",
                        _ => "other",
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
        "The network fallback is open since {:02}:{:02} UTC{}: the stick could not reach the Hub or the judges.",
        open.opened_at.hour(),
        open.opened_at.minute(),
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
            // A repeat of the open must not turn the window into a lost one.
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
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].state, "open");
        assert!(open_warning(&open).expect("warning").contains("on Lab"));
    }

    #[test]
    fn a_clock_that_restarts_at_a_reboot_does_not_reorder_the_boots() {
        // The second boot opens at an earlier stick time than the first (no clock yet): still newer.
        let mut later = event("b2", 1, "opened", OPEN, -50);
        later.received_at += time::Duration::hours(1);
        let kept = [event("b1", 1, "opened", OPEN, 0), later];
        let shown = windows(&kept, Some("b2"));
        assert_eq!(
            shown.iter().map(|w| w.state).collect::<Vec<_>>(),
            ["open", "lost"]
        );
        assert!(open_warning(&shown).is_some());
    }

    #[test]
    fn two_boots_first_heard_at_the_same_moment_do_not_interleave() {
        // A queue flushed after an outage delivers both boots at once.
        let kept = [
            event("b1", 1, "opened", OPEN, 0),
            event("b2", 1, "opened", OPEN, 20),
            event("b1", 2, "closed", "hub_back", 10),
            event("b2", 2, "closed", "contest_over", 30),
        ];
        let shown = windows(&kept, Some("b2"));
        assert_eq!(
            shown
                .iter()
                .map(|w| (w.state, w.closed_reason))
                .collect::<Vec<_>>(),
            [
                ("closed", Some("contest_over")),
                ("closed", Some("hub_back"))
            ]
        );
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
        assert_eq!(windows(&kept[3..4], Some("b2")), []);
    }
}
