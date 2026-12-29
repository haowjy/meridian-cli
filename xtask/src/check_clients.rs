//! `crates/meridian-engine/clients/`: what Meridian's plugins inside other CLIs do, in a stand-in for one.

use std::path::Path;
use std::process::Command;

const DIRECTORY: &str = "crates/meridian-engine/clients";

pub fn run(root: &Path) -> Result<bool, String> {
    let tests = std::fs::read_dir(root.join(DIRECTORY));
    let tests = tests.map_err(|error| format!("can't read {DIRECTORY}: {error}"))?;
    let tests = tests.flatten().map(|it| it.path());
    let tests: Vec<_> = tests
        .filter(|it| it.to_string_lossy().ends_with(".test.ts"))
        .collect();
    let mut node = Command::new("node");
    // Newer than 22.18 it runs TypeScript without being told to.
    node.args(["--experimental-strip-types", "--no-warnings", "--test"])
        .args(&tests);
    let done = node.output();
    let done =
        done.map_err(|error| format!("can't run Node, which has to be 22 or newer: {error}"))?;
    if !done.status.success() {
        print!("{}", String::from_utf8_lossy(&done.stdout));
        eprint!("{}", String::from_utf8_lossy(&done.stderr));
    } else {
        println!("check-clients: {} file(s) of tests pass", tests.len());
    }
    Ok(done.status.success())
}
