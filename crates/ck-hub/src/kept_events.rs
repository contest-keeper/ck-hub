//! What the stick list keeps of each stick's events between reads: a small record for every stick,
//! so an unchanged stick reads nothing, and the events themselves for as many sticks as fit in a
//! byte budget, so a changed stick reads only what the store got since.

use std::collections::{BTreeMap, HashMap};
use std::mem::size_of;

use ck_protocol::EventKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Duration, OffsetDateTime};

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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// What the list keeps of one stick's events, in the store's order (by `ord`), each once, with its
/// estimated size. A network event (most of a stick's events) is folded into counts and is kept
/// itself only when a summary still reads it: see [`StickHistory::add`].
#[derive(Default, Serialize, Deserialize)]
#[doc(hidden)]
pub struct StickHistory {
    /// The `ord` of every event taken in, kept or not: a repeat is skipped by it.
    ords: Vec<String>,
    /// The `ord` of each event in `events`, in the same order.
    kept_ords: Vec<String>,
    pub(crate) events: Vec<StoredEvent>,
    bytes: usize,
    /// The network counts of every event, kept as they come so a list does not go over them again.
    pub(crate) network: crate::network::Tally,
    /// The canonical hash of every event, by boot and seq: a noted event's `prev_hash` is checked
    /// against the closest earlier one. Computed here from the event as sent, so the stick cannot
    /// set it (a key in the payload could be sent).
    #[serde(with = "hashes_text")]
    pub(crate) hashes: Hashes,
    /// When each boot was first heard of, over every event.
    pub(crate) first_seen: HashMap<String, OffsetDateTime>,
    /// The marker and receive time of the event with the highest `ord`.
    last: Option<(EventMarker, OffsetDateTime)>,
    /// The `ord` of the newest network event that opened a page of each Codeforces contest: the
    /// submissions view reads only that one of a contest's page loads.
    latest_of_contest: HashMap<u64, String>,
}

/// See [`StickHistory::hashes`].
pub(crate) type Hashes = HashMap<String, BTreeMap<u64, [u8; 64]>>;

/// A hash is hex text, so it is saved as text (serde has no array of 64).
mod hashes_text {
    use super::Hashes;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::{BTreeMap, HashMap};

    pub(super) fn serialize<S: Serializer>(hashes: &Hashes, out: S) -> Result<S::Ok, S::Error> {
        let text: HashMap<&String, BTreeMap<u64, String>> = hashes
            .iter()
            .map(|(boot, by_seq)| {
                let by_seq = by_seq
                    .iter()
                    .map(|(seq, hash)| (*seq, String::from_utf8_lossy(hash).into_owned()))
                    .collect();
                (boot, by_seq)
            })
            .collect();
        text.serialize(out)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Hashes, D::Error> {
        let text = HashMap::<String, BTreeMap<u64, String>>::deserialize(input)?;
        text.into_iter()
            .map(|(boot, by_seq)| {
                let by_seq = by_seq
                    .into_iter()
                    .map(|(seq, hash)| {
                        let hash = hash.as_bytes().try_into().map_err(|_| {
                            serde::de::Error::custom("a saved hash is not 64 bytes")
                        })?;
                        Ok((seq, hash))
                    })
                    .collect::<Result<_, D::Error>>()?;
                Ok((boot, by_seq))
            })
            .collect()
    }
}

/// The version of the saved form of a stick's history. A change to what [`StickHistory::add`] keeps or
/// folds ([`read_for_itself`], `LATE_ARRIVAL`, `slim_network`, the tally) needs a bump, so a Hub
/// started after it rebuilds the history from the events instead of taking the old one.
const FOLD_VERSION: u32 = 2;
/// Cosmos refuses an item over 2 MB: a larger history is not saved and is rebuilt from the events.
const FOLD_MAX_BYTES: usize = 1_500_000;

#[derive(Serialize)]
struct FoldOut<'a> {
    version: u32,
    seen: &'a SeenEvents,
    history: &'a StickHistory,
}

#[derive(Deserialize)]
struct FoldIn {
    version: u32,
    seen: SeenEvents,
    history: StickHistory,
}

impl StickHistory {
    /// The history and what the list saw of it as one text, to keep in the store. `None` when it is
    /// too large for one item, or nothing has a stored time to continue from.
    pub(crate) fn to_fold(&self, seen: &SeenEvents) -> Option<String> {
        seen.newest_stored?;
        let text = serde_json::to_string(&FoldOut {
            version: FOLD_VERSION,
            seen,
            history: self,
        })
        .ok()?;
        // The store holds it as a string, which escapes it again: the limit is on that form.
        (serde_json::to_string(&text).ok()?.len() <= FOLD_MAX_BYTES).then_some(text)
    }

    /// What [`StickHistory::to_fold`] made; `None` for another version or a text that does not read.
    pub(crate) fn from_fold(text: &str) -> Option<(Self, SeenEvents)> {
        let fold: FoldIn = serde_json::from_str(text).ok()?;
        (fold.version == FOLD_VERSION).then_some((fold.history, fold.seen))
    }
}

/// What every event adds to the history besides itself: its `ord` and its entry in `hashes`,
/// counted high.
const FOLD_BYTES: usize = 2 * (size_of::<String>() + size_of::<u64>() + 64);

/// What a summary reads of all the events of a stick, kept or not.
pub(crate) struct Totals<'a> {
    pub(crate) events: usize,
    pub(crate) last_event_at: Option<OffsetDateTime>,
    /// The boot of the event with the highest `ord`: the boot a summary reads when no heartbeat
    /// names one.
    pub(crate) last_boot: Option<&'a str>,
    pub(crate) first_seen: Option<&'a HashMap<String, OffsetDateTime>>,
}

impl<'a> Totals<'a> {
    /// The totals of events that are all at hand.
    pub(crate) fn of(stored: &'a [StoredEvent]) -> Self {
        Totals {
            events: stored.len(),
            last_event_at: stored.last().map(|item| item.received_at),
            last_boot: stored.last().map(|item| item.event.boot_id.as_str()),
            first_seen: None,
        }
    }
}

/// Whether a network event is read by a summary for itself, not only through the counts: a noted
/// one (the chain check and the outage note read it) or a late one (the late note).
///
/// shortcut: a stick whose clock runs more than 10 minutes slow has every network event kept, as
/// before the fold; fold the late note into a count and a newest time if venues show it.
fn read_for_itself(item: &StoredEvent, late_after: Duration) -> bool {
    item.integrity.is_some()
        || item.received_at - item.event.sent_at.as_offset_date_time() > late_after
}

impl StickHistory {
    /// Takes in events, in any order: one already taken in (same `ord`) is skipped, and a queued
    /// event older than the newest goes where a full read would put it. Returns the stored times of
    /// the events it did not have.
    ///
    /// A network event is counted, hashed and dropped, unless a summary reads it for itself
    /// ([`read_for_itself`]) or it is the newest page load of a Codeforces contest; then it is kept
    /// cut to what [`crate::submissions::slim_network`] keeps. A summary of what is kept, with the
    /// [`Totals`] of this history, is the summary of every event.
    #[doc(hidden)]
    pub fn add(&mut self, batch: Vec<KeptEvent>) -> Vec<i64> {
        let mut added = Vec::new();
        for kept in batch {
            let Err(at) = self.ords.binary_search(&kept.ord) else {
                continue;
            };
            let KeptEvent {
                ord,
                stored_us,
                event: mut item,
            } = kept;
            added.extend(stored_us);
            let tally_before = self.network.bytes();
            self.network.add(&item, &ord);
            // A stick can name many sites and requests: the tally's change is held like the events.
            self.bytes = (self.bytes + self.network.bytes()).saturating_sub(tally_before);
            let hash = ck_crypto::sha256_hex(&item.event.canonical_bytes());
            // Fails closed: a zero hash matches no `prev_hash`.
            let hash = hash.as_bytes().try_into().unwrap_or([0; 64]);
            if !self.hashes.contains_key(&item.event.boot_id) {
                // A stick can name many boots: each one's key (twice), map and first sighting count.
                self.bytes += 2 * (size_of::<String>() + heap(item.event.boot_id.len()))
                    + size_of::<BTreeMap<u64, [u8; 64]>>()
                    + size_of::<OffsetDateTime>();
            }
            self.hashes
                .entry(item.event.boot_id.clone())
                .or_default()
                .insert(item.event.seq, hash);
            let first = self
                .first_seen
                .entry(item.event.boot_id.clone())
                .or_insert(item.received_at);
            *first = (*first).min(item.received_at);
            if at == self.ords.len() {
                self.last = Some((event_marker(&item), item.received_at));
            }
            self.bytes += FOLD_BYTES + heap(ord.capacity());
            self.ords.insert(at, ord.clone());
            if item.event.kind == EventKind::Network {
                // Readers of the kept events want only what `slim_network` keeps (the tally above
                // has taken the rest): a full one costs 40 KB, 50 sticks would not fit.
                item.event.payload = crate::submissions::slim_network(&item.event.payload);
                let mut newest = false;
                let mut displaced = Vec::new();
                for contest in crate::submissions::network_contests(&item.event.payload) {
                    let known = self.latest_of_contest.get(&contest);
                    if known.is_none_or(|known| *known < ord) {
                        newest = true;
                        match self.latest_of_contest.insert(contest, ord.clone()) {
                            Some(old) => displaced.push(old),
                            // A stick could name many contests: each one is counted.
                            None => {
                                self.bytes +=
                                    2 * (size_of::<u64>() + size_of::<String>()) + heap(ord.len());
                            }
                        }
                    }
                }
                if newest || read_for_itself(&item, crate::hub::LATE_ARRIVAL) {
                    self.keep(ord, item);
                }
                displaced.sort();
                displaced.dedup();
                for old in displaced {
                    self.drop_displaced(&old);
                }
            } else {
                self.keep(ord, item);
            }
        }
        added
    }

    fn keep(&mut self, ord: String, item: StoredEvent) {
        let Err(at) = self.kept_ords.binary_search(&ord) else {
            return;
        };
        self.bytes += event_bytes(&ord, &item);
        self.kept_ords.insert(at, ord);
        self.events.insert(at, item);
    }

    /// Drops a network event that is no longer the newest page load of any contest, unless a summary
    /// reads it for itself.
    fn drop_displaced(&mut self, ord: &String) {
        if self.latest_of_contest.values().any(|kept| kept == ord) {
            return;
        }
        let Ok(at) = self.kept_ords.binary_search(ord) else {
            return;
        };
        let item = &self.events[at];
        if item.event.kind != EventKind::Network || read_for_itself(item, crate::hub::LATE_ARRIVAL)
        {
            return;
        }
        self.bytes = self.bytes.saturating_sub(event_bytes(ord, item));
        self.kept_ords.remove(at);
        self.events.remove(at);
    }

    /// The estimated memory this holds.
    #[doc(hidden)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// How many events were taken in, kept or not.
    pub(crate) fn len(&self) -> usize {
        self.ords.len()
    }

    /// The marker of the event with the highest `ord`.
    pub(crate) fn last_marker(&self) -> Option<EventMarker> {
        self.last.as_ref().map(|(marker, _)| marker.clone())
    }

    /// What a summary of the kept events needs to know of all of them.
    pub(crate) fn totals(&self) -> Totals<'_> {
        Totals {
            events: self.ords.len(),
            last_event_at: self.last.as_ref().map(|(_, at)| *at),
            last_boot: self.last.as_ref().map(|((boot, _, _), _)| boot.as_str()),
            first_seen: Some(&self.first_seen),
        }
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
    event_bytes(&kept.ord, &kept.event)
}

fn event_bytes(ord: &str, item: &StoredEvent) -> usize {
    let event = &item.event;
    2 * (size_of::<String>() + size_of::<StoredEvent>())
        + heap(ord.len())
        + heap(event.stick_id.as_str().len())
        + heap(event.boot_id.capacity())
        + heap(event.prev_hash.capacity())
        + item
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
                received_at: OffsetDateTime::UNIX_EPOCH,
                event: ck_protocol::Event {
                    stick_id: ck_protocol::StickId::parse("stick-a").expect("id"),
                    boot_id: "b1".to_owned(),
                    seq,
                    prev_hash: ck_protocol::FIRST_PREV_HASH.to_owned(),
                    sent_at: OffsetDateTime::UNIX_EPOCH.into(),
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

    /// A new boot costs its map and keys on top of the event; a second event of it does not.
    #[test]
    fn a_new_boot_is_counted_once() {
        let event = |boot: &str, seq: u64| KeptEvent {
            ord: format!("{seq:020}"),
            stored_us: Some(seq.cast_signed()),
            event: StoredEvent {
                received_at: OffsetDateTime::UNIX_EPOCH,
                event: ck_protocol::Event {
                    stick_id: ck_protocol::StickId::parse("stick-a").expect("id"),
                    boot_id: boot.to_owned(),
                    seq,
                    prev_hash: ck_protocol::FIRST_PREV_HASH.to_owned(),
                    sent_at: OffsetDateTime::UNIX_EPOCH.into(),
                    kind: EventKind::Login,
                    payload: serde_json::json!({"username": "ana"}),
                },
                integrity: None,
                online_keyed: true,
            },
        };
        let (mut one, mut two) = (StickHistory::default(), StickHistory::default());
        one.add(vec![event("b1", 1), event("b1", 2)]);
        two.add(vec![event("b1", 1), event("b2", 2)]);
        assert!(
            two.bytes() > one.bytes(),
            "a second boot costs more than a second event"
        );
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
                    received_at: OffsetDateTime::UNIX_EPOCH,
                    event: ck_protocol::Event {
                        stick_id: ck_protocol::StickId::parse("stick-a").expect("id"),
                        boot_id: "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".to_owned(),
                        seq: 1,
                        prev_hash: "a".repeat(64),
                        sent_at: OffsetDateTime::UNIX_EPOCH.into(),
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
