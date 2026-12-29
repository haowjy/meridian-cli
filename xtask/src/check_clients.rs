//! `crates/meridian-engine/clients/`: what Meridian's plugins inside other CLIs do, in a stand-in for one. What `chat.ts` does
//! there, `shim/chat.rs` in `meridian` has to do as well: with the cases in `cases.json`, and with as many that are made up.

use std::path::Path;
use std::process::Command;

const DIRECTORY: &str = "crates/meridian-engine/clients";
const MADE_UP: &str = "2000";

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
    Ok(done.status.success() && does_the_same(root)?)
}

fn does_the_same(root: &Path) -> Result<bool, String> {
    let made = Command::new("node")
        .args(["--experimental-strip-types", "--no-warnings"])
        .arg(root.join(DIRECTORY).join("cases.ts"))
        .arg(MADE_UP)
        .output()
        .map_err(|error| format!("can't run Node: {error}"))?;
    if !made.status.success() {
        eprint!("{}", String::from_utf8_lossy(&made.stderr));
        return Ok(false);
    }
    let file = root.join("target").join("chat-cases.json");
    std::fs::write(&file, made.stdout)
        .map_err(|error| format!("can't write {}: {error}", file.display()))?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let done = Command::new(cargo)
        .args(["test", "--quiet", "-p", "meridian", "--test", "chat_rules"])
        .env("MERIDIAN_CHAT_CASES", &file)
        .current_dir(root)
        .output()
        .map_err(|error| format!("can't run cargo: {error}"))?;
    if done.status.success() {
        println!("check-clients: both clients do the same in {MADE_UP} cases that were made up");
    } else {
        print!("{}", String::from_utf8_lossy(&done.stdout));
        eprint!("{}", String::from_utf8_lossy(&done.stderr));
    }
    Ok(done.status.success())
}
