//! What an organizer should look at on a stick inside its contest window (W1 1.7): every reboot,
//! continuity changes, lost events, a full queue, and network fallback. The stick page shows
//! them as warnings; the jury report (W8a) reads the same list.

use std::collections::HashMap;

use ck_protocol::{BootReport, EventKind};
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
    pub kind: &'static str,
    pub text: String,
}

/// When a boot of the stick was first heard of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootStart {
    pub boot_id: String,
    pub first_seen: OffsetDateTime,
    /// When the boot began, as far as the Hub can tell: a Boot event delivered late by the offline
    /// queue says it was sent earlier than the Hub first heard of the boot.
    pub(crate) began: OffsetDateTime,
    pub(crate) report: Option<BootReport>,
}

/// A first start is normal. Once a stick has booted, only a reported clean shutdown explains a reboot.
pub(crate) fn unexplained_reboot(boots: &[BootStart], event_at: OffsetDateTime) -> bool {
    boots.iter().enumerate().any(|(index, boot)| {
        let since = event_at - boot.first_seen;
        (time::Duration::ZERO..=time::Duration::minutes(2)).contains(&since)
            && (index > 0
                || boot
                    .report
                    .as_ref()
                    .is_some_and(|report| report.previous_boot_id.is_some()))
            && !boot
                .report
                .as_ref()
                .is_some_and(|report| report.clean_shutdown)
    })
}

/// The kind of a reboot that fell inside an approved pause. The list of sticks leaves it out of the
/// warnings; the jury report shows it.
pub(crate) const APPROVED_REBOOT: &str = "approved_reboot";
/// A stick's first start inside the window (a late arrival): for the jury report, not a warning.
pub(crate) const FIRST_START: &str = "first_start";

pub struct Input<'a> {
    /// The stick's contest window; without one only the flags that do not need it are made.
    pub window: Option<(OffsetDateTime, OffsetDateTime)>,
    pub network_changed: bool,
    pub roster: &'a [Flag],
    /// Oldest first.
    pub boots: &'a [BootStart],
    pub holes: &'a [Hole],
    pub queue_full_since: Option<OffsetDateTime>,
    /// Newest first, as [`crate::fallback::windows`] gives them.
    pub fallback: &'a [FallbackWindow],
    /// The spans an organiser approved for the stick (W5c), as `(from, end)`.
    pub approved: &'a [(OffsetDateTime, OffsetDateTime)],
}

/// The boots in `stored`, oldest first, each with when the Hub first heard of it.
///
/// shortcut: boots come from events, so a boot that sent a heartbeat and no event is not counted;
/// recent sticks send a `Boot` event first.
#[must_use]
pub fn boot_starts(stored: &[StoredEvent]) -> Vec<BootStart> {
    boot_starts_with(stored, &HashMap::new())
}

/// [`boot_starts`] for `stored` that holds only some kinds of the stick's events: `heard` has when
/// the Hub first heard of each boot from all of them.
#[must_use]
pub fn boot_starts_with(
    stored: &[StoredEvent],
    heard: &HashMap<String, OffsetDateTime>,
) -> Vec<BootStart> {
    let mut first: HashMap<&str, (OffsetDateTime, Option<&StoredEvent>)> = HashMap::new();
    for (boot, at) in heard {
        first.insert(boot.as_str(), (*at, None));
    }
    for item in stored {
        let (at, report) = first
            .entry(item.event.boot_id.as_str())
            .or_insert((item.received_at, None));
        *at = (*at).min(item.received_at);
        // Resends can arrive out of order. An extra Boot event cannot replace the original.
        if item.event.kind == EventKind::Boot
            && report.is_none_or(|first| item.event.seq < first.event.seq)
        {
            *report = Some(item);
        }
    }
    let mut boots: Vec<BootStart> = first
        .into_iter()
        .map(|(boot_id, (first_seen, report))| BootStart {
            boot_id: boot_id.to_owned(),
            first_seen,
            began: report.map_or(first_seen, |item| {
                first_seen.min(item.event.sent_at.as_offset_date_time())
            }),
            report: report.and_then(|item| serde_json::from_value(item.event.payload.clone()).ok()),
        })
        .collect();
    boots.sort_by(|a, b| (a.first_seen, &a.boot_id).cmp(&(b.first_seen, &b.boot_id)));
    boots
}

fn hhmm(at: OffsetDateTime) -> String {
    format!("{:02}:{:02} UTC", at.hour(), at.minute())
}

/// Whether a masked network other than the family's first one kept reporting. One stray receipt
/// is not a move: a NAT with several egress addresses or a dual-stack laptop alternates, so a new
/// network must show up in three receipts in a row, and IPv4 and IPv6 are never compared.
#[must_use]
pub fn network_moved(receipts: &[std::net::IpAddr]) -> bool {
    [true, false].into_iter().any(|v4| {
        let mut family = receipts.iter().filter(|ip| ip.is_ipv4() == v4);
        let Some(first) = family.next() else {
            return false;
        };
        let (mut candidate, mut run) = (first, 0);
        family.any(|ip| {
            if ip == first {
                run = 0;
            } else if *ip == *candidate && run > 0 {
                run += 1;
            } else {
                (candidate, run) = (ip, 1);
            }
            run >= 3
        })
    })
}

fn inside(window: Option<(OffsetDateTime, OffsetDateTime)>, at: OffsetDateTime) -> bool {
    window.is_some_and(|(start, end)| start <= at && at < end)
}

#[must_use]
pub fn window_flags(input: &Input<'_>) -> Vec<Flag> {
    let mut found = boot_flags(input);
    let window = input.window;

    if window.is_some() && input.network_changed {
        found.push(Flag {
            kind: "network_change",
            text: "The stick may have sent reports from another network during the contest."
                .to_owned(),
        });
    }

    if let Some(at) = window.and_then(|window| fingerprint_change(input.boots, window)) {
        found.push(Flag {
            kind: "fingerprint_change",
            text: format!("The laptop changed at {}.", hhmm(at)),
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
    found.extend_from_slice(input.roster);
    found
}

fn boot_flags(input: &Input<'_>) -> Vec<Flag> {
    let mut found = Vec::new();
    let window = input.window;
    // A Boot report is evidence even on the first observed boot. Older sticks still use event order.
    let all: Vec<_> = input
        .boots
        .iter()
        .enumerate()
        .filter(|(index, boot)| (*index > 0 || boot.report.is_some()) && inside(window, boot.began))
        .collect();
    // A reboot inside an approved pause (a power cut, say) is kept, but as an approved one: it is
    // not held against the contestant and the jury still sees it.
    let (approved, reboots): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, boot)| {
        input
            .approved
            .iter()
            .any(|(from, end)| *from <= boot.began && boot.began <= *end)
    });
    for (_, boot) in approved.iter().take(MAX_REBOOT_FLAGS) {
        found.push(Flag {
            kind: APPROVED_REBOOT,
            text: format!(
                "The stick rebooted at {}, during an approved pause.",
                hhmm(boot.began)
            ),
        });
    }
    if approved.len() > MAX_REBOOT_FLAGS {
        found.push(Flag {
            kind: APPROVED_REBOOT,
            text: format!(
                "{} more reboots during approved pauses.",
                approved.len() - MAX_REBOOT_FLAGS
            ),
        });
    }
    for (index, boot) in reboots.iter().take(MAX_REBOOT_FLAGS) {
        let previous = boot
            .report
            .as_ref()
            .and_then(|report| report.previous_boot_id.as_ref());
        let verb = if *index > 0 || previous.is_some() {
            "rebooted"
        } else {
            "started"
        };
        let unclean = if previous.is_some()
            && boot
                .report
                .as_ref()
                .is_some_and(|report| !report.clean_shutdown)
        {
            " after an unclean shutdown"
        } else {
            ""
        };
        found.push(Flag {
            // A boot that began earlier, even one reported late, makes this a restart, not a first start.
            kind: if verb == "started" && !input.boots.iter().any(|b| b.began < boot.began) {
                FIRST_START
            } else {
                "reboot"
            },
            text: format!("The stick {verb}{unclean} at {}.", hhmm(boot.began)),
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
        .filter(|boot| !inside(window, boot.began))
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

    found
}

pub(crate) fn fingerprint_change(
    boots: &[BootStart],
    window: (OffsetDateTime, OffsetDateTime),
) -> Option<OffsetDateTime> {
    let reports: HashMap<_, _> = boots
        .iter()
        .filter_map(|boot| Some((boot.boot_id.as_str(), boot.report.as_ref()?)))
        .collect();
    let mut last = None;
    for boot in boots {
        let Some(report) = &boot.report else { continue };
        // The reported link wins when a previous boot's events come in late.
        let previous = report.previous_boot_id.as_deref().map_or_else(
            || {
                last.filter(|previous: &&BootReport| {
                    previous.previous_boot_id.as_deref() != Some(boot.boot_id.as_str())
                })
            },
            |id| reports.get(id).copied(),
        );
        if inside(Some(window), boot.began)
            && previous
                .is_some_and(|previous| previous.fingerprint_sha256 != report.fingerprint_sha256)
        {
            return Some(boot.began);
        }
        last = Some(report);
    }
    None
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
                began: at(*m),
                report: None,
            })
            .collect()
    }

    fn input(boots: &[BootStart]) -> Input<'_> {
        Input {
            window: Some((at(100), at(400))),
            network_changed: false,
            boots,
            holes: &[],
            queue_full_since: None,
            fallback: &[],
            roster: &[],
            approved: &[],
        }
    }

    #[test]
    fn a_network_change_is_flagged_only_inside_a_window() {
        let mut input = input(&[]);
        input.network_changed = true;
        assert_eq!(kinds(&window_flags(&input)), ["network_change"]);
        input.window = None;
        assert!(!kinds(&window_flags(&input)).contains(&"network_change"));
    }

    #[test]
    fn a_network_move_needs_three_receipts_in_a_row_within_one_address_family() {
        let ip = |text: &str| text.parse::<std::net::IpAddr>().expect("ip");
        let home = ip("10.0.0.0");
        let other = ip("10.0.1.0");
        let v6 = ip("2001:db8::");
        // A stray egress address, or a dual-stack laptop, is not a move.
        assert!(!network_moved(&[home, other, home, other, home]));
        assert!(!network_moved(&[home, v6, home, v6, home, v6]));
        assert!(!network_moved(&[home, other, other]));
        assert!(network_moved(&[home, other, other, other]));
        assert!(network_moved(&[home, v6, other, v6, other, v6, other]));
        assert!(!network_moved(&[
            home,
            other,
            v6,
            other,
            ip("10.0.2.0"),
            other
        ]));
    }

    #[test]
    fn a_boot_event_delivered_after_the_window_still_counts_by_when_it_was_sent() {
        let mut late = boot_report("b1", 150, Some("b0"), true, 'b');
        late.received_at = at(500);
        let stored = [boot_report("b0", 50, None, true, 'a'), late];
        let boots = boot_starts(&stored);
        let flags = window_flags(&input(&boots));
        assert!(kinds(&flags).contains(&"fingerprint_change"), "{flags:?}");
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

    fn boot_report(
        boot: &str,
        minute: i64,
        previous: Option<&str>,
        clean: bool,
        fingerprint: char,
    ) -> StoredEvent {
        StoredEvent {
            received_at: at(minute),
            integrity: None,
            online_keyed: false,
            event: ck_protocol::Event {
                stick_id: ck_protocol::StickId::parse("03c9f556").expect("id"),
                boot_id: boot.to_owned(),
                seq: 1,
                prev_hash: ck_protocol::FIRST_PREV_HASH.to_owned(),
                sent_at: at(minute).into(),
                kind: EventKind::Boot,
                payload: serde_json::json!({
                    "image_version": "1", "fingerprint_sha256": fingerprint.to_string().repeat(64),
                    "previous_boot_id": previous, "clean_shutdown": clean,
                    "protection": { "secure_boot": true, "verity": true, "signed_uki": true, "boot_mode": "uefi" },
                }),
            },
        }
    }

    #[test]
    fn an_earlier_boot_reported_late_keeps_a_start_a_restart() {
        // Boot a began before the window but its report arrives after boot b's.
        let mut earlier = boot_report("a", 300, None, true, 'a');
        earlier.event.sent_at = at(50).into();
        let stored = [boot_report("b", 200, None, true, 'a'), earlier];
        let flags = window_flags(&input(&boot_starts(&stored)));
        assert!(flags.iter().any(|f| f.kind == "reboot"), "{flags:?}");
        assert!(flags.iter().all(|f| f.kind != FIRST_START), "{flags:?}");
    }

    #[test]
    fn boot_reports_mark_the_first_start_and_an_unclean_restart_in_the_window() {
        let stored = [
            boot_report("first", 100, None, false, 'a'),
            boot_report("second", 200, Some("first"), false, 'a'),
        ];
        let starts = boot_starts(&stored);
        let flags = window_flags(&input(&starts));
        assert_eq!(flags.len(), 2);
        assert!(flags[0].text.contains("started"));
        assert_eq!(flags[0].kind, FIRST_START);
        assert!(flags[1].text.contains("unclean shutdown"));
    }

    #[test]
    fn only_a_changed_fingerprint_in_the_window_is_flagged_even_if_the_parent_arrives_late() {
        let stored = [
            boot_report("move", 200, Some("old"), true, 'b'),
            boot_report("old", 250, None, true, 'a'),
            boot_report("same", 300, Some("move"), true, 'b'),
            boot_report("later", 400, Some("same"), true, 'c'),
        ];
        let starts = boot_starts(&stored);
        let flags = window_flags(&input(&starts));
        let moves: Vec<_> = flags
            .iter()
            .filter(|flag| flag.kind == "fingerprint_change")
            .collect();
        assert_eq!(moves.len(), 1);
        assert!(moves[0].text.contains("The laptop changed at"));
        let mut after_move = input(&starts);
        after_move.window = Some((at(301), at(400)));
        assert!(!kinds(&window_flags(&after_move)).contains(&"fingerprint_change"));
    }

    #[test]
    fn a_reboot_inside_an_approved_pause_is_kept_as_approved_and_one_outside_is_still_flagged() {
        let kept = boots(&[0, 150, 250, 300]);
        let pause = [(at(140), at(200))];
        let flags = window_flags(&Input {
            approved: &pause,
            ..input(&kept)
        });
        assert_eq!(kinds(&flags), ["approved_reboot", "reboot", "reboot"]);
        assert!(flags[0].text.contains("approved pause"));
    }

    #[test]
    fn the_reboot_that_ends_a_pause_stays_approved() {
        let kept = boots(&[0, 150, 250, 300]);
        let pause = [(at(140), at(150))];
        let flags = window_flags(&Input {
            approved: &pause,
            ..input(&kept)
        });
        assert_eq!(kinds(&flags), ["approved_reboot", "reboot", "reboot"]);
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
            online_keyed: false,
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
