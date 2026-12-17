//! Device reports are current only for the boot of the latest signed heartbeat.

use std::collections::BTreeMap;

use ck_protocol::{Device, DeviceReport, DeviceTrigger, EventKind, StickId, devices_sha256};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::flags::Flag;
use crate::hub::{Hub, ONLINE_WINDOW_SECONDS};
use crate::store::{BootSpan, SeenHeartbeat, StoreError, StoredEvent};

/// The digest and the event travel independently, including while a queue drains.
const REPORT_GRACE: Duration = Duration::seconds(120);
/// How many of a stick's newest device reports the Hub reads: each may be 160 KiB.
pub(crate) const MAX_DEVICE_REPORTS: u32 = 200;

#[derive(Debug, Clone)]
pub(crate) struct DeviceReading {
    seq: u64,
    received_at: OffsetDateTime,
    digest: String,
    policy_in_force: bool,
    state_mismatch: bool,
}

fn policy_flags(policy_in_force: bool, state_mismatch: bool) -> Vec<Flag> {
    let mut found = Vec::new();
    if !policy_in_force {
        found.push(Flag {
            kind: "devices_policy",
            text: "The stick reported that its configured device controls were not applied."
                .to_owned(),
        });
    }
    if state_mismatch {
        found.push(Flag {
            kind: "devices_state",
            text: "The stick reported a device whose observed state differs from its configured allowance."
                .to_owned(),
        });
    }
    found
}

#[derive(Debug, PartialEq, Serialize)]
pub struct DeviceStatus {
    pub state: &'static str,
    pub reports: usize,
    pub latest_seq: Option<u64>,
    pub protection: Option<&'static str>,
    pub flags: Vec<Flag>,
}

fn has_devices(seen: &SeenHeartbeat) -> bool {
    seen.heartbeat
        .capabilities
        .iter()
        .any(|name| name == ck_protocol::capability::DEVICES)
}

impl DeviceStatus {
    pub(crate) fn new(
        seen: Option<&SeenHeartbeat>,
        report: Option<&DeviceReading>,
        reports: usize,
        now: OffsetDateTime,
    ) -> Self {
        let mut status = Self {
            state: "awaiting_heartbeat",
            reports,
            latest_seq: report.map(|report| report.seq),
            protection: seen
                .and_then(|seen| seen.heartbeat.protection)
                .map(crate::boot_report::protection_level),
            flags: Vec::new(),
        };
        let Some(seen) = seen else { return status };
        if !has_devices(seen) {
            status.state = "unavailable";
            return status;
        }
        let claimed = seen.heartbeat.devices_sha256.as_deref();
        status.flags.extend(
            report
                .into_iter()
                .flat_map(|report| policy_flags(report.policy_in_force, report.state_mismatch)),
        );
        status.state = if report.is_some_and(|report| Some(report.digest.as_str()) == claimed) {
            if (now - seen.received_at).whole_seconds() > ONLINE_WINDOW_SECONDS {
                "stale"
            } else {
                "current"
            }
        } else {
            // A newer event can arrive before its heartbeat, just as a heartbeat can arrive first.
            let expected = seen.devices_since.unwrap_or(seen.received_at);
            let start = report.map_or(expected, |report| expected.max(report.received_at));
            if now - start < REPORT_GRACE {
                "waiting"
            } else {
                let (state, kind, text) = match (report, claimed) {
                    (None, _) => (
                        "missing",
                        "devices_missing",
                        "The stick has not sent a device inventory for this boot.",
                    ),
                    (Some(_), None) => (
                        "unconfirmed",
                        "devices_digest_missing",
                        "The stick has not confirmed its device inventory with a heartbeat digest.",
                    ),
                    (Some(_), Some(_)) => (
                        "unconfirmed",
                        "devices_digest_mismatch",
                        "The heartbeat device digest has no matching current inventory report.",
                    ),
                };
                status.flags.push(Flag {
                    kind,
                    text: text.to_owned(),
                });
                state
            }
        };
        status
    }
}

#[derive(Serialize)]
pub(crate) struct DeviceSnapshot {
    seq: u64,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    #[serde(flatten)]
    report: DeviceReport,
}

impl DeviceSnapshot {
    fn of(item: &StoredEvent) -> Option<Self> {
        Some(Self {
            seq: item.event.seq,
            received_at: item.received_at,
            report: DeviceReport::deserialize(&item.event.payload).ok()?,
        })
    }

    fn state_mismatch(&self) -> bool {
        self.report
            .devices
            .iter()
            .any(|device| device.allowed == device.blocked)
    }

    pub(crate) fn reading(&self) -> DeviceReading {
        DeviceReading {
            seq: self.seq,
            received_at: self.received_at,
            digest: devices_sha256(&self.report.devices),
            policy_in_force: self.report.policy_in_force,
            state_mismatch: self.state_mismatch(),
        }
    }
}

pub(crate) fn latest<'a>(
    stored: impl Iterator<Item = &'a StoredEvent>,
    boot: Option<&str>,
) -> Option<DeviceSnapshot> {
    let boot = boot?;
    stored
        .filter(|s| s.event.kind == EventKind::Devices && s.event.boot_id == boot)
        .max_by_key(|s| s.event.seq)
        .and_then(DeviceSnapshot::of)
}

#[derive(Serialize)]
pub(crate) struct DeviceChange {
    pub(crate) before: Option<Device>,
    pub(crate) after: Option<Device>,
}

fn identity(device: &Device) -> (&str, &str, Option<&str>, Option<&str>) {
    (
        &device.bus,
        &device.class,
        device.vendor_product.as_deref(),
        device.serial_sha256.as_deref(),
    )
}

fn changes(previous: &[Device], current: &[Device]) -> Vec<DeviceChange> {
    let mut previous: Vec<_> = previous.iter().collect();
    let mut changed = Vec::new();
    // Pair exact matches first so identical devices do not hide an addition or state change.
    let unmatched: Vec<_> = current
        .iter()
        .filter(|device| {
            if let Some(at) = previous.iter().position(|old| old == device) {
                previous.remove(at);
                false
            } else {
                true
            }
        })
        .collect();
    for device in unmatched {
        let before = previous
            .iter()
            .position(|old| identity(old) == identity(device))
            .map(|at| previous.remove(at));
        changed.push(DeviceChange {
            before: before.cloned(),
            after: Some(device.clone()),
        });
    }
    changed.extend(previous.into_iter().map(|old| DeviceChange {
        before: Some(old.clone()),
        after: None,
    }));
    changed
}

#[derive(Serialize)]
pub(crate) struct HistoryEntry {
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) received_at: OffsetDateTime,
    pub(crate) trigger: DeviceTrigger,
    pub(crate) changes: Vec<DeviceChange>,
}

fn history(
    stored: &[StoredEvent],
    boots: &[BootSpan],
    current_boot: Option<&str>,
) -> Vec<HistoryEntry> {
    let mut first: BTreeMap<&str, _> = boots
        .iter()
        .map(|boot| (boot.boot_id.as_str(), boot.first_seen))
        .collect();
    for item in stored {
        let at = first.entry(&item.event.boot_id).or_insert(item.received_at);
        *at = (*at).min(item.received_at);
    }
    let mut items: Vec<_> = stored.iter().collect();
    items.sort_by_key(|item| {
        let boot = item.event.boot_id.as_str();
        // Trust Hub receipts across boots and signed sequence within a boot. A replay of another
        // boot cannot follow the current boot even when its original receipt was later.
        (
            Some(boot) == current_boot,
            first[boot],
            boot,
            item.event.seq,
        )
    });
    let mut previous = Vec::new();
    let mut history = Vec::new();
    for item in items {
        let Some(snapshot) = DeviceSnapshot::of(item) else {
            continue;
        };
        let changed = changes(&previous, &snapshot.report.devices);
        if !changed.is_empty() {
            history.push(HistoryEntry {
                received_at: snapshot.received_at,
                trigger: snapshot.report.trigger,
                changes: changed,
            });
        }
        previous = snapshot.report.devices;
    }
    history.reverse();
    history
}

#[derive(Serialize)]
pub(crate) struct DeviceView {
    status: DeviceStatus,
    latest: Option<DeviceSnapshot>,
    pub(crate) history: Vec<HistoryEntry>,
}

impl Hub {
    pub(crate) fn devices_of(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<DeviceView>, StoreError> {
        let Ok(id) = StickId::parse(id) else {
            return Ok(None);
        };
        if !self
            .stick_entries(organization)?
            .iter()
            .any(|stick| stick.stick_id == id)
        {
            return Ok(None);
        }
        let seen = self.store.last_heartbeat(organization, &id)?;
        let boot = seen.as_ref().map(|s| s.heartbeat.boot_id.as_str());
        let stored = self.store.device_events(organization, &id)?;
        let boots = self
            .store
            .boot_spans(organization, &id, OffsetDateTime::UNIX_EPOCH)?;
        let latest = seen
            .as_ref()
            .filter(|s| has_devices(s))
            .and_then(|_| latest(stored.iter(), boot));
        let status = DeviceStatus::new(
            seen.as_ref(),
            latest.as_ref().map(DeviceSnapshot::reading).as_ref(),
            stored.len(),
            (self.clock)(),
        );
        Ok(Some(DeviceView {
            status,
            latest,
            history: history(&stored, &boots, boot),
        }))
    }
}

pub(crate) fn jury_flags(
    stored: &[StoredEvent],
    seen: Option<&SeenHeartbeat>,
    (start, end): (OffsetDateTime, OffsetDateTime),
    now: OffsetDateTime,
) -> Vec<Flag> {
    let inside = |at| start <= at && at < end;
    let mut found = BTreeMap::new();
    let devices = |s: &&StoredEvent| s.event.kind == EventKind::Devices && inside(s.received_at);
    // Keep an observed policy failure even when a later report shows the controls in force.
    for event in stored.iter().filter(devices) {
        if let Some(snapshot) = DeviceSnapshot::of(event) {
            for mut flag in policy_flags(snapshot.report.policy_in_force, snapshot.state_mismatch())
            {
                flag.text = format!(
                    "{} Hub received the report at {} UTC.",
                    flag.text,
                    snapshot.received_at.time()
                );
                found.insert(flag.kind, flag);
            }
        }
    }
    if let Some(seen) = seen.filter(|seen| {
        seen.received_at >= start && seen.devices_since.unwrap_or(seen.received_at) < end
    }) {
        let boot = Some(seen.heartbeat.boot_id.as_str());
        let latest = latest(stored.iter().filter(|s| s.received_at < end), boot);
        let status = DeviceStatus::new(
            Some(seen),
            latest.as_ref().map(DeviceSnapshot::reading).as_ref(),
            0,
            now.min(end),
        );
        for flag in status.flags {
            if matches!(
                flag.kind,
                "devices_missing" | "devices_digest_missing" | "devices_digest_mismatch"
            ) {
                found.insert(flag.kind, flag);
            }
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, Heartbeat};
    use serde_json::json;
    use time::macros::datetime;

    use super::*;

    const START: OffsetDateTime = datetime!(2026-11-12 10:00 UTC);

    fn beat() -> SeenHeartbeat {
        let heartbeat: Heartbeat = serde_json::from_value(json!({
            "stick_id": "stick-a", "boot_id": "boot", "seq": 1, "sent_at": "2026-11-12T10:00:00Z",
            "uptime_s": 1, "hostname": "pc", "image_version": "new", "config_sha256": "0",
            "team": "A", "site": "Lab", "recording": {"mode": "off", "state": "off"},
            "capabilities": ["devices"], "devices_sha256": "a".repeat(64)
        }))
        .expect("heartbeat");
        SeenHeartbeat {
            heartbeat,
            devices_since: Some(START),
            network: None,
            received_at: START,
            count: 1,
        }
    }

    fn device_event(received_at: OffsetDateTime, policy_in_force: bool) -> StoredEvent {
        let event: Event = serde_json::from_value(json!({
            "stick_id": "stick-a", "boot_id": "boot", "seq": 1, "sent_at": "2026-11-12T10:00:00Z",
            "kind": "devices", "prev_hash": "", "payload": {
                "trigger": "boot", "policy_in_force": policy_in_force, "devices": [
                    {"bus": "usb", "class": "storage", "allowed": false, "blocked": false}
                ]
            }
        }))
        .expect("event");
        StoredEvent {
            event,
            received_at,
            integrity: None,
            online_keyed: false,
        }
    }

    #[test]
    fn digest_gap_allows_either_request_to_arrive_first() {
        let mut seen = beat();
        let event = device_event(START + Duration::seconds(80), true);
        let reading = DeviceSnapshot::of(&event).expect("reading").reading();
        let status_at = |seconds| {
            DeviceStatus::new(
                Some(&seen),
                Some(&reading),
                1,
                START + Duration::seconds(seconds),
            )
        };
        assert_eq!(status_at(130).state, "waiting");
        let kinds = |status: DeviceStatus| {
            status
                .flags
                .into_iter()
                .map(|flag| flag.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(status_at(200)),
            ["devices_state", "devices_digest_mismatch"]
        );

        seen.heartbeat.devices_sha256 = Some(reading.digest.clone());
        seen.received_at = START + Duration::seconds(180);
        let confirmed = DeviceStatus::new(
            Some(&seen),
            Some(&reading),
            1,
            START + Duration::seconds(200),
        );
        assert_eq!(confirmed.state, "current");
        assert_eq!(kinds(confirmed), ["devices_state"]);
        let stale = DeviceStatus::new(
            Some(&seen),
            Some(&reading),
            1,
            START + Duration::seconds(241),
        );
        assert_eq!(stale.state, "stale");
    }

    #[test]
    fn current_inventory_uses_boot_and_sequence_even_for_late_receipts() {
        let mut current = device_event(START, true);
        current.event.seq = 2;
        let mut same_boot = device_event(START + Duration::seconds(15), false);
        same_boot.event.seq = 1;
        let mut previous_boot = device_event(START + Duration::seconds(16), false);
        previous_boot.event.boot_id = "previous".to_owned();
        previous_boot.event.seq = 50;
        let stored = [current, same_boot, previous_boot];
        let reading = latest(stored.iter(), Some("boot"))
            .expect("current")
            .reading();
        assert_eq!(reading.seq, 2);
        assert!(reading.policy_in_force);
        assert_eq!(reading.received_at, START);
    }

    #[test]
    fn history_preserves_a_status_change_alongside_identical_devices() {
        let old = DeviceSnapshot::of(&device_event(START, true))
            .expect("report")
            .report
            .devices
            .remove(0);
        let mut updated = old.clone();
        updated.blocked = true;
        let old_devices = [old.clone(), old.clone()];
        let current_devices = [updated.clone(), old.clone()];
        let diff = changes(&old_devices, &current_devices);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].before, Some(old));
        assert_eq!(diff[0].after, Some(updated));
    }

    #[test]
    fn jury_flags_use_receipts_inside_the_window() {
        let mut seen = beat();
        seen.received_at = START + Duration::seconds(180);
        let events = [
            device_event(START, false),
            device_event(START + Duration::seconds(300), false),
        ];
        let flags = jury_flags(
            &events,
            Some(&seen),
            (
                START + Duration::seconds(10),
                START + Duration::seconds(240),
            ),
            START + Duration::seconds(300),
        );
        assert_eq!(
            flags.iter().map(|flag| flag.kind).collect::<Vec<_>>(),
            ["devices_digest_mismatch"]
        );
        let flags = jury_flags(
            &events,
            None,
            (START, START + Duration::seconds(240)),
            START + Duration::seconds(300),
        );
        assert_eq!(
            flags.iter().map(|flag| flag.kind).collect::<Vec<_>>(),
            ["devices_policy", "devices_state"]
        );
    }
}
