//! Parts of the page script that run in the browser are run here with Node, on the lines taken out of it:
//! the cell formatter of the CSV export and the table of a stick's submissions.

use std::process::Command;

const PAGE: &str = include_str!("../../src/page/app.js");

fn cell_text_source() -> &'static str {
    PAGE.lines()
        .find(|line| line.trim_start().starts_with("const cellText"))
        .expect("the export defines cellText")
        .trim()
}

#[test]
fn a_cell_that_would_run_as_a_formula_gets_a_leading_apostrophe() {
    let script = format!(
        "{}\nconsole.log(JSON.stringify([\
         cellText('=HYPERLINK(\"x\")'), cellText('+1'), cellText('-1'), cellText('@sum'),\
         cellText('\\tx'), cellText('\\rx'), cellText('Team A'), cellText('say \"hi\"'), cellText(7), cellText(null)]));",
        cell_text_source()
    );
    let output = match Command::new("node").args(["-e", &script]).output() {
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
            "\"Team A\"",
            "\"say \"\"hi\"\"\"",
            "\"7\"",
            "\"\"",
        ]
    );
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
    let output = match Command::new("node").args(["-e", &script]).output() {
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
    let output = match Command::new("node").args(["-e", &script]).output() {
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
    let output = match Command::new("node").args(["-e", &script]).output() {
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
