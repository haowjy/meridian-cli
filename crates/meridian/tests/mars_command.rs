//! `meridian-next mars`, with a stand-in for Mars that says what it was given.

#[allow(dead_code, reason = "these tests need little of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use home::{Home, text};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

fn with_mars() -> Home {
    let home = Home::new();
    home.define_agent(home.work.path(), "");
    home
}

#[test]
fn mars_gets_the_words_and_the_input_and_says_how_it_ends() {
    let home = with_mars();
    let words = ["sync", "-h", "--json", "--never-heard-of", "--", "a b"].map(OsString::from);
    #[cfg(unix)]
    let words = {
        let not_utf8 = std::os::unix::ffi::OsStringExt::from_vec(vec![b'x', 0xff]);
        [&words[..], &[not_utf8]].concat()
    };
    let mut command = home.command(&["mars"]);
    command.args(&words).stdin(Stdio::piped());
    let mut mars = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = mars.id();
    mars.stdin.take().unwrap().write_all(b"typed").unwrap();
    let output = mars.wait_with_output().unwrap();
    let words: Vec<_> = words.iter().map(|it| format!("{it:?}")).collect();
    let said = format!("[{}] typed managed=1", words.join(" "));
    assert_eq!(text(&output.stdout), said);
    assert_eq!(output.status.code(), Some(7));
    if cfg!(unix) {
        // In the same process, so a signal reaches it and comes back.
        assert_eq!(text(&output.stderr), format!("mars's pid {pid}"));
    }
    assert!(!home.root.path().join("run").exists(), "it asks no daemon");
}

/// Claude takes 2 from a hook as "block".
#[test]
fn without_mars_it_says_what_to_do_and_blocks_nothing() {
    let home = Home::new();
    let mut command = home.command(&["mars", "sync"]);
    let output = command.env("PATH", home.work.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(127));
    assert!(text(&output.stderr).contains("Install it with"));
}

#[test]
fn an_agent_outside_of_any_project_acts_on_that_of_its_session() {
    let home = with_mars();
    let work = home.work.path().canonicalize().unwrap();
    let work = meridian_engine::plain_path(&work);
    let around = tempfile::tempdir().unwrap();
    let around = meridian_engine::plain_path(&around.path().canonicalize().unwrap());
    let [other, none] = ["other", "none"].map(|it| around.join(it));
    for directory in [&other, &none] {
        std::fs::create_dir(directory).unwrap();
    }
    std::fs::write(other.join("mars.toml"), "").unwrap();
    let change = if cfg!(windows) { "cd /d" } else { "cd" };
    let in_place = |place: &Path, words: &str| {
        let line = format!("{change} {} && meridian mars {words}", place.display());
        home.report("one", &["--run-shell", &line])
    };
    let took_the_sessions = |said: &str| {
        let project = format!("{:?}", work.as_os_str());
        let noted = said.contains("note: using the session's project");
        assert_eq!(noted, said.contains("\"--root\""), "{said}");
        assert_eq!(noted, said.contains(&project), "{said}");
        noted
    };
    assert!(took_the_sessions(&in_place(&none, "sync")));
    for (place, words) in [
        (&work, "sync"),
        (&other, "sync"),
        (&none, "sync --user"),
        (&none, "hook run"),
    ] {
        let said = in_place(place, words);
        assert!(said.contains("managed=1"), "{said}");
        assert!(!took_the_sessions(&said));
    }
}

/// That tool runs outside of the agent's sandbox.
#[test]
fn an_agents_tool_has_no_mars() {
    let home = with_mars();
    let said = home.report("one", &["--meridian-tool", "[\"mars\", \"sync\"]"]);
    assert!(said.contains("unknown command"), "{said}");
}
