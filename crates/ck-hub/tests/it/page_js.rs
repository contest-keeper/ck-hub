//! The page script's own tests, in `tests/js`, run with `node --test`.

use std::process::Command;

#[test]
fn the_page_script_tests_pass() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js");
    let output = match Command::new("node").args(["--test", dir]).output() {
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
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
