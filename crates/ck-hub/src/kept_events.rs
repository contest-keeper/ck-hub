//! What the stick list keeps of each stick's events between reads: a small record for every stick,
//! so an unchanged stick reads nothing, and the events themselves for as many sticks as fit in a
//! byte budget, so a changed stick reads only what the store got since.

use std::mem::size_of;

use ck_protocol::EventKind;
use serde_json::Value;

use crate::store::{KeptEvent, NewEvents, StoredEvent};

/// The marker of a stick's last event: its boot, seq and receive time.
pub(crate) type EventMarker = (String, u64, i128);

pub(crate) fn event_marker(item: &StoredEvent) -> EventMarker {
    (
        item.event.boot_id.clone(),
        item.event.seq,
        item.received_at.unix_timestamp_nanos(),
    )
}

/// What the list knows of a stick's events without holding them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SeenEvents {
    pub(crate) len: u64,
    pub(crate) last: Option<EventMarker>,
    pub(crate) newest_stored: Option<i64>,
    /// The stored times of the events within the overlap of `newest_stored`: counted against the
    /// store's count of the window, they show an append that landed after a newer one.
    recent: Vec<i64>,
}

/// What a list read has to read of a stick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Read {
    Nothing,
    /// The events stored after this time, to fold into the kept ones.
    Since(i64),
    All,
}

impl SeenEvents {
    /// From the events of one full read, in the store's order.
    pub(crate) fn of(events: &[KeptEvent], overlap: i64) -> Self {
        let mut seen = Self::default();
        seen.absorb(
            events.iter().filter_map(|kept| kept.stored_us),
            events.len(),
            events.last().map(|kept| event_marker(&kept.event)),
            overlap,
        );
        seen
    }

    /// Takes in the stored times of events new to it and the stick's count and last event after them.
    pub(crate) fn absorb(
        &mut self,
        stored: impl Iterator<Item = i64>,
        len: usize,
        last: Option<EventMarker>,
        overlap: i64,
    ) {
        self.recent.extend(stored);
        self.newest_stored = self.newest_stored.max(self.recent.iter().copied().max());
        if let Some(newest) = self.newest_stored {
            self.recent.retain(|at| *at >= newest - overlap);
        }
        self.len = len as u64;
        self.last = last;
    }

    /// What to read, given the store's answer for the events stored after `after`. The newest time
    /// alone misses an append that landed after a newer one of the same stick, so the counts are
    /// compared too. A lower count is not a deletion (a deletion forgets the stick): it is an answer
    /// older than what another list read already took in.
    pub(crate) fn read_for(&self, after: i64, answer: Option<&NewEvents>) -> Read {
        let known = self.recent.iter().filter(|at| **at > after).count() as u64;
        let (count, newest) = answer.map_or((0, None), |news| (news.count, Some(news.newest)));
        if count > known || newest > self.newest_stored {
            Read::Since(after)
        } else {
            Read::Nothing
        }
    }
}

/// The events of one stick in the store's order (by `ord`), each once, with their estimated size.
#[derive(Default)]
#[doc(hidden)]
pub struct StickHistory {
    ords: Vec<String>,
    pub(crate) events: Vec<StoredEvent>,
    bytes: usize,
    /// The network counts of `events`, kept as they come so a list does not go over them again.
    pub(crate) network: crate::network::Tally,
    /// The canonical hash of each network event whose payload was cut, by boot and seq: the next
    /// event's `prev_hash` is checked against it. Computed here from the event as sent, so the
    /// stick cannot set it (a key in the payload could be sent).
    pub(crate) hashes: Hashes,
}

/// See [`StickHistory::hashes`].
pub(crate) type Hashes =
    std::collections::HashMap<String, std::collections::HashMap<u64, [u8; 64]>>;

/// What a cut network event adds to the history: its entry in `hashes`, counted high.
const HASH_BYTES: usize = 2 * (size_of::<u64>() + 64);

impl StickHistory {
    /// Takes in events, in any order: one already kept (same `ord`) is skipped, and a queued event
    /// older than the newest goes where a full read would put it. Returns the stored times of the
    /// events it did not have.
    #[doc(hidden)]
    pub fn add(&mut self, batch: Vec<KeptEvent>) -> Vec<i64> {
        let mut added = Vec::new();
        for kept in batch {
            if let Err(at) = self.ords.binary_search(&kept.ord) {
                let mut kept = kept;
                added.extend(kept.stored_us);
                self.network.add(&kept.event);
                if kept.event.event.kind == EventKind::Network {
                    // Readers of the kept events want only what `slim_network` keeps (the tally
                    // above has taken the rest): a full one costs 40 KB, 50 sticks would not fit.
                    let event = &mut kept.event.event;
                    let hash = ck_crypto::sha256_hex(&event.canonical_bytes());
                    // Fails closed: a zero hash matches no `prev_hash`.
                    let hash = hash.as_bytes().try_into().unwrap_or([0; 64]);
                    let boot = self.hashes.entry(event.boot_id.clone()).or_default();
                    boot.insert(event.seq, hash);
                    event.payload = crate::submissions::slim_network(&event.payload);
                    self.bytes += HASH_BYTES;
                }
                self.bytes += kept_event_bytes(&kept);
                self.ords.insert(at, kept.ord);
                self.events.insert(at, kept.event);
            }
        }
        added
    }

    /// The estimated memory this holds.
    #[doc(hidden)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn ords(&self) -> &[String] {
        &self.ords
    }
}

/// What an allocation of `capacity` bytes costs, counted high: the size rounded up to 16 and 16
/// more for the allocator's bookkeeping.
fn heap(capacity: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        capacity.next_multiple_of(16) + 16
    }
}

/// A `serde_json` object is a `BTreeMap`: a node has room for 11 entries (an inner node also for 12
/// children) and is at least about half full, so a whole node is counted for every 5 entries.
const MAP_NODE: usize =
    11 * (size_of::<String>() + size_of::<Value>()) + 12 * size_of::<usize>() + 16;

fn value_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => heap(text.capacity()),
        Value::Array(items) => {
            heap(items.capacity() * size_of::<Value>())
                + items.iter().map(value_bytes).sum::<usize>()
        }
        Value::Object(map) => {
            map.len().div_ceil(5) * heap(MAP_NODE)
                + map
                    .iter()
                    .map(|(key, item)| heap(key.capacity()) + value_bytes(item))
                    .sum::<usize>()
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

/// The memory one kept event takes, counted high: its slots in the history's two vectors (twice,
/// for the room a growing vector leaves), its strings and its payload.
#[doc(hidden)]
pub fn kept_event_bytes(kept: &KeptEvent) -> usize {
    let event = &kept.event.event;
    2 * (size_of::<String>() + size_of::<StoredEvent>())
        + heap(kept.ord.capacity())
        + heap(event.stick_id.as_str().len())
        + heap(event.boot_id.capacity())
        + heap(event.prev_hash.capacity())
        + kept
            .event
            .integrity
            .as_ref()
            .map_or(0, |text| heap(text.capacity()))
        + value_bytes(&event.payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(times: &[i64]) -> SeenEvents {
        let mut seen = SeenEvents::default();
        seen.absorb(times.iter().copied(), times.len(), None, 60);
        seen
    }

    fn answer(newest: i64, count: u64) -> NewEvents {
        NewEvents { newest, count }
    }

    /// An unchanged stick reads nothing, whether or not it has events in the window.
    #[test]
    fn an_unchanged_stick_reads_nothing() {
        let seen = seen(&[100, 1_000, 1_001]);
        assert_eq!(seen.read_for(990, Some(&answer(1_001, 2))), Read::Nothing);
        assert_eq!(seen.read_for(2_000, None), Read::Nothing);
    }

    /// Appends at T and T+1, T+1 landed first: the newest time is unchanged when T lands, but the
    /// window holds one more event than seen, so it is read. A rule on the newest time alone misses it.
    #[test]
    fn an_append_that_lands_after_a_newer_one_is_read() {
        let seen = seen(&[1_000, 1_002]);
        assert_eq!(seen.newest_stored, Some(1_002));
        let late = answer(1_002, 3);
        assert_eq!(seen.read_for(950, Some(&late)), Read::Since(950));
        assert!(
            late.newest <= seen.newest_stored.expect("newest"),
            "max alone sees nothing"
        );
    }

    /// A newer event is read; an answer older than what was taken in reads nothing.
    #[test]
    fn news_and_old_answers() {
        let seen = seen(&[1_000, 1_001]);
        assert_eq!(
            seen.read_for(950, Some(&answer(1_005, 3))),
            Read::Since(950)
        );
        assert_eq!(seen.read_for(950, Some(&answer(1_000, 1))), Read::Nothing);
    }

    /// Only times within the overlap of the newest are remembered.
    #[test]
    fn old_times_are_forgotten() {
        let seen = seen(&[1, 2, 1_000]);
        assert_eq!(seen.recent, vec![1_000]);
    }

    /// A repeated event is kept once and its size is counted once.
    #[test]
    fn a_repeated_event_is_kept_once() {
        let event = |seq: u64, stored_us: i64| KeptEvent {
            ord: format!("{seq:020}"),
            stored_us: Some(stored_us),
            event: StoredEvent {
                received_at: time::OffsetDateTime::UNIX_EPOCH,
                event: ck_protocol::Event {
                    stick_id: ck_protocol::StickId::parse("stick-a").expect("id"),
                    boot_id: "b1".to_owned(),
                    seq,
                    prev_hash: ck_protocol::FIRST_PREV_HASH.to_owned(),
                    sent_at: time::OffsetDateTime::UNIX_EPOCH.into(),
                    kind: EventKind::Login,
                    payload: serde_json::json!({"username": "ana"}),
                },
                integrity: None,
                online_keyed: true,
            },
        };
        let mut history = StickHistory::default();
        assert_eq!(history.add(vec![event(2, 20), event(1, 10)]), vec![20, 10]);
        let bytes = history.bytes();
        assert_eq!(history.add(vec![event(2, 20), event(3, 30)]), vec![30]);
        assert_eq!(history.ords().len(), 3);
        assert!(history.bytes() > bytes && history.bytes() < 2 * bytes);
    }

    /// The estimate stays above the size measured with a counting allocator (2000 events per kind,
    /// +16 B per allocation: login 1230 B, submission 1350 B, network with 10 entries 10900 B each).
    #[test]
    fn the_estimate_stays_above_the_measured_size() {
        let entry = serde_json::json!({"host": "codeforces.com", "method": "GET", "path": "/problemset/problem/2285/A",
            "verdict": "allowed", "bytes": 51234, "at": "2026-12-11T10:00:00Z"});
        let cases = [
            (
                serde_json::json!({"platform": "codeforces", "username": "ana"}),
                1_230,
            ),
            (
                serde_json::json!({"platform": "codeforces", "username": "ana", "contest_id": 2285,
                "problem": "A", "accepted": true, "submission_id": 312_345_678}),
                1_350,
            ),
            (serde_json::json!({"entries": vec![entry; 10]}), 10_900),
        ];
        for (payload, measured) in cases {
            let kept = KeptEvent {
                ord: format!(
                    "{:020}:ev:stick-a:0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0:{:020}",
                    1, 1
                ),
                stored_us: Some(1),
                event: StoredEvent {
                    received_at: time::OffsetDateTime::UNIX_EPOCH,
                    event: ck_protocol::Event {
                        stick_id: ck_protocol::StickId::parse("stick-a").expect("id"),
                        boot_id: "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".to_owned(),
                        seq: 1,
                        prev_hash: "a".repeat(64),
                        sent_at: time::OffsetDateTime::UNIX_EPOCH.into(),
                        kind: EventKind::Login,
                        payload,
                    },
                    integrity: None,
                    online_keyed: true,
                },
            };
            assert!(
                kept_event_bytes(&kept) >= measured,
                "{} < {measured}",
                kept_event_bytes(&kept)
            );
        }
    }
}
