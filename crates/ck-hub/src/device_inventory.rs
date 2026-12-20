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
/// Boot reports kept on top of the newest ones, one per boot.
pub(crate) const MAX_BOOT_REPORTS: u32 = 50;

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
    #[serde(skip)]
    boot: String,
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
    // The store appends older boot reports to the newest window, so the report after one of them
    // follows a gap. What changed inside the gap has no time, so it is not shown as a change.
    let gap_starts: Vec<_> = stored
        .iter()
        .take(stored.len().saturating_sub(MAX_DEVICE_REPORTS as usize))
        .map(|item| (item.event.boot_id.as_str(), item.event.seq))
        .collect();
    let mut after_gap = false;
    let mut previous = Vec::new();
    let mut history = Vec::new();
    for item in items {
        let Some(snapshot) = DeviceSnapshot::of(item) else {
            continue;
        };
        let across_gap = std::mem::replace(
            &mut after_gap,
            gap_starts.contains(&(item.event.boot_id.as_str(), item.event.seq)),
        ) && snapshot.report.trigger != DeviceTrigger::Boot;
        if across_gap {
            previous = snapshot.report.devices;
            continue;
        }
        // A boot report lists everything present at boot, so it is diffed against nothing.
        if snapshot.report.trigger == DeviceTrigger::Boot {
            previous.clear();
        }
        let changed = changes(&previous, &snapshot.report.devices);
        if !changed.is_empty() {
            history.push(HistoryEntry {
                boot: item.event.boot_id.clone(),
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

/// USB vendor IDs of major phone manufacturers, checked only alongside phone-like USB classes.
const PHONE_USB_VENDORS: &[&str] = &[
    "0421", // Nokia
    "04e8", // Samsung
    "05ac", // Apple
    "0fce", // Sony Mobile
    "1004", // LG
    "12d1", // Huawei
    "18d1", // Google
    "22b8", // Motorola
    "22d9", // Oppo
    "2717", // Xiaomi
    "2970", // Nothing
    "2a70", // OnePlus
    "2ae5", // Fairphone
    "2d95", // Vivo
    "2e04", // HMD / Nokia
];

/// Exact `(vendor_product, name)` pairs emitted by Linux for built-in ACPI / host-bus non-keyboard
/// input nodes (`BUS_HOST`). Matched only when `bus == "other"` and `class == "input"`.
const TECHNICAL_ACPI_INPUTS: &[(&str, &str)] = &[
    ("0000:0001", "Power Button"),
    ("0000:0003", "Sleep Button"),
    ("0000:0005", "Lid Switch"),
    ("0000:0006", "Video Bus"),
    ("001f:0001", "PC Speaker"),
];

const BOOT_STICK_NOTE: &str = "The stick this computer booted from.";

const SECOND_KEYBOARD_NOTE: &str =
    "Second keyboard detected — devices that type by themselves appear as a keyboard.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeviceGroup {
    Attention,
    PluggedIn,
    BuiltIn,
    Technical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct GroupedDevice {
    label: String,
    group: DeviceGroup,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    mismatch: bool,
    allowed: bool,
    blocked: bool,
    entries: Vec<Device>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct GroupedDevices {
    attention: Vec<GroupedDevice>,
    plugged_in: Vec<GroupedDevice>,
    built_in: Vec<GroupedDevice>,
    technical: Vec<GroupedDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct DeviceChangeSummary {
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    trigger: DeviceTrigger,
    action: &'static str,
    label: String,
    group: DeviceGroup,
    mismatch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<Device>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<Device>,
}

fn vendor_id(vendor_product: Option<&str>) -> Option<String> {
    let (vendor, _) = vendor_product?.split_once(':')?;
    Some(vendor.to_ascii_lowercase())
}

fn nonzero_vendor_product(vendor_product: Option<&str>) -> Option<String> {
    let (vendor, product) = vendor_product?.split_once(':')?;
    // Never merge devices with missing or zero vendor/product IDs; unrelated virtual or ACPI
    // devices commonly share `0000:0000`.
    if vendor.is_empty()
        || product.is_empty()
        || vendor.bytes().all(|b| b == b'0')
        || product.bytes().all(|b| b == b'0')
    {
        return None;
    }
    Some(format!(
        "{}:{}",
        vendor.to_ascii_lowercase(),
        product.to_ascii_lowercase()
    ))
}

fn is_phone_usb(device: &Device) -> bool {
    if device.bus != "usb" {
        return false;
    }
    // Check both vendor ID and USB interface class so an Apple keyboard/mouse (`hid`) or hub is
    // not flagged as a phone, while tethering (`network`), MTP/PTP (`storage`), ADB/usbmux
    // (`class-ff`), and composite/RNDIS (`class-ef`) from phone vendors are surfaced.
    let Some(vid) = vendor_id(device.vendor_product.as_deref()) else {
        return false;
    };
    PHONE_USB_VENDORS.contains(&vid.as_str())
        && matches!(
            device.class.as_str(),
            "storage" | "network" | "class-ff" | "class-ef" | "class-00" | "class-02" | "class-0a"
        )
}

fn is_technical_pci(class: &str) -> bool {
    // Only hide known kernel-reported 4-hex PCI base+subclass codes (chips/controllers whose
    // attached disks, screens, network interfaces, and USB devices are reported separately).
    // `unknown` and docking stations (`0a`) stay visible.
    if class.len() != 4 || !class.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let base = class[..2].to_ascii_lowercase();
    matches!(
        base.as_str(),
        "00" | "01"
            | "02"
            | "03"
            | "04"
            | "05"
            | "06"
            | "07"
            | "08"
            | "09"
            | "0b"
            | "0c"
            | "0d"
            | "10"
            | "11"
            | "12"
            | "13"
    )
}

fn is_technical_host_input(device: &Device) -> bool {
    // Never hide input devices by name alone or hide every `other` input: `ck-os` currently maps
    // both `BUS_HOST` (ACPI buttons, HDA jacks) and `BUS_VIRTUAL` (software-emulated `uinput`
    // keyboards) to `bus = "other"`. Restrict hiding to exact kernel `(vendor_product, name)`
    // pairs so spoofed USB names and unknown `other` inputs stay visible.
    if device.bus != "other" || device.class != "input" {
        return false;
    }
    let (Some(vp), Some(name)) = (
        device.vendor_product.as_deref(),
        device.name.as_deref().map(str::trim),
    ) else {
        return false;
    };
    let vp_lower = vp.to_ascii_lowercase();
    if TECHNICAL_ACPI_INPUTS
        .iter()
        .any(|&(id, label)| vp_lower == id && name == label)
    {
        return true;
    }
    vp_lower == "0000:0000" && (name.starts_with("HDA ") || name.starts_with("HD-Audio Generic "))
}

fn is_internal_display(name: &str) -> bool {
    // DRM connector names come from `/sys/class/drm` (`card0-eDP-1`, `card0-LVDS-1`, `card0-DSI-1`).
    name.split('-')
        .any(|part| matches!(part, "eDP" | "LVDS" | "DSI"))
}

/// A stick built before the `boot` and `internal` fields reports no marker for itself, so its boot
/// stick is the only USB storage in the boot report, with or without a serial. With two or more the
/// Hub cannot tell which is ours and shows them all. A newer stick marks itself, so this stays out.
fn boot_stick(stored: &[StoredEvent], boot: &str) -> Option<Device> {
    let first = stored
        .iter()
        .filter(|s| s.event.kind == EventKind::Devices && s.event.boot_id == boot)
        .min_by_key(|s| s.event.seq)
        .and_then(DeviceSnapshot::of)
        .filter(|snapshot| snapshot.report.trigger == DeviceTrigger::Boot)?;
    if first
        .report
        .devices
        .iter()
        .any(|d| d.boot.is_some() || d.internal.is_some())
    {
        return None;
    }
    let mut usb_storage = first
        .report
        .devices
        .iter()
        .filter(|d| d.bus == "usb" && d.class == "storage");
    match (usb_storage.next(), usb_storage.next()) {
        (Some(only), None) => Some(only.clone()),
        _ => None,
    }
}

/// An old stick also lists its own disk a second time, as a SCSI disk with the same name.
fn same_disk(own: &Device, device: &Device) -> bool {
    device.bus == "scsi"
        && device.class == "disk"
        && device.name.is_some()
        && device.name == own.name
}

/// Serial and vendor/product must both match, so a lookalike drive stays visible.
fn same_stick(own: &Device, device: &Device) -> bool {
    (
        &own.bus,
        &own.class,
        &own.vendor_product,
        &own.serial_sha256,
    ) == (
        &device.bus,
        &device.class,
        &device.vendor_product,
        &device.serial_sha256,
    )
}

/// The boot stick is standard, so it goes under "Show everything", unless its state is wrong.
fn classify_for(
    device: &Device,
    boot_stick: Option<&Device>,
) -> (DeviceGroup, Option<&'static str>) {
    let ours = device.boot == Some(true)
        || boot_stick.is_some_and(|own| same_stick(own, device) || same_disk(own, device));
    if ours && device.allowed != device.blocked {
        (DeviceGroup::Technical, Some(BOOT_STICK_NOTE))
    } else {
        classify(device)
    }
}

fn classify(device: &Device) -> (DeviceGroup, Option<&'static str>) {
    // Policy mismatches always surface first so a disallowed/misconfigured device is never hidden.
    if !device.allowed && !device.blocked {
        return (
            DeviceGroup::Attention,
            Some("Disallowed by policy, not blocked."),
        );
    }
    if device.allowed && device.blocked {
        return (
            DeviceGroup::Attention,
            Some("Allowed by policy, but blocked."),
        );
    }
    if device.bus == "usb" && device.class == "storage" {
        let note = if device.blocked {
            "USB storage or imaging device (blocked)."
        } else {
            "USB storage or imaging device."
        };
        return (DeviceGroup::Attention, Some(note));
    }
    if is_phone_usb(device) {
        return (
            DeviceGroup::Attention,
            Some("Phone or tethering device (by USB vendor and class)."),
        );
    }
    if device.bus == "usb" && device.class == "wwan" {
        return (DeviceGroup::Attention, Some("USB cellular / WWAN modem."));
    }

    // Technical noise is checked strictly by structured fields, never by name alone.
    if (device.bus == "pci" && is_technical_pci(&device.class))
        || (device.bus == "usb" && device.class == "hub")
        || is_technical_host_input(device)
    {
        return (DeviceGroup::Technical, None);
    }

    // A newer stick reads it from the kernel (the USB port's `removable`, the bus a device sits on).
    match device.internal {
        Some(true) => return (DeviceGroup::BuiltIn, None),
        Some(false) => return (DeviceGroup::PluggedIn, None),
        None => {}
    }

    // Built-in devices are identified by bus/class (note: USB webcams lack a removable flag in the
    // protocol, so they intentionally stay in `PluggedIn` rather than trusting their name).
    let built_in = (matches!(device.bus.as_str(), "nvme" | "mmc" | "scsi")
        && device.class == "disk")
        || (device.bus == "pci" && matches!(device.class.as_str(), "wifi" | "ethernet"))
        || (device.bus == "bluetooth" && device.class == "adapter")
        || (matches!(device.bus.as_str(), "ps2" | "i2c") && device.class == "input")
        || (device.bus == "drm"
            && device.class == "display"
            && device.name.as_deref().is_some_and(is_internal_display));
    if built_in {
        return (DeviceGroup::BuiltIn, None);
    }

    // Fail-safe default: any unknown device stays visible.
    (DeviceGroup::PluggedIn, None)
}

fn primary_name(entries: &[Device]) -> Option<&str> {
    // Prefer the non-`input` device name (e.g. `usb/hid` product string) over auxiliary input nodes.
    if let Some(name) = entries
        .iter()
        .filter(|d| d.class != "input")
        .find_map(|d| d.name.as_deref().map(str::trim).filter(|n| !n.is_empty()))
    {
        return Some(name);
    }
    let input_names: Vec<&str> = entries
        .iter()
        .filter_map(|d| d.name.as_deref().map(str::trim).filter(|n| !n.is_empty()))
        .collect();
    input_names
        .iter()
        .copied()
        .filter(|n| !n.ends_with(" Consumer Control") && !n.ends_with(" System Control"))
        .min_by_key(|n| n.len())
        .or_else(|| input_names.first().copied())
}

fn pci_class_label(class: &str) -> &'static str {
    if class.len() < 2 {
        return "PCI device";
    }
    match class[..2].to_ascii_lowercase().as_str() {
        "01" => "Storage controller",
        "02" => "Network controller",
        "03" => "Graphics controller",
        "04" => "Audio controller",
        "05" => "Memory controller",
        "06" => "PCI bridge",
        "07" => "Communication controller",
        "08" => "System peripheral",
        "09" => "Input controller",
        "0a" => "Docking station",
        "0b" => "Processor",
        "0c" => {
            if class.eq_ignore_ascii_case("0c03") {
                "USB controller"
            } else {
                "Serial bus controller"
            }
        }
        "0d" => "Wireless controller",
        "10" => "Encryption controller",
        "11" => "Signal controller",
        _ => "PCI device",
    }
}

fn format_label(prefix: &str, name: Option<&str>) -> String {
    match name {
        Some(name) if name.eq_ignore_ascii_case(prefix) => prefix.to_owned(),
        Some(name) => format!("{prefix}: {name}"),
        None => prefix.to_owned(),
    }
}

fn device_label(entries: &[Device]) -> String {
    let name = primary_name(entries);
    let primary = entries
        .iter()
        .find(|d| d.class != "input")
        .unwrap_or(&entries[0]);
    match (primary.bus.as_str(), primary.class.as_str()) {
        ("usb", "storage") => format_label("USB storage", name),
        ("usb", "hub") => format_label("USB hub", name),
        ("usb", "audio") => format_label("Audio", name),
        ("usb", "video") => format_label("Camera", name),
        ("usb", "network") => format_label("USB network", name),
        ("drm", "display") => {
            let prefix = if name.is_some_and(is_internal_display) {
                "Built-in display"
            } else {
                "Display"
            };
            format_label(prefix, name)
        }
        ("nvme" | "mmc" | "scsi", "disk") => format_label("Internal disk", name),
        ("pci" | "usb", "wifi") => format_label("Wi-Fi", name),
        ("pci" | "usb", "ethernet") => format_label("Ethernet", name),
        ("pci" | "usb", "wwan") => format_label("Cellular modem", name),
        ("bluetooth", "adapter") => format_label("Bluetooth", name),
        ("thunderbolt", _) => format_label("Thunderbolt", name),
        ("pci", class) if name.is_none() => pci_class_label(class).to_owned(),
        (_, "hid" | "input") => {
            let lower = name.map(str::to_ascii_lowercase);
            let prefix = match lower.as_deref() {
                Some(n) if n.contains("mouse") && !n.contains("keyboard") => Some("Mouse"),
                Some(n) if n.contains("touchpad") || n.contains("trackpad") => Some("Touchpad"),
                Some(n) if n.contains("headset") || n.contains("headphone") => Some("Headset"),
                Some(n) if n.contains("keyboard") || n.contains("kbd") || n.contains("keypad") => {
                    Some("Keyboard")
                }
                _ => None,
            };
            match (prefix, name) {
                (Some(prefix), name) => format_label(prefix, name),
                (None, Some(name)) => name.to_owned(),
                (None, None) => format!("{} · {}", primary.bus, primary.class),
            }
        }
        _ => match name {
            Some(name) => name.to_owned(),
            None => format!("{} · {}", primary.bus, primary.class),
        },
    }
}

fn is_keyboard(entries: &[Device], group: DeviceGroup) -> bool {
    if group == DeviceGroup::Technical {
        return false;
    }
    if !entries
        .iter()
        .any(|d| matches!(d.class.as_str(), "hid" | "input"))
    {
        return false;
    }
    // Check the primary name so a gaming mouse whose auxiliary input node ends in "Mouse Keyboard"
    // does not falsely count as a second keyboard.
    let Some(lower) = primary_name(entries).map(str::to_ascii_lowercase) else {
        return false;
    };
    if (lower.contains("mouse") || lower.contains("touchpad") || lower.contains("headset"))
        && !lower.contains("keyboard")
    {
        return false;
    }
    lower.contains("keyboard") || lower.contains("kbd") || lower.contains("keypad")
}

struct PendingGroup {
    bus: String,
    vendor_product: Option<String>,
    serial: Option<String>,
    entries: Vec<Device>,
}

fn can_merge(group: &PendingGroup, device: &Device, vp: &str) -> bool {
    if group.bus != device.bus || group.vendor_product.as_deref() != Some(vp) {
        return false;
    }
    if let (Some(existing), Some(incoming)) =
        (group.serial.as_deref(), device.serial_sha256.as_deref())
        && existing != incoming
    {
        return false;
    }
    // `sys/class/input` emits multiple sub-nodes for one physical device; merge them into their
    // matching `(bus, vendor_product)` group. For non-input entries, `sys/bus/usb` and `sys/bus/pci`
    // emit one entry per physical device/function, so two identical non-input classes (e.g. two
    // identical USB keyboards without serials) stay separate.
    device.class == "input" || !group.entries.iter().any(|e| e.class == device.class)
}

fn merge_physical(devices: &[Device]) -> Vec<Vec<Device>> {
    // Visit non-input entries first so each physical USB/PCI device seeds its own group before
    // auxiliary `input` sub-nodes attach.
    let mut ordered: Vec<&Device> = devices.iter().collect();
    ordered.sort_by_key(|d| d.class == "input");
    let mut groups: Vec<PendingGroup> = Vec::new();
    for device in ordered {
        let vp = nonzero_vendor_product(device.vendor_product.as_deref());
        if let Some(vp_str) = vp.as_deref()
            && let Some(target) = groups.iter_mut().find(|g| can_merge(g, device, vp_str))
        {
            if target.serial.is_none() {
                target.serial.clone_from(&device.serial_sha256);
            }
            target.entries.push(device.clone());
            continue;
        }
        groups.push(PendingGroup {
            bus: device.bus.clone(),
            vendor_product: vp,
            serial: device.serial_sha256.clone(),
            entries: vec![device.clone()],
        });
    }
    groups.into_iter().map(|g| g.entries).collect()
}

fn boot_label(note: Option<&str>, entries: &[Device]) -> String {
    if note == Some(BOOT_STICK_NOTE) {
        "This stick".to_owned()
    } else {
        device_label(entries)
    }
}

fn group_devices(devices: &[Device], boot_stick: Option<&Device>) -> GroupedDevices {
    // Two current devices that look like the boot stick cannot be told apart, so none is hidden.
    let boot_stick =
        boot_stick.filter(|own| devices.iter().filter(|d| same_stick(own, d)).count() == 1);
    let items: Vec<GroupedDevice> = merge_physical(devices)
        .into_iter()
        .map(|entries| {
            let mut group = DeviceGroup::Technical;
            let mut note: Option<String> = None;
            for entry in &entries {
                let (entry_group, entry_note) = classify_for(entry, boot_stick);
                if entry_group < group {
                    group = entry_group;
                    note = entry_note.map(str::to_owned);
                } else if entry_group == group && note.is_none() {
                    note = entry_note.map(str::to_owned);
                }
            }
            GroupedDevice {
                label: boot_label(note.as_deref(), &entries),
                group,
                note,
                mismatch: entries.iter().any(|d| d.allowed == d.blocked),
                allowed: entries.iter().all(|d| d.allowed),
                blocked: entries.iter().any(|d| d.blocked),
                entries,
            }
        })
        .collect();
    // An old stick lists itself twice (USB storage and SCSI disk): show one "This stick".
    let (own, mut items): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|item| item.note.as_deref() == Some(BOOT_STICK_NOTE));
    let mut own = own.into_iter();
    if let Some(mut stick) = own.next() {
        for twin in own {
            stick.entries.extend(twin.entries);
        }
        items.push(stick);
    }

    // Promote every keyboard after the first (preferring a built-in keyboard as primary) to
    // `Attention` because keystroke-injection hardware enumerates as an extra keyboard.
    let mut keyboard_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| is_keyboard(&item.entries, item.group))
        .map(|(idx, _)| idx)
        .collect();
    keyboard_indices.sort_by_key(|&idx| items[idx].group != DeviceGroup::BuiltIn);
    for &idx in keyboard_indices.iter().skip(1) {
        let item = &mut items[idx];
        item.group = DeviceGroup::Attention;
        item.note = match item.note.take() {
            Some(existing) if !existing.contains(SECOND_KEYBOARD_NOTE) => {
                Some(format!("{existing} {SECOND_KEYBOARD_NOTE}"))
            }
            Some(existing) => Some(existing),
            None => Some(SECOND_KEYBOARD_NOTE.to_owned()),
        };
    }

    let mut out = GroupedDevices {
        attention: Vec::new(),
        plugged_in: Vec::new(),
        built_in: Vec::new(),
        technical: Vec::new(),
    };
    for item in items {
        match item.group {
            DeviceGroup::Attention => out.attention.push(item),
            DeviceGroup::PluggedIn => out.plugged_in.push(item),
            DeviceGroup::BuiltIn => out.built_in.push(item),
            DeviceGroup::Technical => out.technical.push(item),
        }
    }
    out
}

fn summarize_history(
    entries: &[HistoryEntry],
    boot_sticks: &BTreeMap<&str, Device>,
) -> Vec<DeviceChangeSummary> {
    let mut out = Vec::new();
    for entry in entries {
        // Only a boot report is known to hold the stick once: a later add of the same drive stays visible.
        let boot_stick = boot_sticks
            .get(entry.boot.as_str())
            .filter(|_| entry.trigger == DeviceTrigger::Boot);
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        for change in &entry.changes {
            match (&change.before, &change.after) {
                (None, Some(after)) => added.push(after.clone()),
                (Some(before), None) => removed.push(before.clone()),
                (Some(before), Some(after)) => changed.push((before.clone(), after.clone())),
                (None, None) => {}
            }
        }
        for (action, list) in [("added", added), ("removed", removed)] {
            for merged in merge_physical(&list) {
                let group = merged
                    .iter()
                    .map(|d| classify_for(d, boot_stick).0)
                    .min()
                    .unwrap_or(DeviceGroup::PluggedIn);
                let mismatch = merged.iter().any(|d| d.allowed == d.blocked);
                let ours = merged
                    .iter()
                    .all(|d| classify_for(d, boot_stick).1 == Some(BOOT_STICK_NOTE));
                let label = boot_label(ours.then_some(BOOT_STICK_NOTE), &merged);
                let representative = merged
                    .iter()
                    .find(|d| d.class != "input")
                    .or(merged.first())
                    .cloned();
                out.push(DeviceChangeSummary {
                    received_at: entry.received_at,
                    trigger: entry.trigger,
                    action,
                    label,
                    group,
                    mismatch,
                    before: (action == "removed")
                        .then(|| representative.clone())
                        .flatten(),
                    after: (action == "added").then_some(representative).flatten(),
                });
            }
        }
        for (before, after) in changed {
            let group = classify_for(&before, boot_stick)
                .0
                .min(classify_for(&after, boot_stick).0);
            let mismatch = before.allowed == before.blocked || after.allowed == after.blocked;
            out.push(DeviceChangeSummary {
                received_at: entry.received_at,
                trigger: entry.trigger,
                action: "changed",
                label: boot_label(
                    classify_for(&after, boot_stick).1,
                    std::slice::from_ref(&after),
                ),
                group,
                mismatch,
                before: Some(before),
                after: Some(after),
            });
        }
    }
    out
}

#[derive(Serialize)]
pub(crate) struct DeviceView {
    status: DeviceStatus,
    latest: Option<DeviceSnapshot>,
    pub(crate) history: Vec<HistoryEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grouped: Option<GroupedDevices>,
    grouped_history: Vec<DeviceChangeSummary>,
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
        let history = history(&stored, &boots, boot);
        // Each boot is judged on its own boot report: another boot may have had other drives.
        let boot_sticks: BTreeMap<&str, Device> = history
            .iter()
            .map(|entry| entry.boot.as_str())
            .chain(boot)
            .filter_map(|id| Some((id, boot_stick(&stored, id)?)))
            .collect();
        let grouped = latest.as_ref().map(|snapshot| {
            let own = boot.and_then(|id| boot_sticks.get(id));
            group_devices(&snapshot.report.devices, own)
        });
        let grouped_history = summarize_history(&history, &boot_sticks);
        Ok(Some(DeviceView {
            status,
            latest,
            history,
            grouped,
            grouped_history,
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

    fn dev(
        bus: &str,
        class: &str,
        vp: Option<&str>,
        name: Option<&str>,
        serial: Option<&str>,
        allowed: bool,
        blocked: bool,
    ) -> Device {
        Device {
            bus: bus.to_owned(),
            class: class.to_owned(),
            vendor_product: vp.map(str::to_owned),
            name: name.map(str::to_owned),
            serial_sha256: serial.map(str::to_owned),
            allowed,
            blocked,
            boot: None,
            internal: None,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn classification_hides_only_known_technical_and_resists_name_spoofing() {
        // Known technical PCI and USB hub entries.
        assert_eq!(
            classify(&dev(
                "pci",
                "0600",
                Some("8086:9a14"),
                None,
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Technical
        );
        assert_eq!(
            classify(&dev(
                "pci",
                "0c03",
                Some("8086:a0ed"),
                None,
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Technical
        );
        assert_eq!(
            classify(&dev(
                "usb",
                "hub",
                Some("1d6b:0002"),
                Some("xHCI Host Controller"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Technical
        );
        // Unknown PCI class and docking stations stay visible.
        assert_eq!(
            classify(&dev(
                "pci",
                "unknown",
                Some("1234:5678"),
                None,
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        assert_eq!(
            classify(&dev(
                "pci",
                "0a00",
                Some("1234:5678"),
                None,
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );

        // Exact host-bus ACPI buttons and HDA jacks are technical.
        assert_eq!(
            classify(&dev(
                "other",
                "input",
                Some("0000:0001"),
                Some("Power Button"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Technical
        );
        assert_eq!(
            classify(&dev(
                "other",
                "input",
                Some("0000:0000"),
                Some("HDA Intel PCH Headphone"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Technical
        );

        // Anti-spoofing: USB devices claiming to be HDA, USB Hub, or Power Button stay visible.
        assert_eq!(
            classify(&dev(
                "usb",
                "hid",
                Some("1234:5678"),
                Some("HDA Intel PCH Headphone"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        assert_eq!(
            classify(&dev(
                "usb",
                "hid",
                Some("1234:5678"),
                Some("Linux Foundation 2.0 root hub"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        assert_eq!(
            classify(&dev(
                "usb",
                "input",
                Some("0000:0001"),
                Some("Power Button"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        // Anti-spoofing: unknown `other` inputs (e.g. uinput virtual keyboards) stay visible.
        assert_eq!(
            classify(&dev(
                "other",
                "input",
                Some("0000:0000"),
                Some("ydotoold virtual device"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        assert_eq!(
            classify(&dev(
                "other",
                "input",
                None,
                Some("Power Button"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn built_in_vs_plugged_in_and_attention_rules() {
        // Built-in by structured bus/class.
        for built_in in [
            dev("nvme", "disk", None, Some("Samsung SSD"), None, true, false),
            dev("mmc", "disk", None, Some("eMMC"), None, true, false),
            dev("scsi", "disk", None, Some("SATA SSD"), None, true, false),
            dev("pci", "wifi", None, Some("wlan0"), None, true, false),
            dev("pci", "ethernet", None, Some("enp0s3"), None, true, false),
            dev(
                "bluetooth",
                "adapter",
                None,
                Some("hci0"),
                None,
                true,
                false,
            ),
            dev(
                "ps2",
                "input",
                Some("0001:0001"),
                Some("AT Translated Set 2 keyboard"),
                None,
                true,
                false,
            ),
            dev(
                "i2c",
                "input",
                Some("06cb:1234"),
                Some("Synaptics Touchpad"),
                None,
                true,
                false,
            ),
            dev(
                "drm",
                "display",
                None,
                Some("card0-eDP-1"),
                None,
                true,
                false,
            ),
        ] {
            assert_eq!(classify(&built_in).0, DeviceGroup::BuiltIn, "{built_in:?}");
        }

        // External display and USB webcam stay plugged in (USB lacks a built-in flag).
        assert_eq!(
            classify(&dev(
                "drm",
                "display",
                None,
                Some("card0-HDMI-A-1"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        assert_eq!(
            classify(&dev(
                "usb",
                "video",
                Some("04f2:b6d9"),
                Some("Integrated Camera"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );

        // Attention: USB storage, phone tethering/ADB, and policy mismatches.
        let (group, note) = classify(&dev(
            "usb",
            "storage",
            Some("0781:5583"),
            Some("Ultra Fit"),
            None,
            false,
            false,
        ));
        assert_eq!(group, DeviceGroup::Attention);
        assert!(note.unwrap().contains("not blocked"));

        let (group, note) = classify(&dev(
            "usb",
            "storage",
            Some("0781:5583"),
            Some("Ultra Fit"),
            None,
            false,
            true,
        ));
        assert_eq!(group, DeviceGroup::Attention);
        assert!(note.unwrap().contains("blocked"));

        assert_eq!(
            classify(&dev(
                "usb",
                "network",
                Some("18d1:4ee3"),
                Some("Pixel"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Attention
        );
        assert_eq!(
            classify(&dev(
                "usb",
                "class-ff",
                Some("05ac:12a8"),
                Some("iPhone"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::Attention
        );
        // Apple HID keyboard/mouse is not flagged as a phone.
        assert_eq!(
            classify(&dev(
                "usb",
                "hid",
                Some("05ac:024f"),
                Some("Magic Keyboard"),
                None,
                true,
                false
            ))
            .0,
            DeviceGroup::PluggedIn
        );
        // Mismatch overrides technical classification.
        assert_eq!(
            classify(&dev(
                "usb",
                "hub",
                Some("1d6b:0002"),
                None,
                None,
                false,
                false
            ))
            .0,
            DeviceGroup::Attention
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn merges_same_physical_device_and_keeps_distinct_or_zero_id_devices_separate() {
        let s1 = "1".repeat(64);
        let s2 = "2".repeat(64);
        let devices = vec![
            // Same Logitech mouse (USB HID + two input nodes).
            dev(
                "usb",
                "hid",
                Some("046d:c084"),
                Some("Logitech G203"),
                Some(&s1),
                true,
                false,
            ),
            dev(
                "usb",
                "input",
                Some("046d:c084"),
                Some("Logitech G203"),
                None,
                true,
                false,
            ),
            dev(
                "usb",
                "input",
                Some("046d:c084"),
                Some("Logitech G203 Consumer Control"),
                None,
                true,
                false,
            ),
            // Two distinct devices with zero/missing IDs.
            dev(
                "usb",
                "hid",
                Some("0000:0000"),
                Some("Gadget A"),
                None,
                true,
                false,
            ),
            dev(
                "usb",
                "hid",
                Some("0000:0000"),
                Some("Gadget B"),
                None,
                true,
                false,
            ),
            dev(
                "usb",
                "hid",
                Some("0000:1234"),
                Some("Gadget C"),
                None,
                true,
                false,
            ),
            dev("usb", "hid", None, Some("Gadget D"), None, true, false),
            // Two identical USB drives with different serials stay separate.
            dev(
                "usb",
                "storage",
                Some("0781:5583"),
                Some("Flash"),
                Some(&s1),
                false,
                true,
            ),
            dev(
                "usb",
                "storage",
                Some("0781:5583"),
                Some("Flash"),
                Some(&s2),
                false,
                true,
            ),
            // Two identical non-input USB devices without serials stay separate.
            dev(
                "usb",
                "audio",
                Some("0d8c:0014"),
                Some("Headset"),
                None,
                true,
                false,
            ),
            dev(
                "usb",
                "audio",
                Some("0d8c:0014"),
                Some("Headset"),
                None,
                true,
                false,
            ),
            // PCI and USB sharing a VID:PID do not merge.
            dev(
                "pci",
                "unknown",
                Some("046d:c084"),
                Some("PCI Mystery"),
                None,
                true,
                false,
            ),
        ];
        let grouped = group_devices(&devices, None);
        assert_eq!(grouped.attention.len(), 2);
        let mouse = grouped
            .plugged_in
            .iter()
            .find(|g| g.entries.len() == 3)
            .expect("merged mouse");
        assert_eq!(mouse.entries.len(), 3);
        // 1 mouse + 4 zero/missing + 2 headsets + 1 PCI mystery = 8.
        assert_eq!(grouped.plugged_in.len(), 8);
    }

    #[test]
    fn second_keyboard_is_promoted_to_attention_without_false_positive_on_mouse() {
        let devices = vec![
            dev(
                "ps2",
                "input",
                Some("0001:0001"),
                Some("AT Translated Set 2 keyboard"),
                None,
                true,
                false,
            ),
            // Gaming mouse with auxiliary "Keyboard" input node should NOT trigger second keyboard.
            dev(
                "usb",
                "hid",
                Some("046d:c084"),
                Some("G203 Gaming Mouse"),
                None,
                true,
                false,
            ),
            dev(
                "usb",
                "input",
                Some("046d:c084"),
                Some("G203 Gaming Mouse Keyboard"),
                None,
                true,
                false,
            ),
        ];
        let grouped = group_devices(&devices, None);
        assert_eq!(grouped.attention, Vec::new());
        assert_eq!(grouped.built_in.len(), 1);
        assert_eq!(grouped.plugged_in.len(), 1);
        assert_eq!(grouped.plugged_in[0].label, "Mouse: G203 Gaming Mouse");

        // Adding a second real keyboard promotes it to attention while keeping the built-in primary.
        let mut with_second = devices;
        with_second.push(dev(
            "usb",
            "hid",
            Some("413c:2113"),
            Some("Dell KB216 Keyboard"),
            None,
            true,
            false,
        ));
        with_second.push(dev(
            "usb",
            "input",
            Some("413c:2113"),
            Some("Dell KB216 Keyboard"),
            None,
            true,
            false,
        ));
        let grouped = group_devices(&with_second, None);
        assert_eq!(grouped.built_in.len(), 1);
        assert_eq!(grouped.attention.len(), 1);
        assert_eq!(grouped.attention[0].label, "Keyboard: Dell KB216 Keyboard");
        assert_eq!(
            grouped.attention[0].note.as_deref(),
            Some(SECOND_KEYBOARD_NOTE)
        );
    }

    #[test]
    fn history_summary_deduplicates_and_tags_technical() {
        let mouse_hid = dev(
            "usb",
            "hid",
            Some("046d:c084"),
            Some("G203 Mouse"),
            None,
            true,
            false,
        );
        let mouse_in = dev(
            "usb",
            "input",
            Some("046d:c084"),
            Some("G203 Mouse"),
            None,
            true,
            false,
        );
        let hub = dev(
            "usb",
            "hub",
            Some("1d6b:0002"),
            Some("Root Hub"),
            None,
            true,
            false,
        );
        let drive = dev(
            "usb",
            "storage",
            Some("0781:5583"),
            Some("SanDisk"),
            None,
            false,
            true,
        );

        // `history` is newest-first.
        let entries = vec![
            HistoryEntry {
                boot: String::new(),
                received_at: START + Duration::minutes(5),
                trigger: DeviceTrigger::Change,
                changes: vec![
                    DeviceChange {
                        before: None,
                        after: Some(mouse_hid),
                    },
                    DeviceChange {
                        before: None,
                        after: Some(mouse_in),
                    },
                    DeviceChange {
                        before: None,
                        after: Some(drive),
                    },
                ],
            },
            HistoryEntry {
                boot: String::new(),
                received_at: START,
                trigger: DeviceTrigger::Boot,
                changes: vec![DeviceChange {
                    before: None,
                    after: Some(hub),
                }],
            },
        ];
        let summary = summarize_history(&entries, &BTreeMap::new());
        // Mouse HID + input merge into 1 added entry, drive is 1 added entry, hub is 1 boot entry.
        assert_eq!(summary.len(), 3);
        assert!(
            summary
                .iter()
                .any(|s| s.label == "Mouse: G203 Mouse" && s.action == "added")
        );
        assert!(
            summary
                .iter()
                .any(|s| s.label == "USB storage: SanDisk" && s.group == DeviceGroup::Attention)
        );
        assert!(
            summary
                .iter()
                .any(|s| s.group == DeviceGroup::Technical && s.trigger == DeviceTrigger::Boot)
        );
    }

    fn report_at(
        boot: &str,
        seq: u64,
        trigger: &str,
        devices: &[Device],
        at: OffsetDateTime,
    ) -> StoredEvent {
        let mut stored = device_event(at, true);
        stored.event.boot_id = boot.to_owned();
        stored.event.seq = seq;
        stored.event.payload =
            json!({"trigger": trigger, "policy_in_force": true, "devices": devices});
        stored
    }

    fn usb_drive(serial: &str) -> Device {
        dev(
            "usb",
            "storage",
            Some("0781:5583"),
            Some("Drive"),
            Some(serial),
            true,
            false,
        )
    }

    #[test]
    fn the_only_usb_storage_at_boot_is_the_boot_stick_and_is_not_a_warning() {
        let ours = usb_drive("aa");
        let theirs = usb_drive("bb");
        let boot = report_at("b", 1, "boot", std::slice::from_ref(&ours), START);
        let later = report_at("b", 2, "change", &[ours.clone(), theirs.clone()], START);
        let stored = [later, boot];
        let own = boot_stick(&stored, "b");
        assert_eq!(own.as_ref(), Some(&ours));
        let mut lookalike = ours.clone();
        lookalike.vendor_product = Some("0781:9999".to_owned());
        assert_eq!(group_devices(&[lookalike], own.as_ref()).attention.len(), 1);
        let grouped = group_devices(&[ours, theirs], own.as_ref());
        assert_eq!(grouped.technical.len(), 1);
        assert_eq!(grouped.technical[0].note.as_deref(), Some(BOOT_STICK_NOTE));
        assert_eq!(grouped.attention.len(), 1);
    }

    #[test]
    fn two_usb_drives_at_boot_or_a_later_report_leave_everything_visible() {
        let two = report_at("b", 1, "boot", &[usb_drive("aa"), usb_drive("bb")], START);
        assert_eq!(boot_stick(&[two], "b"), None);
        let late = report_at("b", 1, "change", &[usb_drive("aa")], START);
        assert_eq!(boot_stick(&[late], "b"), None);
        // A newer stick marks itself, so the guess stays out even when it marks nothing.
        let mut marked = usb_drive("aa");
        marked.internal = Some(false);
        let new = report_at("b", 1, "boot", &[marked], START);
        assert_eq!(boot_stick(&[new], "b"), None);
    }

    /// The owner's laptop booted from a `SanDisk` stick, as an old stick reports it: the stick twice
    /// (USB storage and a SCSI disk of the same name) and every part of the laptop.
    fn owner_laptop(serial: Option<&str>) -> Vec<Device> {
        let entry = |bus, class, vp, name| dev(bus, class, vp, Some(name), None, true, false);
        vec![
            entry("bluetooth", "adapter", None, "hci0"),
            entry(
                "usb",
                "video",
                Some("0408:5348"),
                "HP Wide Vision HD Camera",
            ),
            entry("usb", "class-ff", Some("04f3:0c7d"), "ELAN:ARM-M4"),
            entry("usb", "hid", Some("0b05:19f6"), "ASUS MOUSE MD200"),
            entry("usb", "network", Some("8087:0033"), "Bluetooth Radio"),
            dev(
                "usb",
                "storage",
                Some("0781:5596"),
                Some("SanDisk 3.2Gen1"),
                serial,
                true,
                false,
            ),
            entry("drm", "display", None, "card0-eDP-1"),
            entry("nvme", "disk", None, "SAMSUNG MZVLQ256HBJD-00BH1"),
            entry("pci", "wifi", None, "wlo1"),
            entry("scsi", "disk", None, "SanDisk 3.2Gen1"),
            entry(
                "i2c",
                "input",
                Some("04f3:315d"),
                "ELAN0754:00 04F3:315D Mouse",
            ),
            entry("other", "input", Some("0000:0000"), "HP WMI hotkeys"),
            entry(
                "ps2",
                "input",
                Some("0001:0001"),
                "AT Translated Set 2 keyboard",
            ),
        ]
    }

    fn labels(items: &[GroupedDevice]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn an_old_stick_is_found_with_or_without_a_serial_and_shown_once() {
        for serial in [Some("aa"), None] {
            let devices = owner_laptop(serial);
            let stored = [report_at("b", 1, "boot", &devices, START)];
            let own = boot_stick(&stored, "b");
            let grouped = group_devices(&devices, own.as_ref());
            assert_eq!(grouped.attention, Vec::new(), "{serial:?}");
            let stick: Vec<_> = grouped
                .technical
                .iter()
                .filter(|item| item.label == "This stick")
                .collect();
            assert_eq!(stick.len(), 1);
            assert_eq!(stick[0].entries.len(), 2);
            // Without the new field the laptop's own USB parts cannot be told from plugged ones.
            assert_eq!(
                labels(&grouped.plugged_in),
                [
                    "Camera: HP Wide Vision HD Camera",
                    "ELAN:ARM-M4",
                    "Mouse: ASUS MOUSE MD200",
                    "USB network: Bluetooth Radio",
                    "HP WMI hotkeys"
                ]
            );
        }
    }

    #[test]
    fn a_new_stick_shows_only_what_was_plugged_in() {
        let mut devices = owner_laptop(Some("aa"));
        // A newer stick does not list itself as a SCSI disk and marks every device.
        devices.retain(|d| d.bus != "scsi");
        for device in &mut devices {
            device.internal = Some(device.name.as_deref() != Some("ASUS MOUSE MD200"));
            if device.class == "storage" {
                device.boot = Some(true);
                device.internal = Some(false);
            }
        }
        let grouped = group_devices(&devices, None);
        assert_eq!(grouped.attention, Vec::new());
        assert_eq!(labels(&grouped.plugged_in), ["Mouse: ASUS MOUSE MD200"]);
        assert_eq!(labels(&grouped.technical), ["This stick"]);
        assert_eq!(grouped.built_in.len(), 10);
        // The history hides the same built-in parts and labels the stick.
        let stored = [report_at("b", 1, "boot", &devices, START)];
        let summary = summarize_history(&history(&stored, &[], Some("b")), &BTreeMap::new());
        let shown: Vec<_> = summary
            .iter()
            .filter(|c| !matches!(c.group, DeviceGroup::BuiltIn | DeviceGroup::Technical))
            .map(|c| c.label.as_str())
            .collect();
        assert_eq!(shown, ["Mouse: ASUS MOUSE MD200"]);
        assert!(summary.iter().any(|c| c.label == "This stick"));
    }

    #[test]
    fn unknown_and_plugged_in_storage_stay_visible() {
        let mut other = usb_drive("bb");
        other.internal = Some(false);
        let mut unknown = dev(
            "usb",
            "hid",
            Some("1234:5678"),
            Some("Gadget"),
            None,
            true,
            false,
        );
        unknown.internal = None;
        let mut stick = usb_drive("aa");
        stick.boot = Some(true);
        let grouped = group_devices(&[stick, other, unknown], None);
        assert_eq!(labels(&grouped.attention), ["USB storage: Drive"]);
        assert_eq!(labels(&grouped.plugged_in), ["Gadget"]);
    }

    #[test]
    fn a_boot_stick_with_a_wrong_state_still_needs_attention() {
        let mut ours = usb_drive("aa");
        ours.allowed = false;
        let grouped = group_devices(&[ours.clone()], Some(&ours));
        assert_eq!(grouped.attention.len(), 1);
    }

    #[test]
    fn history_lists_everything_present_at_each_boot_then_the_changes() {
        let mouse = dev(
            "usb",
            "hid",
            Some("046d:c084"),
            Some("Mouse"),
            None,
            true,
            false,
        );
        let hub = dev(
            "usb",
            "hub",
            Some("1d6b:0002"),
            Some("Hub"),
            None,
            true,
            false,
        );
        let stored = [
            report_at("one", 1, "boot", &[mouse.clone(), hub.clone()], START),
            report_at(
                "one",
                2,
                "change",
                std::slice::from_ref(&hub),
                START + Duration::minutes(5),
            ),
            report_at(
                "two",
                1,
                "boot",
                &[mouse.clone(), hub],
                START + Duration::minutes(60),
            ),
        ];
        let boots = [];
        let entries = history(&stored, &boots, Some("two"));
        let summary = summarize_history(&entries, &BTreeMap::new());
        let seen: Vec<_> = summary
            .iter()
            .map(|c| (c.label.as_str(), c.action, c.trigger))
            .collect();
        // Newest first: the second boot lists both devices again, even though the mouse was
        // already known, and it does not repeat the removal from the first boot.
        assert_eq!(
            seen.iter().filter(|c| c.2 == DeviceTrigger::Boot).count(),
            4
        );
        assert_eq!(seen.iter().filter(|c| c.1 == "removed").count(), 1);
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn the_boot_stick_is_judged_per_boot_in_the_history() {
        let (a, b) = (usb_drive("aa"), usb_drive("bb"));
        let stored = [
            report_at("one", 1, "boot", &[a.clone(), b], START),
            report_at(
                "two",
                1,
                "boot",
                std::slice::from_ref(&a),
                START + Duration::minutes(60),
            ),
        ];
        let entries = history(&stored, &[], Some("two"));
        let sticks: BTreeMap<&str, Device> = ["one", "two"]
            .into_iter()
            .filter_map(|id| Some((id, boot_stick(&stored, id)?)))
            .collect();
        let groups: Vec<_> = summarize_history(&entries, &sticks)
            .iter()
            .map(|c| c.group)
            .collect();
        // Boot two hides its stick; boot one could not tell its two drives apart, so both stay.
        assert_eq!(
            groups
                .iter()
                .filter(|g| **g == DeviceGroup::Attention)
                .count(),
            2
        );
        assert_eq!(groups.len(), 3);
    }

    #[test]
    fn two_devices_that_look_like_the_boot_stick_are_both_shown() {
        let ours = usb_drive("aa");
        let grouped = group_devices(&[ours.clone(), ours.clone()], Some(&ours));
        assert_eq!(grouped.technical.len(), 0);
    }

    #[test]
    fn a_consistent_copy_is_not_hidden_next_to_a_mismatched_twin() {
        let ours = usb_drive("aa");
        let mut twin = ours.clone();
        twin.allowed = false;
        let grouped = group_devices(&[ours.clone(), twin], Some(&ours));
        assert_eq!(grouped.technical.len(), 0);
    }

    #[test]
    fn a_later_add_of_the_boot_stick_drive_stays_visible_in_the_history() {
        let ours = usb_drive("aa");
        let stored = [
            report_at("b", 1, "boot", std::slice::from_ref(&ours), START),
            report_at("b", 2, "change", &[], START + Duration::minutes(1)),
            report_at(
                "b",
                3,
                "change",
                std::slice::from_ref(&ours),
                START + Duration::minutes(2),
            ),
        ];
        let sticks = BTreeMap::from([("b", ours.clone())]);
        let summary = summarize_history(&history(&stored, &[], Some("b")), &sticks);
        let groups: Vec<_> = summary.iter().map(|c| (c.trigger, c.group)).collect();
        assert!(groups.contains(&(DeviceTrigger::Boot, DeviceGroup::Technical)));
        assert_eq!(
            groups
                .iter()
                .filter(|g| g.1 == DeviceGroup::Attention)
                .count(),
            2
        );
    }

    #[test]
    fn changes_inside_a_trimmed_gap_are_not_shown_as_changes() {
        let mouse = dev(
            "usb",
            "hid",
            Some("046d:c084"),
            Some("Mouse"),
            None,
            true,
            false,
        );
        let mut stored = vec![report_at(
            "b",
            1,
            "boot",
            std::slice::from_ref(&mouse),
            START,
        )];
        // The mouse left inside the trimmed interval; the window starts at seq 6 without it.
        for seq in 6..6 + u64::from(MAX_DEVICE_REPORTS) {
            stored.push(report_at(
                "b",
                seq,
                "change",
                &[],
                START + Duration::minutes(10),
            ));
        }
        let entries = history(&stored, &[], Some("b"));
        assert!(
            entries
                .iter()
                .all(|e| e.changes.iter().all(|c| c.before.is_none()))
        );
    }
}
