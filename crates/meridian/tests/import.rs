//! `import` beside a Python Meridian that goes on, and a daemon that is killed in the middle of it. The sessions are made up.

#[allow(dead_code, reason = "this test needs little of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use home::{Home, LIMIT, alive, kill_all};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

const PROJECT: &str = "old-hill";
/// More than the import hands over at once, twice.
const MANY: usize = 300;

/// A spawn as Python Meridian recorded it, after this many launches, of which the last has this report.
fn record(python: &Path, id: &str, launch: u32, report: &str) {
    let spawn = python
        .join("projects")
        .join(PROJECT)
        .join("spawns")
        .join(id);
    let state = |launch: u32, status: &str| {
        let at = format!("2026-12-2{launch}T10:00:00Z");
        json!({"v": 5, "id": id, "kind": "child", "harness": "claude", "agent": "helper", "status": status,
            "started_at": at, "launch": {"n": launch},
            "terminal": {"exit_code": 0, "finished_at": at, "published_at": at, "origin": "runner"}})
    };
    for earlier in 1..launch {
        let own = spawn.join("launches").join(earlier.to_string());
        let row = state(earlier, "succeeded").to_string();
        fs::write(own.join("launch.json"), row).unwrap();
    }
    let own = spawn.join("launches").join(launch.to_string());
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("report.md"), report).unwrap();
    fs::write(
        spawn.join("state.json"),
        state(launch, "succeeded").to_string(),
    )
    .unwrap();
}

fn import(home: &Home, python: &Path) -> Value {
    let python = python.to_str().unwrap();
    let report = home.run(&["import", "--python-home", python, "--json"]);
    serde_json::from_str(&report).unwrap()
}

fn threads(home: &Home) -> PathBuf {
    home.state().join("projects").join(PROJECT).join("threads")
}

/// Every file below this directory, with what is in it.
fn contents(directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    let mut left = vec![directory.to_owned()];
    while let Some(next) = left.pop() {
        for entry in fs::read_dir(next).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                left.push(path);
            } else {
                let name = path.strip_prefix(directory).unwrap().to_owned();
                all.insert(name, fs::read(path).unwrap());
            }
        }
    }
    all
}

/// Each `p<n>` whose journal satisfies this.
fn count(home: &Home, is_done: impl Fn(&str) -> bool) -> usize {
    let journals = (1..=MANY).map(|it| threads(home).join(format!("p{it}")).join("journal.jsonl"));
    let texts = journals.filter_map(|it| fs::read_to_string(it).ok());
    texts.filter(|it| is_done(it)).count()
}

/// Kill the daemon once so many journals are in place, and the client before it, which would start another.
fn kill_at(home: &Home, python: &Path, at: usize, is_done: &dyn Fn(&str) -> bool) {
    home.run(&["live"]);
    let daemon = home.daemon();
    let mut import = home.command(&["import", "--python-home", python.to_str().unwrap()]);
    let quiet = import.stdout(Stdio::null()).stderr(Stdio::null());
    let mut import = quiet.spawn().unwrap();
    let start = Instant::now();
    while count(home, is_done) < at {
        assert!(start.elapsed() < LIMIT, "the import stands still");
    }
    import.kill().unwrap();
    import.wait().unwrap();
    kill_all(&[daemon]);
    while alive(daemon) {
        assert!(start.elapsed() < LIMIT, "the daemon {daemon} won't end");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn an_import_that_is_killed_leaves_whole_sessions_and_the_next_one_finishes_it() {
    let (home, undisturbed) = (Home::new(), Home::new());
    let python = tempfile::tempdir().unwrap();
    let mut in_the_middle = 0;
    // First they are new, and then each has changed.
    for launch in 1..=2 {
        for it in 1..=MANY {
            let report = format!("Report {launch} of p{it}");
            record(python.path(), &format!("p{it}"), launch, &report);
        }
        let last = format!("python.{launch}");
        let is_done = |journal: &str| journal.contains(&last);
        for at in [1, MANY / 3, MANY * 2 / 3] {
            kill_at(&home, python.path(), at, &is_done);
            let done = count(&home, is_done);
            in_the_middle += usize::from(done < MANY);
            let there = count(&home, |_| true);
            let list = home.run(&[
                "spawn", "list", "--global", "--view", "all", "--limit", "999", "--json",
            ]);
            let list: Value = serde_json::from_str(&list).unwrap();
            let list = list["spawns"].as_array().unwrap();
            assert_eq!(list.len(), there);
            assert!(list.iter().all(|it| it["status"] == "ok"), "{list:?}");
            for it in (1..=MANY).step_by(MANY / 10) {
                let handle = format!("p{it}");
                if let Ok(journal) =
                    fs::read_to_string(threads(&home).join(&handle).join("journal.jsonl"))
                {
                    let now = if is_done(&journal) {
                        launch
                    } else {
                        launch - 1
                    };
                    assert_eq!(
                        home.show(&handle).report,
                        format!("Report {now} of {handle}")
                    );
                }
            }
        }
        import(&home, python.path());
        import(&undisturbed, python.path());
        assert!(contents(&threads(&home)) == contents(&threads(&undisturbed)));
        assert_eq!(import(&home, python.path())["unchanged"], MANY);
    }
    println!("{in_the_middle} of 6 kills came in the middle");
    assert!(
        in_the_middle >= 3,
        "only {in_the_middle} kills came in time"
    );
    // Cancelling each at the end would take long.
    for home in [&home, &undisturbed] {
        home.kill_daemon();
        fs::remove_dir_all(home.state()).unwrap();
    }
}

#[test]
fn another_import_brings_what_changed_and_keeps_what_went_on_here() {
    let home = Home::new();
    let python = tempfile::tempdir().unwrap();
    for id in ["p1", "p2", "p3", "p5"] {
        record(python.path(), id, 1, &format!("First of {id}"));
    }
    // The same words in each of its launches.
    for launch in 2..=3 {
        record(python.path(), "p1", launch, "First of p1");
    }
    import(&home, python.path());
    home.kill_daemon();
    let journal = threads(&home).join("p2").join("journal.jsonl");
    let mut went_on = fs::read_to_string(&journal).unwrap();
    went_on += "{\"ts_ms\": 1798800000000, \"facts\": [{\"type\": \"from.a.later.build\"}]}\n";
    fs::write(&journal, &went_on).unwrap();
    home.delete_index();
    // As a daemon leaves it that is killed while it publishes p5 once more.
    let superseded = threads(&home).join("p5").join("answers/of-before.md");
    fs::write(&superseded, "Before").unwrap();

    record(python.path(), "p1", 4, "Second of p1");
    record(python.path(), "p2", 2, "Second of p2");
    record(python.path(), "p4", 1, "First of p4");
    let before = contents(python.path());
    let report = import(&home, python.path());
    for (name, count) in [
        ("new", 1),
        ("updated", 2),
        ("unchanged", 1),
        ("continued_here", 1),
    ] {
        assert_eq!(report[name], count, "{name} in {report}");
    }
    for (handle, words) in [
        ("p1", "Second of p1"),
        ("p2", "First of p2"),
        ("p3", "First of p3"),
        ("p4", "First of p4"),
    ] {
        assert_eq!(home.show(handle).report, words);
    }
    assert!(!superseded.exists());
    assert_eq!(home.show("p5").report, "First of p5");
    assert_eq!(fs::read_to_string(&journal).unwrap(), went_on);
    assert!(contents(python.path()) == before);
}
