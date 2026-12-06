//! The CSV export of the dashboard runs in the browser, so its cell formatter is run here with
//! Node on the line taken out of the page script.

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
