//! What an organizer should look at on a stick inside its contest window (W1 1.7): every reboot,
//! events that were never recovered, a full queue, and each network fallback. The stick page shows
//! them as warnings; the jury report (W8a) reads the same list.

use std::collections::HashMap;

use serde::Serialize;
use time::OffsetDateTime;

use crate::fallback::FallbackWindow;
use crate::store::{Hole, HoleState, StoredEvent};

/// More distinct boots than this outside the contest window is boot churn, which can mean a reset
/// hash chain or a credential used on several machines.
pub const MAX_NORMAL_BOOTS: usize = 5;
/// Reboot flags listed one by one; a stick that makes thousands of boot IDs gets one line more.
const MAX_REBOOT_FLAGS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Flag {
    /// `reboot`, `boot_churn`, `lost_events`, `queue_full` or `fallback`.
    pub kind: &'static str,
    pub text: String,
}

/// When a boot of the stick was first heard of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootStart {
    pub boot_id: String,
    pub first_seen: OffsetDateTime,
}

pub struct Input<'a> {
    /// The stick's contest window; without one only the flags that do not need it are made.
    pub window: Option<(OffsetDateTime, OffsetDateTime)>,
    /// Oldest first.
    pub boots: &'a [BootStart],
    pub holes: &'a [Hole],
    pub queue_full_since: Option<OffsetDateTime>,
    /// Newest first, as [`crate::fallback::windows`] gives them.
    pub fallback: &'a [FallbackWindow],
}

/// The boots in `stored`, oldest first, each with when the Hub first heard of it.
///
/// shortcut: boots come from events, so a boot that sent a heartbeat and no event is not counted;
/// the first event of every boot becomes `Boot` with W2 2.2.
#[must_use]
pub fn boot_starts(stored: &[StoredEvent]) -> Vec<BootStart> {
    let mut first: HashMap<&str, OffsetDateTime> = HashMap::new();
    for item in stored {
        let at = first
            .entry(item.event.boot_id.as_str())
            .or_insert(item.received_at);
        *at = (*at).min(item.received_at);
    }
    let mut boots: Vec<BootStart> = first
        .into_iter()
        .map(|(boot_id, first_seen)| BootStart {
            boot_id: boot_id.to_owned(),
            first_seen,
        })
        .collect();
    boots.sort_by(|a, b| (a.first_seen, &a.boot_id).cmp(&(b.first_seen, &b.boot_id)));
    boots
}

fn hhmm(at: OffsetDateTime) -> String {
    format!("{:02}:{:02} UTC", at.hour(), at.minute())
}

fn inside(window: Option<(OffsetDateTime, OffsetDateTime)>, at: OffsetDateTime) -> bool {
    window.is_some_and(|(start, end)| start <= at && at <= end)
}

#[must_use]
pub fn window_flags(input: &Input<'_>) -> Vec<Flag> {
    let mut found = Vec::new();
    let window = input.window;

    // The first boot ever heard of is not a reboot, even when it began inside the window.
    let reboots: Vec<&BootStart> = input
        .boots
        .iter()
        .skip(1)
        .filter(|boot| inside(window, boot.first_seen))
        .collect();
    for boot in reboots.iter().take(MAX_REBOOT_FLAGS) {
        found.push(Flag {
            kind: "reboot",
            text: format!("The stick rebooted at {}.", hhmm(boot.first_seen)),
        });
    }
    if reboots.len() > MAX_REBOOT_FLAGS {
        found.push(Flag {
            kind: "reboot",
            text: format!(
                "{} more reboots inside the contest window.",
                reboots.len() - MAX_REBOOT_FLAGS
            ),
        });
    }

    // Reboots inside the window are flagged one by one above; only the rest counts as churn.
    let outside = input
        .boots
        .iter()
        .filter(|boot| !inside(window, boot.first_seen))
        .count();
    if outside > MAX_NORMAL_BOOTS {
        // Guard: repeated reboots or rotated boot IDs reset the per-boot hash chain and sequence budget.
        found.push(Flag {
            kind: "boot_churn",
            text: format!(
                "Anomalous boot churn: {outside} distinct boot IDs seen from this stick."
            ),
        });
    }

    for hole in input.holes {
        let dropped = match hole.state {
            HoleState::GaveUp => "the Hub asked for them and the stick did not send them",
            HoleState::Lost => "the stick said it cannot send them",
            HoleState::Open | HoleState::Filled => continue,
        };
        if window.is_some_and(|w| !boot_overlaps(input.boots, &hole.boot_id, w)) {
            continue;
        }
        found.push(Flag {
            kind: "lost_events",
            text: format!(
                "Events {} to {} of boot {} were never received: {dropped}.",
                hole.from_seq, hole.to_seq, hole.boot_id
            ),
        });
    }

    if let Some(since) = input.queue_full_since {
        found.push(Flag {
            kind: "queue_full",
            text: format!(
                "The stick's report queue is full since {}: new reports are refused until it drains.",
                hhmm(since)
            ),
        });
    }

    if let Some((start, end)) = window {
        // An open window is already warned about by `fallback::open_warning`.
        for shown in input.fallback.iter().filter(|w| w.state != "open") {
            let to = shown.closed_at.unwrap_or(shown.opened_at);
            if shown.opened_at <= end && to >= start {
                found.push(Flag {
                    kind: "fallback",
                    text: format!(
                        "The network fallback was open from {}{}{}.",
                        hhmm(shown.opened_at),
                        shown.closed_at.map_or_else(
                            || " (the end is unknown)".to_owned(),
                            |at| format!(" to {}", hhmm(at))
                        ),
                        shown
                            .ssid
                            .as_deref()
                            .map(|s| format!(" on {s}"))
                            .unwrap_or_default()
                    ),
                });
            }
        }
    }
    found
}

/// Whether `boot` ran at some time inside `window`: from when it was first heard of until the next
/// boot was. A boot the Hub has no start for is kept, so nothing is hidden for lack of a time.
fn boot_overlaps(
    boots: &[BootStart],
    boot: &str,
    (start, end): (OffsetDateTime, OffsetDateTime),
) -> bool {
    let Some(at) = boots.iter().position(|b| b.boot_id == boot) else {
        return true;
    };
    let ended = boots.get(at + 1).map(|next| next.first_seen);
    boots[at].first_seen <= end && ended.is_none_or(|ended| ended >= start)
}

#[cfg(test)]
mod tests {
    use time::Duration;

    use super::*;

    fn at(minute: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time")
            + Duration::minutes(minute)
    }

    fn boots(minutes: &[i64]) -> Vec<BootStart> {
        minutes
            .iter()
            .enumerate()
            .map(|(i, m)| BootStart {
                boot_id: format!("b{i}"),
                first_seen: at(*m),
            })
            .collect()
    }

    fn input(boots: &[BootStart]) -> Input<'_> {
        Input {
            window: Some((at(100), at(400))),
            boots,
            holes: &[],
            queue_full_since: None,
            fallback: &[],
        }
    }

    fn kinds(flags: &[Flag]) -> Vec<&'static str> {
        flags.iter().map(|f| f.kind).collect()
    }

    fn hole(boot: &str, state: HoleState) -> Hole {
        Hole {
            stick_id: ck_protocol::StickId::parse("03c9f556").expect("id"),
            boot_id: boot.to_owned(),
            found_from: 3,
            from_seq: 3,
            to_seq: 5,
            attempts: 3,
            last_asked: at(0),
            state,
        }
    }

    #[test]
    fn every_reboot_inside_the_window_is_flagged_and_the_first_boot_is_not() {
        // b0 before the window, b1 to b3 inside it, b4 after it.
        let kept = boots(&[0, 150, 200, 300, 500]);
        let flags = window_flags(&input(&kept));
        assert_eq!(kinds(&flags), ["reboot", "reboot", "reboot"]);
        // A stick whose very first boot is inside the window has nothing to compare with.
        let first = boots(&[150]);
        assert_eq!(window_flags(&input(&first)), Vec::<Flag>::new());
        // Without a window nothing is a reboot of the contest.
        let mut none = input(&kept);
        none.window = None;
        assert_eq!(window_flags(&none), Vec::<Flag>::new());
    }

    #[test]
    fn six_reboots_in_the_window_are_flagged_one_by_one_and_are_not_churn() {
        let kept = boots(&[0, 110, 120, 130, 140, 150, 160]);
        let flags = window_flags(&input(&kept));
        assert_eq!(flags.iter().filter(|f| f.kind == "reboot").count(), 6);
        assert!(flags.iter().all(|f| f.kind != "boot_churn"));
    }

    #[test]
    fn churn_counts_only_boots_outside_the_window_and_a_flood_of_reboots_is_capped() {
        let outside = boots(&[0, 1, 2, 3, 4, 5]);
        assert_eq!(kinds(&window_flags(&input(&outside))), ["boot_churn"]);
        let mut none = input(&outside);
        none.window = None;
        let flags = window_flags(&none);
        assert_eq!(kinds(&flags), ["boot_churn"]);
        assert!(flags[0].text.contains("6 distinct boot IDs"));

        let minutes: Vec<i64> = (0..60).map(|i| 100 + i).collect();
        let flood = boots(&minutes);
        let flags = window_flags(&input(&flood));
        assert_eq!(flags.len(), MAX_REBOOT_FLAGS + 1);
        assert!(flags.last().expect("last").text.contains("39 more"));
    }

    #[test]
    fn only_events_that_were_given_up_on_are_flagged_and_only_in_the_window() {
        let kept = boots(&[0, 200, 500]);
        let holes = [
            hole("b0", HoleState::GaveUp),
            hole("b1", HoleState::Lost),
            hole("b1", HoleState::Open),
            hole("b1", HoleState::Filled),
            // Began after the window closed.
            hole("b2", HoleState::GaveUp),
            // b0 ended at minute 200, inside the window, so it overlaps.
        ];
        let mut with = input(&kept);
        with.holes = &holes;
        let flags = window_flags(&with);
        assert_eq!(
            kinds(&flags)
                .iter()
                .filter(|k| **k == "lost_events")
                .count(),
            2
        );
        assert!(flags.iter().any(|f| f.text.contains("cannot send")));
        assert!(flags.iter().any(|f| f.text.contains("did not send")));
    }

    #[test]
    fn a_closed_or_lost_fallback_in_the_window_is_flagged_and_an_open_one_is_left_to_its_warning() {
        let shown = |state: &'static str, from: i64, to: Option<i64>| FallbackWindow {
            state,
            opened_at: at(from),
            closed_at: to.map(at),
            ssid: Some("Lab".to_owned()),
            closed_reason: None,
            boot_id: "b0".to_owned(),
        };
        let kept = boots(&[0]);
        let windows = [
            shown("open", 380, None),
            shown("closed", 200, Some(230)),
            shown("lost", 300, None),
            // Ended before the window began.
            shown("closed", 10, Some(20)),
        ];
        let mut with = input(&kept);
        with.fallback = &windows;
        let flags = window_flags(&with);
        assert_eq!(kinds(&flags), ["fallback", "fallback"]);
        assert!(flags[0].text.contains("from 11:20 UTC to 11:50 UTC on Lab"));
        assert!(flags[1].text.contains("the end is unknown"));
        with.window = None;
        assert_eq!(window_flags(&with), Vec::<Flag>::new());
    }

    #[test]
    fn boots_are_ordered_by_when_the_hub_first_heard_of_them() {
        use ck_protocol::{Event, EventKind, FIRST_PREV_HASH, StickId};
        let event = |boot: &str, seq: u64, minute: i64| StoredEvent {
            received_at: at(minute),
            integrity: None,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: boot.to_owned(),
                seq,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: at(minute).into(),
                kind: EventKind::Login,
                payload: serde_json::json!({}),
            },
        };
        let stored = [event("b2", 1, 50), event("b1", 2, 30), event("b1", 1, 10)];
        let ids: Vec<_> = boot_starts(&stored)
            .into_iter()
            .map(|b| (b.boot_id, b.first_seen))
            .collect();
        assert_eq!(ids, [("b1".to_owned(), at(10)), ("b2".to_owned(), at(50))]);
    }

    #[test]
    fn a_full_queue_is_flagged() {
        let kept = boots(&[0]);
        let mut full = input(&kept);
        full.queue_full_since = Some(at(130));
        let flags = window_flags(&full);
        assert_eq!(kinds(&flags), ["queue_full"]);
        assert!(flags[0].text.contains("since 10:10 UTC"));
    }
}
