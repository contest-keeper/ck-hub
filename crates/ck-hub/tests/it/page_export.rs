//! Parts of the page script that run in the browser are run here with Node, on the lines taken out of it:
//! the cell formatter of the CSV export and the table of a stick's submissions.

use std::process::Command;

const PAGE: &str = include_str!("../../src/page/app.js");

#[test]
fn a_cell_that_would_run_as_a_formula_gets_a_leading_apostrophe() {
    let script = format!(
        "{}\nconsole.log(JSON.stringify([\
         csvCell('=HYPERLINK(\"x\")'), csvCell('+1'), csvCell('-1'), csvCell('@sum'),\
         csvCell('\\tx'), csvCell('\\rx'), csvCell('\\n=1'), csvCell('  @sum'), \
         csvCell('Team A'), csvCell('say \"hi\"'), csvCell(7), csvCell(null), csvCell('%x'), csvCell('|x')]));",
        function_source("csvCell")
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let cells: Vec<String> =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    assert_eq!(
        cells,
        [
            "\"'=HYPERLINK(\"\"x\"\")\"",
            "\"'+1\"",
            "\"'-1\"",
            "\"'@sum\"",
            "\"'\tx\"",
            "\"'\rx\"",
            "\"'\n=1\"",
            "\"'  @sum\"",
            "\"Team A\"",
            "\"say \"\"hi\"\"\"",
            "\"7\"",
            "\"\"",
            "\"'%x\"",
            "\"'|x\"",
        ]
    );
}

/// The script with the page's `t()` and `tn()` in front, reading the English catalogue as /assets/i18n.js does.
fn with_texts(script: &str) -> String {
    // Node reads the files itself: inlined, the catalogue makes the command line too long on Windows.
    let page =
        serde_json::to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/page/")).expect("a string");
    format!(
        "var {{ CK_LANG, CK_LOCALE, t, tn }} = (() => {{ const fs = require(\"fs\"); const page = {page};\n\
         return new Function(\"document\", \"CK_TEXTS\", fs.readFileSync(page + \"i18n.js\", \"utf8\") + \"\\nreturn {{ CK_LANG, CK_LOCALE, t, tn }};\")\n\
         ({{ cookie: \"\" }}, {{ en: JSON.parse(fs.readFileSync(page + \"i18n/en.json\", \"utf8\")) }}); }})();\n{script}"
    )
}

/// The source of `function name`, up to the `}` that closes it at the start of a line.
fn function_source(name: &str) -> String {
    let start = format!("function {name}(");
    let mut lines = PAGE.lines().skip_while(|line| !line.starts_with(&start));
    let mut source = Vec::new();
    for line in lines.by_ref() {
        source.push(line);
        if line == "}" {
            return source.join("\n");
        }
    }
    panic!("the page script defines {name}");
}

// The details drawer is 520px wide, so app.css shows each row of a submissions table as a card and hides the
// header row; the cards take their labels from `data-label`. Without them every line would be a bare value.
#[test]
fn a_submissions_row_carries_the_name_of_each_column_for_the_card_view() {
    let script = format!(
        "const el = (tag, className) => ({{ tag, className: className || '', dataset: {{}}, children: [],          appendChild(child) {{ this.children.push(child); return child; }} }});
         const document = {{ createTextNode: (text) => ({{ text }}) }};
{}
         const table = plainProofTable(['Time', 'User'], [[['8:54', 'alice'], 'ok']]).children[0];
         console.log(JSON.stringify([table.className, table.children[0].className,          table.children[1].children.map((td) => td.dataset.label)]));",
        function_source("plainProofTable")
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let seen: (String, String, Vec<Option<String>>) =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    assert_eq!(
        seen,
        (
            "cards".to_owned(),
            "cards-head".to_owned(),
            vec![Some("Time".to_owned()), Some("User".to_owned())]
        )
    );
}

/// A `const` object that spans lines, up to the line `};`.
fn block_source(start: &str) -> String {
    let mut lines = PAGE.lines().skip_while(|line| !line.starts_with(start));
    let mut source = Vec::new();
    for line in lines.by_ref() {
        source.push(line);
        if line == "};" {
            return source.join("\n");
        }
    }
    panic!("the page script defines {start}");
}

fn line_source(start: &str) -> &'static str {
    PAGE.lines()
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("the page script has a line starting {start}"))
}

/// Only one image is recommended: the newest stable Debian across hardware profiles, whatever order the
/// manifest lists them in; a tie keeps the first.
#[test]
fn the_newest_stable_debian_image_is_the_one_recommended() {
    let script = format!(
        "{}\n{}\n{}\n\
         const img = (family, version, profile) => ({{ family, version, profile }});\n\
         const pick = (images) => {{ const r = pickRecommended(images); return r ? r.profile : null; }};\n\
         const a = img('debian', '0.9.0', 'generic'), b = img('debian', '0.10.0', 'rpi');\n\
         console.log(JSON.stringify([pick([a, b]), pick([b, a]),\n\
           pick([img('debian', '0.1.0', 'x'), img('debian', '0.1.0', 'y')]),\n\
           pick([img('ubuntu', '9.0.0', 'u'), img('debian', '0.2.0', 'd'), img('debian', '0.3.0-dev.1', 'dev')]),\n\
           pick([img('debian-light', '1.0.0', 'l'), img('ubuntu', '1.0.0', 'u')])]));",
        line_source("const isDevBuild"),
        line_source("const RECOMMENDED_FAMILY"),
        function_source("pickRecommended"),
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let picked: Vec<Option<String>> =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    assert_eq!(
        picked,
        [
            Some("rpi".to_owned()),
            Some("rpi".to_owned()),
            Some("x".to_owned()),
            Some("d".to_owned()),
            None
        ]
    );
}

/// The stick-details renderers take text a stick chose: markup stays literal text, a missing field or an
/// empty list still renders, a zero is shown, and the alert tables of one device and of the whole list page apart.
#[test]
fn the_connectivity_renderers_keep_hostile_text_literal_and_page_each_alert_table_apart() {
    let script = format!(
        "const text = (n) => (n.text ?? '') + (n.children || []).map(text).join('|');
         const el = (tag, className, t) => ({{ tag, className, text: t, children: [], appendChild(c) {{ this.children.push(c); return c; }} }});
         const bytesText = (n) => n + ' B', btService = (u) => u;
         const alertPicture = () => 'No picture';
         const ids = [];
         const proofTable = (head, rows, id) => {{ ids.push(id); return el('table'); }};
{}\n{}\n{}\n{}\
         const evil = '<img src=x onerror=alert(1)>';
         const net = networkSection({{ last: {{ connectivity: {{ networks: [{{ name: evil, signal_percent: 0 }}, {{}}], local_overrides: [evil] }} }} }});
         const none = networkSection({{ last: {{ connectivity: {{}} }} }});
         const alerts = Array.from({{ length: 12 }}, (_, n) => ({{ at: n, what: 'Bluetooth: sent to AA:BB' }}));
         const device = deviceDetails({{ bluetooth_alerts: alerts }}, {{ address: 'AA:BB', name: evil }});
         const bare = deviceDetails({{}}, {{}});
         bluetoothAlertTable(alerts, 'all');
         console.log(JSON.stringify([text(net), text(none), text(device).includes(evil), text(bare).length > 0, ids]));",
        function_source("factList"),
        function_source("networkSection"),
        function_source("deviceDetails"),
        function_source("bluetoothAlertTable"),
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let seen: (String, String, bool, bool, Vec<String>) =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    assert!(seen.0.contains("<img src=x onerror=alert(1)>"), "{seen:?}");
    assert!(seen.0.contains("0%"), "a zero signal is shown: {seen:?}");
    assert!(seen.1.contains("offline / no network"), "{seen:?}");
    assert!(seen.2 && seen.3, "{seen:?}");
    assert_eq!(seen.4, ["bt:device:AA:BB", "bt:all"]);
}

#[test]
fn the_devices_tab_shows_text_inventory_receipts_and_history() {
    let script = format!(
        r"
        const ui = {{ flags: new Set() }};
        const render = () => {{}};
        const text = n => (n.text ?? '') + (n.children || []).map(text).join('|');
        const el = (tag, cls, t) => ({{ tag, text: t, children: [],
          addEventListener() {{}},
          appendChild(c) {{ this.children.push(c); return c; }} }});
        const proofTable = (head, rows) => el('table', '', head.join('|') + '|' + JSON.stringify(rows));
        const plainProofTable = proofTable;
        const moreRows = table => table;
        const active = {{ stick_id: 'stick-a' }};
        const evil = '<img src=x onerror=alert(1)>';
        const device = {{ name: evil, bus: 'usb', class: 'hid', serial_sha256: 'a'.repeat(64), allowed: false, blocked: true }};
        const hub = {{ name: 'Root Hub', bus: 'usb', class: 'hub', vendor_product: '1d6b:0002', allowed: true, blocked: false }};
        const disk = {{ name: 'NVMe SSD', bus: 'nvme', class: 'disk', allowed: true, blocked: false }};
        const data = {{
          latest: {{ devices: [device, hub, disk], trigger: 'change', received_at: '2026-11-12T10:00:15Z', policy_in_force: true }},
          history: [{{ received_at: '2026-11-12T10:00:19Z', trigger: 'change', changes: [{{ before: device, after: null }}] }}],
          grouped: {{
            attention: [{{ label: evil, group: 'attention', note: 'Disallowed by policy.', mismatch: false, allowed: false, blocked: true, entries: [device] }}],
            plugged_in: [],
            built_in: [{{ label: 'Internal disk: NVMe SSD', group: 'built_in', mismatch: false, allowed: true, blocked: false, entries: [disk] }}],
            technical: [{{ label: 'USB hub: Root Hub', group: 'technical', mismatch: false, allowed: true, blocked: false, entries: [hub] }}],
          }},
          grouped_history: [
            {{ received_at: '2026-11-12T10:00:19Z', trigger: 'change', action: 'removed', label: evil, group: 'plugged_in', mismatch: false, before: device }},
            {{ received_at: '2026-11-12T10:00:00Z', trigger: 'boot', action: 'added', label: 'USB hub: Root Hub', group: 'technical', mismatch: false, after: hub }},
            {{ received_at: '2026-11-12T10:00:00Z', trigger: 'boot', action: 'added', label: 'Camera: Built-in Webcam', group: 'built_in', mismatch: false, after: disk }},
          ],
        }};
        const status = {{ state: 'current', flags: [] }};
        {}
        {}
        {}
        {}
        {}
        const collapsed = text(showDevices(active, status, data));
        ui.flags.add('devices-all:stick-a');
        const expanded = text(showDevices(active, status, data));
        console.log(JSON.stringify([
          collapsed, expanded, text(showDevices(active, {{ state: 'unavailable', flags: [] }}, null))
        ]));
        ",
        function_source("deviceState"),
        function_source("deviceName"),
        function_source("deviceItem"),
        function_source("deviceChangeRow"),
        function_source("showDevices")
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown: Vec<String> = serde_json::from_slice(&output.stdout).expect("text");
    let hash = "a".repeat(64);
    for expected in [
        "<img src=x onerror=alert(1)>",
        &hash,
        "Devices from boot to now",
        "Needs attention",
        "Built in (1)",
        "Show everything",
        "Removed",
        "Blocked",
        "received",
        "Protection",
    ] {
        assert!(
            shown[0].contains(expected),
            "missing {expected} in {}",
            shown[0]
        );
    }
    assert!(
        !shown[0].contains("Root Hub") && !shown[0].contains("Built-in Webcam"),
        "technical and built-in history must stay hidden until Show everything is enabled: {}",
        shown[0]
    );
    assert!(
        shown[1].contains("Root Hub")
            && shown[1].contains("Technical (1)")
            && shown[1].contains("Built-in Webcam"),
        "technical device must appear when Show everything is enabled: {}",
        shown[1]
    );
    assert!(shown[2].contains("unavailable"));
}

#[test]
fn the_devices_tab_refreshes_on_a_new_sequence_and_ignores_a_stale_response() {
    let script = format!(
        r"
        const org = 'org', myEmail = 'viewer@example.org', navGen = 1, REFRESH_MS = 5000;
        let deviceDetailsCache = null;
        const fetches = [];
        const fetch = () => new Promise(resolve => fetches.push(resolve));
        const el = (tag, cls, text) => ({{ text }}), skeleton = () => ({{}});
        const showDevices = (stick, status, data) => ({{ data, appendChild() {{}} }});
        const render = () => {{}};
        {}
        const stick = (seq) => ({{ stick_id: 'a', last: {{ boot_id: 'boot' }},
          device_status: {{ state: 'current', reports: 1, latest_seq: seq, flags: [] }} }});
        const answer = (seq) => ({{ ok: true, json: async () => seq }});
        (async () => {{
          devicesPanel(stick(1));
          devicesPanel(stick(1));
          devicesPanel(stick(2));
          fetches[1](answer(2));
          await new Promise(setImmediate);
          const fresh = devicesPanel(stick(2)).data;
          fetches[0](answer(1));
          await new Promise(setImmediate);
          console.log(JSON.stringify([fetches.length, fresh, devicesPanel(stick(2)).data]));
        }})();
        ",
        function_source("devicesPanel")
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Vec<i32>>(&output.stdout).expect("data"),
        [2, 2, 2]
    );
}

fn run_devices_script(script: &str) -> Option<std::process::Output> {
    match Command::new("node")
        .args(["-e", &with_texts(script)])
        .output()
    {
        Ok(output) => Some(output),
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            None
        }
    }
}

#[test]
fn waiting_states_are_skeletons_not_loading_text() {
    for (name, text) in [
        ("app.js", PAGE),
        ("index.html", include_str!("../../src/page/index.html")),
    ] {
        for old in ["\"Loading…\"", "\"Loading sticks…\"", "Loading&hellip;"] {
            assert!(!text.contains(old), "{name} still shows {old}");
        }
    }
    assert!(PAGE.contains("function skeleton("));
}

// The warning bar of a contest counts what needs a look, and says nothing when all is well.
#[test]
fn the_contest_warning_bar_names_what_needs_a_look_and_is_empty_when_all_is_well() {
    let source = function_source("contestNeeds");
    let script = format!(
        r#"{source}
        const isInactive = s => !!s.archived_at;
        const isOffline = s => !s.online && !!s.last && !isInactive(s);
        const needsLook = s => !isInactive(s) && s.warnings.length > 0;
        const ok = {{ online: true, last: {{}}, warnings: [] }};
        const members = [
          ok,
          {{ online: false, last: {{}}, warnings: [] }},
          {{ online: true, last: {{}}, warnings: ["Disk 91% full"] }},
          {{ online: true, last: {{}}, warnings: [], firewall: {{ state: "pending" }} }},
          {{ online: false, last: {{}}, warnings: [], archived_at: "2026-12-08" }},
        ];
        console.log(JSON.stringify([contestNeeds(members, {{ suspect: 3 }}), contestNeeds([ok], {{ suspect: 0 }}), contestNeeds([ok], null)]));
        "#
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let said: serde_json::Value = serde_json::from_slice(&output.stdout).expect("needs");
    assert_eq!(
        said,
        serde_json::json!([
            [
                "1 stick offline",
                "1 stick with a warning",
                "1 stick waiting for its firewall",
                "3 suspect submissions"
            ],
            [],
            []
        ])
    );
}

/// What the setup guide saves for a new profile must be what a stick reads: the Keeper settings of ck-protocol,
/// under an id the Hub accepts (1 to 64 of A-Za-z0-9_-).
#[test]
fn a_new_profile_has_a_valid_id_and_settings_a_stick_reads() {
    let script = format!(
        "const crypto = require('node:crypto').webcrypto;\n{}\n{}\n{}\n{}\n{}\n{}\n\
         const p = blankProfile();\n\
         p.settings.identity_required = 'name';\n\
         console.log(JSON.stringify([newProfileId(), newProfileId(), p.id, p.settings]));",
        line_source("const newProfileId"),
        line_source("const DEFAULT_PROFILE_SITES"),
        line_source("const DOCS_ROOT"),
        block_source("const LANGUAGES"),
        function_source("languageMarks"),
        function_source("blankProfile"),
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(output.status.success(), "{output:?}");
    let (first, second, own, settings): (String, String, String, serde_json::Value) =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    for id in [&first, &second, &own] {
        assert!(
            (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "{id}"
        );
    }
    assert_ne!(first, second);
    let read: ck_protocol::Settings =
        serde_json::from_value(settings.clone()).expect("a stick reads the settings");
    assert_eq!(read.recording.mode, ck_protocol::RecordingMode::Low);
    assert_eq!(read.identity_required, ck_protocol::IdentityRequired::Name);
    // The contest, team and site come from the contest and the stick: the profile starts without them, and with
    // the sites a new Forge profile has.
    assert_eq!(
        read.network.allowed_domains,
        [".codeforces.com", ".cppreference.com"]
    );
    // C++ is selected: its offline pages, where the stick unpacks them (/opt/ck-docs/<package>/), are the bookmarks.
    let urls: Vec<&str> = read
        .branding
        .bookmarks
        .iter()
        .map(|b| b.url.as_str())
        .collect();
    assert_eq!(
        urls,
        [
            "file:///opt/ck-docs/cppreference/en/cpp.html",
            "file:///opt/ck-docs/start-here/index.html",
            "file:///opt/ck-docs/cpp-guide/index.html",
            "file:///opt/ck-docs/look-things-up/index.html"
        ]
    );
    for key in ["contest", "team", "site"] {
        assert!(settings.get(key).is_none(), "{key} is in a new profile");
    }
    // Nothing the stick does not know: a key it ignores would be one the guide invented.
    let known = serde_json::to_value(&read).expect("settings");
    for key in settings.as_object().expect("object").keys() {
        assert!(known.get(key).is_some(), "{key} is not a Keeper setting");
    }
}

/// An older profile still holds contest, team and site: it loads, and saving it drops them and keeps the rest.
#[test]
fn saving_an_older_profile_drops_its_contest_team_and_site() {
    let script = format!(
        "{}\nconst s = {{ contest: {{ name: 'RCPC', platform: 'kilonova' }}, team: 'A', site: 'Lab', allowed_domains: ['x.org'], recording: {{ mode: 'low' }} }};\n\
         console.log(JSON.stringify(withoutContestKeys(s)));",
        function_source("withoutContestKeys"),
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(output.status.success(), "{output:?}");
    let kept: serde_json::Value = serde_json::from_slice(&output.stdout).expect("settings");
    assert_eq!(
        kept,
        serde_json::json!({ "allowed_domains": ["x.org"], "recording": { "mode": "low" } })
    );
}

#[test]
fn the_setup_guide_and_the_messages_panel_are_in_the_page() {
    let html = include_str!("../../src/page/index.html");
    for id in ["help-dialog", "mp-dialog", "act-messages", "profile-new"] {
        assert!(html.contains(&format!("id=\"{id}\"")), "{id}");
    }
}

/// The battery gauge: only for an online stick that reports one; its tint says the state (charging green, under
/// 20% red, under 40% amber) and screen readers hear the level in words.
#[test]
fn the_battery_gauge_is_tinted_by_level_and_read_out_in_words() {
    let script = format!(
        "const el = (tag, className, text) => ({{ className: className || '', text, attrs: {{}}, style: {{}}, children: [],\
           setAttribute(k, v) {{ this.attrs[k] = v; }}, appendChild(c) {{ this.children.push(c); return c; }},\
           append(...c) {{ this.children.push(...c); }} }});\n{}\n\
         const show = (online, battery) => batteryPill({{ online, last: {{ battery }} }}).map((p) =>\
           [p.className, p.attrs['aria-label'], p.children[0].children[0].style.width, p.children.length]);\n\
         console.log(JSON.stringify([show(false, {{ percent: 50, charging: false }}), show(true, undefined),\
           show(true, {{ percent: 73, charging: true }}), show(true, {{ percent: 39, charging: false }}),\
           show(true, {{ percent: 19, charging: false }}), show(true, {{ percent: 19, charging: true }}),\
           show(true, {{ percent: 40, charging: false }})]));",
        function_source("batteryPill")
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let seen: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    assert_eq!(
        seen,
        serde_json::json!([
            [],
            [],
            [["pill batt on", "Battery 73%, charging", "73%", 3]],
            [["pill batt warn", "Battery 39%", "39%", 2]],
            [["pill batt off", "Battery 19%", "19%", 2]],
            [["pill batt on", "Battery 19%, charging", "19%", 3]],
            [["pill batt new", "Battery 40%", "40%", 2]],
        ])
    );
}

// The contest list says when a contest runs on one line: the end's day only when it is not the start's day.
#[test]
fn a_contest_window_names_the_end_day_only_when_it_differs() {
    let script = format!(
        r#"{}
        {}
        {}
        const time = (iso) => new Date(iso).toLocaleString(CK_LOCALE, {{ hour: "2-digit", minute: "2-digit" }});
        const day = (iso) => new Date(iso).toLocaleString(CK_LOCALE, DAY_FORMAT);
        const same = windowRange("2026-12-20T16:00:00Z", "2026-12-20T20:00:00Z");
        const night = windowRange("2026-12-20T22:00:00Z", "2026-12-21T01:30:00Z");
        console.log(JSON.stringify([
          same[0] === day("2026-12-20T16:00:00Z"), same[1] === time("2026-12-20T20:00:00Z"), same[2],
          night[1] === day("2026-12-21T01:30:00Z"), night[2]]));"#,
        line_source("const DAY_FORMAT"),
        function_source("lasting"),
        function_source("windowRange")
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .env("TZ", "UTC")
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let said: serde_json::Value = serde_json::from_slice(&output.stdout).expect("a JSON list");
    assert_eq!(
        said,
        serde_json::json!([true, true, "4 h", true, "3 h 30 min"])
    );
}

/// A stopped recorder reports `waiting` (the service is down, the mode is not off), so Start must be offered
/// then; only a running recorder hides Start, only a mode of off hides Stop.
#[test]
fn start_recording_is_offered_unless_the_stick_records() {
    let script = format!(
        "{}\nconsole.log(JSON.stringify(['off', 'waiting', 'low disk', 'recording'].map((recorder) => recordingToggleHidden({{ last: {{ recorder }} }}))));",
        line_source("const recordingToggleHidden"),
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(output.status.success(), "{output:?}");
    let hidden: serde_json::Value = serde_json::from_slice(&output.stdout).expect("hidden");
    assert_eq!(
        hidden,
        serde_json::json!(["stop_recording", null, "start_recording", "start_recording"])
    );
}

/// The search box finds sticks by hostname, judge handle and network, contests by round id, profiles and
/// people; it ignores case and accents, needs every word, and a group with many hits does not hide the others.
#[test]
fn the_search_box_finds_every_kind_of_thing_from_any_page() {
    let script = format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n\
         const sticks = Array.from({{ length: 10 }}, (_, n) => ({{ stick_id: 's' + n, team: 'Echipa Ă ' + n, contest: 'Iași' }}));\n\
         sticks.push({{ stick_id: 'x1', team: 'Solo', contest: 'Iași', last: {{ hostname: 'pc-lab3' }}, accounts: [{{ judge: 'codeforces', handle: 'tourist' }}], readiness: {{ network: 'Sala-5G' }} }});\n\
         const data = {{ sticks, contests: [{{ name: 'Echipa Cup', rounds: [{{ judge: 'vjudge', round_id: '778899' }}] }}],\n\
           profiles: [{{ id: 'p1', name: 'Finala' }}], people: {{ members: [{{ email: 'ana@x.ro' }}], invitations: [{{ email: 'bob@x.ro' }}] }} }};\n\
         const find = (q) => searchIndex(data, q).map((r) => t(r.group) + ':' + r.text);\n\
         console.log(JSON.stringify([find('PC-LAB3'), find('tourist'), find('sala-5g'), find('778899'), find('iasi lab3'), find('finala'), find('bob'), find('  '),\n\
           find('echipa a').filter((r) => r.startsWith('Sticks')).length, find('echipa a').includes('Contests:Echipa Cup')]));",
        line_source("const fold"),
        line_source("const teamName"),
        line_source("const withPerson"),
        line_source("const machineOf"),
        line_source("const FIND_GROUP_MAX"),
        function_source("textHas"),
        function_source("stickText"),
        function_source("searchIndex"),
    );
    let output = match Command::new("node")
        .args(["-e", &with_texts(&script)])
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            assert!(
                std::env::var_os("CK_NODE_REQUIRED").is_none(),
                "node is required: {error}"
            );
            eprintln!("skipped: node is not installed ({error}); set CK_NODE_REQUIRED to fail");
            return;
        }
    };
    assert!(output.status.success(), "{output:?}");
    let found: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the script prints a JSON list");
    assert_eq!(
        found,
        serde_json::json!([
            ["Sticks:Solo"],
            ["Sticks:Solo"],
            ["Sticks:Solo"],
            ["Contests:Echipa Cup"],
            ["Sticks:Solo"],
            ["Profiles:Finala"],
            ["People:bob@x.ro"],
            [],
            5,
            true,
        ])
    );
}

// A whole Actions row picks its stick, but a click on a control inside it, or the end of a text drag, does not;
// Shift+click picks the run of shown rows from the last clicked one, to the clicked row's new state.
#[test]
fn a_row_click_picks_its_stick_and_shift_click_picks_a_range() {
    let script = format!(
        "{}\n{}\n\
         const node = (control) => ({{ closest: () => control }});\n\
         const box = {{}};\n\
         const order = ['a', 'b', 'c', 'd'];\n\
         console.log(JSON.stringify([\
           rowClickPicks(node(null), box, false), rowClickPicks(node(box), box, false),\
           rowClickPicks(node({{}}), box, false), rowClickPicks(node(null), box, true),\
           rangePick(order, 'd', 'b', new Set(), true), rangePick(order, 'a', 'c', new Set(['a', 'b', 'c']), true),\
           rangePick(order, 'a', 'c', new Set(), false), rangePick(order, 'x', 'c', new Set(), true)]));",
        function_source("rowClickPicks"),
        function_source("rangePick")
    );
    let Some(output) = run_devices_script(&script) else {
        return;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        r#"[true,true,false,false,[["b","c","d"],true],[["a","b","c"],false],[["c"],true],[["c"],true]]"#
    );
}
