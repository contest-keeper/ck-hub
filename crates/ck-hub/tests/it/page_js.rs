//! The page script's own tests, in `tests/js`, run with `node --test`.

use std::process::Command;

#[test]
fn the_page_script_tests_pass() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js");
    // Named one by one: how `node --test` reads a directory argument differs between Node versions.
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("tests/js is there")
        .map(|entry| entry.expect("tests/js is readable").path())
        .filter(|path| path.to_string_lossy().ends_with(".test.mjs"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "tests/js has tests");
    let output = match Command::new("node").arg("--test").args(&files).output() {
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
