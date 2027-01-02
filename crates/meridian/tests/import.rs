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
    for id in ["p1", "p2", "p3"] {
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

    record(python.path(), "p1", 4, "Second of p1");
    record(python.path(), "p2", 2, "Second of p2");
    record(python.path(), "p4", 1, "First of p4");
    let before = contents(python.path());
    let report = import(&home, python.path());
    for (name, count) in [
        ("new", 1),
        ("updated", 1),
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
    assert_eq!(fs::read_to_string(&journal).unwrap(), went_on);
    assert!(contents(python.path()) == before);
}

/// Write a minimal Claude transcript so the importer treats the conversation as present.
fn claude_transcript(store: &Path, native_id: &str) -> PathBuf {
    let dir = store.join("projects").join("-tmp-work");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{native_id}.jsonl"));
    let line = json!({
        "type": "user",
        "uuid": "u1",
        "timestamp": "2026-12-20T10:00:00Z",
        "message": {"role": "user", "content": "hello"}
    });
    fs::write(&file, format!("{line}\n")).unwrap();
    dir
}

fn append_chat(python: &Path, row: Value) {
    let path = python.join("projects").join(PROJECT).join("sessions.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    text.push_str(&row.to_string());
    text.push('\n');
    fs::write(&path, text).unwrap();
}

#[test]
fn reimport_keeps_history_when_records_shrink() {
    let home = Home::new();
    let python = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let native_dir = claude_transcript(store.path(), "conv-p6");

    // Failed child p6 with surviving transcript and no report.
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c6", "kind": "child", "harness": "claude",
            "harness_session_id": "conv-p6", "native_store": native_dir, "spawn_id": "p6",
            "session_instance_id": "i6", "started_at": "2026-12-20T10:00:00Z"
        }),
    );
    let p6 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p6");
    fs::create_dir_all(&p6).unwrap();
    fs::write(
        p6.join("state.json"),
        json!({
            "v": 5, "id": "p6", "kind": "child", "chat_id": "c6", "session_instance_id": "i6",
            "harness": "claude", "harness_session_id": "conv-p6", "agent": "helper",
            "status": "failed", "started_at": "2026-12-20T10:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 1, "finished_at": "2026-12-20T10:01:00Z", "error": "boom"}
        })
        .to_string(),
    )
    .unwrap();

    // Child p7 with launch 1 report.
    record(python.path(), "p7", 1, "First of p7");

    // Chat c8 whose conversation will change to a newer native session.
    let c8_dir = claude_transcript(store.path(), "conv-c8-first");
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c8", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c8-first", "native_store": c8_dir,
            "session_instance_id": "i8", "started_at": "2026-12-20T10:00:00Z"
        }),
    );

    let first = import(&home, python.path());
    assert_eq!(first["new"], 3, "{first}");
    let p6_show = home.show("p6");
    assert_eq!(format!("{:?}", p6_show.status), "Failed");
    assert_eq!(p6_show.exit_code, Some(1));
    assert_eq!(home.show("p7").report, "First of p7");
    assert_eq!(home.show("c8").native_id.as_deref(), Some("conv-c8-first"));

    // Prune p6's spawn dir, add launch 2 on p7 while deleting launch 1's report,
    // and move c8 to a second native session (which must update, not be kept).
    fs::remove_dir_all(&p6).unwrap();
    record(python.path(), "p7", 2, "Second of p7");
    fs::remove_file(
        python
            .path()
            .join("projects")
            .join(PROJECT)
            .join("spawns/p7/launches/1/report.md"),
    )
    .unwrap();
    claude_transcript(store.path(), "conv-c8-second");
    let sessions_path = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("sessions.jsonl");
    let updated_sessions = fs::read_to_string(&sessions_path)
        .unwrap()
        .replace("conv-c8-first", "conv-c8-second");
    fs::write(&sessions_path, updated_sessions).unwrap();

    let second = import(&home, python.path());
    assert_eq!(second["kept"], 2, "{second}");
    assert_eq!(second["updated"], 1, "{second}");
    let p6_after = home.show("p6");
    assert_eq!(format!("{:?}", p6_after.status), "Failed");
    assert_eq!(p6_after.exit_code, Some(1));
    assert_eq!(home.show("p7").report, "First of p7");
    assert_eq!(home.show("c8").native_id.as_deref(), Some("conv-c8-second"));

    // A second child spawn p9 sharing chat c6 (after p6 was pruned) must become its own thread, never overwriting p6.
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c6", "kind": "child", "harness": "claude",
            "harness_session_id": "conv-p6", "native_store": native_dir, "spawn_id": "p9",
            "session_instance_id": "i9", "started_at": "2026-12-22T10:00:00Z"
        }),
    );
    let p9 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p9");
    fs::create_dir_all(p9.join("launches/1")).unwrap();
    fs::write(p9.join("launches/1/report.md"), "Report of p9").unwrap();
    fs::write(
        p9.join("state.json"),
        json!({
            "v": 5, "id": "p9", "kind": "child", "chat_id": "c6", "session_instance_id": "i9",
            "harness": "claude", "harness_session_id": "conv-p6", "agent": "helper",
            "status": "succeeded", "started_at": "2026-12-22T10:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 0, "finished_at": "2026-12-22T10:01:00Z"}
        })
        .to_string(),
    )
    .unwrap();
    let third = import(&home, python.path());
    assert_eq!(third["new"], 1, "{third}");
    assert_eq!(third["updated"], 0, "{third}");
    assert_eq!(home.show("p9").handle, "p9");
    assert_eq!(home.show("p9").report, "Report of p9");
    let p6_final = home.show("p6");
    assert_eq!(format!("{:?}", p6_final.status), "Failed");
    assert_eq!(p6_final.exit_code, Some(1));

    // A child spawn shared by two chats (observed second conversation) stays two stable threads after pruning.
    let dir_a = claude_transcript(store.path(), "conv-shared-a");
    claude_transcript(store.path(), "conv-shared-b");
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c10", "kind": "child", "harness": "claude",
            "harness_session_id": "conv-shared-a", "native_store": dir_a, "spawn_id": "p10",
            "session_instance_id": "i10a", "started_at": "2026-12-23T10:00:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c11", "kind": "child", "harness": "claude",
            "harness_session_id": "conv-shared-b", "native_store": dir_a, "spawn_id": "p10",
            "session_instance_id": "i10b", "started_at": "2026-12-23T10:05:00Z"
        }),
    );
    let fourth = import(&home, python.path());
    assert_eq!(fourth["new"], 2, "{fourth}");
    assert_eq!(fourth["updated"], 0, "{fourth}");
    let fifth = import(&home, python.path());
    assert_eq!(fifth["new"], 0, "{fifth}");
    assert_eq!(fifth["updated"], 0, "{fifth}");
    let a = home.show("c10");
    let b = home.show("c11");
    assert_ne!(a.handle, b.handle);
    assert_eq!(a.native_id.as_deref(), Some("conv-shared-a"));
    assert_eq!(b.native_id.as_deref(), Some("conv-shared-b"));
}

#[test]
fn shared_conversation_stays_on_each_thread_and_lookup_picks_latest() {
    let home = Home::new();
    let python = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let native_dir = claude_transcript(store.path(), "conv-shared");

    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c1", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-shared", "native_store": native_dir,
            "agent": "older-agent", "session_instance_id": "i1",
            "started_at": "2026-12-20T10:00:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c2", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-shared", "native_store": native_dir,
            "agent": "newer-agent", "session_instance_id": "i2",
            "started_at": "2026-12-21T10:00:00Z"
        }),
    );

    let report = import(&home, python.path());
    assert_eq!(report["new"], 2, "{report}");
    assert_eq!(home.show("c1").native_id.as_deref(), Some("conv-shared"));
    assert_eq!(home.show("c2").native_id.as_deref(), Some("conv-shared"));
    let log = home.run(&["session", "log", "conv-shared", "--json"]);
    let log: Value = serde_json::from_str(&log).unwrap();
    assert_eq!(log["spawn_agent"], "newer-agent", "{log}");

    // Unique CLI conversation ID in project B whose handle collides with project A's old ID:
    // asking `session log` from project A must still open project B's transcript, not A's.
    let dir_a = claude_transcript(store.path(), "conv-proj-a");
    claude_transcript(store.path(), "conv-proj-b");
    let proj_a = tempfile::tempdir().unwrap();
    fs::write(
        proj_a.path().join("meridian.toml"),
        "project.id = \"proj-a\"\n",
    )
    .unwrap();
    let sessions_a = python.path().join("projects/proj-a/sessions.jsonl");
    fs::create_dir_all(sessions_a.parent().unwrap()).unwrap();
    fs::write(
        &sessions_a,
        format!(
            "{}\n",
            json!({
                "v": 1, "event": "start", "chat_id": "c9", "kind": "primary", "harness": "claude",
                "harness_session_id": "conv-proj-a", "native_store": dir_a,
                "agent": "agent-a", "session_instance_id": "ia",
                "started_at": "2026-12-20T10:00:00Z"
            })
        ),
    )
    .unwrap();
    let sessions_b = python.path().join("projects/proj-b/sessions.jsonl");
    fs::create_dir_all(sessions_b.parent().unwrap()).unwrap();
    fs::write(
        &sessions_b,
        format!(
            "{}\n",
            json!({
                "v": 1, "event": "start", "chat_id": "c9", "kind": "primary", "harness": "claude",
                "harness_session_id": "conv-proj-b", "native_store": dir_a,
                "agent": "agent-b", "session_instance_id": "ib",
                "started_at": "2026-12-22T10:00:00Z"
            })
        ),
    )
    .unwrap();
    let second = import(&home, python.path());
    assert_eq!(second["new"], 2, "{second}");
    let out = home
        .command(&["session", "log", "conv-proj-b", "--json"])
        .current_dir(proj_a.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let log_b: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(log_b["spawn_agent"], "agent-b", "{log_b}");
    assert_eq!(log_b["session_id"], "conv-proj-b", "{log_b}");

    // Primary p50 starts in c50, moves to c51, returns to c50 (still running), and spawns child p51.
    // Importing while p50 runs must not give p50 (or p51's parent) to the earlier conversation c51.
    let dir_r = claude_transcript(store.path(), "conv-c50");
    claude_transcript(store.path(), "conv-c51");
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c50", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c50", "native_store": dir_r, "spawn_id": "p50",
            "agent": "lead", "session_instance_id": "i50a", "started_at": "2026-12-23T10:00:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c51", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c51", "native_store": dir_r, "spawn_id": "p50",
            "agent": "lead", "session_instance_id": "i50b", "started_at": "2026-12-23T10:01:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "stop", "chat_id": "c51", "session_instance_id": "i50b",
            "stopped_at": "2026-12-23T10:02:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c50", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c50", "native_store": dir_r, "spawn_id": "p50",
            "agent": "lead", "session_instance_id": "i50c", "started_at": "2026-12-23T10:03:00Z"
        }),
    );
    let lease = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("sessions/c50.lease.json");
    fs::create_dir_all(lease.parent().unwrap()).unwrap();
    fs::write(&lease, json!({"owner_pid": std::process::id()}).to_string()).unwrap();
    let p51 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p51");
    fs::create_dir_all(&p51).unwrap();
    fs::write(
        p51.join("state.json"),
        json!({
            "v": 5, "id": "p51", "kind": "child", "parent_id": "p50", "harness": "claude",
            "agent": "helper", "status": "succeeded", "started_at": "2026-12-23T10:04:00Z",
            "launch": {"n": 1}, "terminal": {"exit_code": 0, "finished_at": "2026-12-23T10:05:00Z"}
        })
        .to_string(),
    )
    .unwrap();

    let during = import(&home, python.path());
    // Python Meridian's PID leases are checked only on Unix (`running_since` returns `None` on Windows).
    if cfg!(unix) {
        assert_eq!(during["new"], 2, "{during}");
    }
    assert_eq!(home.show("p51").parent.as_deref(), Some("c50"));

    fs::remove_file(&lease).unwrap();
    let after = import(&home, python.path());
    if cfg!(unix) {
        assert_eq!(after["new"], 1, "{after}");
    }
    let repeat = import(&home, python.path());
    assert_eq!(repeat["new"], 0, "{repeat}");
    assert_eq!(repeat["updated"], 0, "{repeat}");
    for rebuilt in [false, true] {
        if rebuilt {
            home.kill_daemon();
            home.delete_index();
        }
        assert_eq!(home.show("p50").handle, "c50");
        assert_eq!(home.show("p51").parent.as_deref(), Some("c50"));
    }

    // Primary p60 starts in c60, observes c61, spawns child p61, then both c60 (p62) and c61 (p63)
    // are resumed before the first import: p60's own spawn record still binds p60 (and p61's parent) to c60.
    let dir_r2 = claude_transcript(store.path(), "conv-c60");
    claude_transcript(store.path(), "conv-c61");
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c60", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c60", "native_store": dir_r2, "spawn_id": "p60",
            "agent": "lead", "session_instance_id": "i60a", "started_at": "2026-12-24T10:00:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c61", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c61", "native_store": dir_r2, "spawn_id": "p60",
            "agent": "lead", "session_instance_id": "i60b", "started_at": "2026-12-24T10:01:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c60", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c60", "native_store": dir_r2, "spawn_id": "p62",
            "agent": "lead", "session_instance_id": "i60c", "started_at": "2026-12-24T10:04:00Z"
        }),
    );
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c61", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c61", "native_store": dir_r2, "spawn_id": "p63",
            "agent": "lead", "session_instance_id": "i60d", "started_at": "2026-12-24T10:05:00Z"
        }),
    );
    for (sid, cid, ts) in [
        ("p60", "c60", "2026-12-24T10:00:00Z"),
        ("p62", "c60", "2026-12-24T10:04:00Z"),
        ("p63", "c61", "2026-12-24T10:05:00Z"),
    ] {
        let sp = python
            .path()
            .join("projects")
            .join(PROJECT)
            .join("spawns")
            .join(sid);
        fs::create_dir_all(&sp).unwrap();
        fs::write(
            sp.join("state.json"),
            json!({
                "v": 5, "id": sid, "kind": "primary", "chat_id": cid, "harness": "claude",
                "agent": "lead", "status": "succeeded", "started_at": ts,
                "launch": {"n": 1}, "terminal": {"exit_code": 0, "finished_at": ts}
            })
            .to_string(),
        )
        .unwrap();
    }
    let p61 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p61");
    fs::create_dir_all(&p61).unwrap();
    fs::write(
        p61.join("state.json"),
        json!({
            "v": 5, "id": "p61", "kind": "child", "parent_id": "p60", "harness": "claude",
            "agent": "helper", "status": "succeeded", "started_at": "2026-12-24T10:02:00Z",
            "launch": {"n": 1}, "terminal": {"exit_code": 0, "finished_at": "2026-12-24T10:03:00Z"}
        })
        .to_string(),
    )
    .unwrap();

    let resumed = import(&home, python.path());
    assert_eq!(resumed["new"], 3, "{resumed}");
    for rebuilt in [false, true] {
        if rebuilt {
            home.kill_daemon();
            home.delete_index();
        }
        assert_eq!(home.show("p60").handle, "c60");
        assert_eq!(home.show("p61").parent.as_deref(), Some("c60"));
    }
}

#[test]
fn primary_chat_with_several_spawns_is_one_thread() {
    let home = Home::new();
    let python = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let native_dir = claude_transcript(store.path(), "conv-chat");

    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c1", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-chat", "native_store": native_dir, "spawn_id": "p1",
            "agent": "first-agent", "session_instance_id": "i1",
            "started_at": "2026-12-20T10:00:00Z"
        }),
    );
    let p1 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p1");
    fs::create_dir_all(&p1).unwrap();
    fs::write(
        p1.join("state.json"),
        json!({
            "v": 5, "id": "p1", "kind": "primary", "chat_id": "c1", "harness": "claude",
            "harness_session_id": "conv-chat", "agent": "first-agent", "status": "failed",
            "started_at": "2026-12-20T10:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 1, "finished_at": "2026-12-20T10:05:00Z", "error": "boom"}
        })
        .to_string(),
    )
    .unwrap();

    let first = import(&home, python.path());
    assert_eq!(first["new"], 1, "{first}");
    assert_eq!(home.show("c1").agent.as_deref(), Some("first-agent"));

    // Start a second primary spawn p2 for the same chat c1, leaving p1's record on disk.
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c1", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-chat", "native_store": native_dir, "spawn_id": "p2",
            "agent": "second-agent", "session_instance_id": "i2",
            "started_at": "2026-12-21T10:00:00Z"
        }),
    );
    let p2 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p2");
    fs::create_dir_all(&p2).unwrap();
    fs::write(
        p2.join("state.json"),
        json!({
            "v": 5, "id": "p2", "kind": "primary", "chat_id": "c1", "harness": "claude",
            "harness_session_id": "conv-chat", "agent": "second-agent", "status": "succeeded",
            "started_at": "2026-12-21T10:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 0, "finished_at": "2026-12-21T10:05:00Z"}
        })
        .to_string(),
    )
    .unwrap();

    let second = import(&home, python.path());
    assert_eq!(second["new"], 0, "{second}");
    assert_eq!(second["updated"], 1, "{second}");
    for id in ["c1", "p1", "p2"] {
        let shown = home.show(id);
        assert_eq!(shown.handle, "c1");
        assert_eq!(shown.agent.as_deref(), Some("second-agent"));
        assert_eq!(format!("{:?}", shown.status), "Ok");
    }

    // Pruning p2's directory (leaving failed p1) must keep c1's ok outcome rather than attributing p1's failure.
    fs::remove_dir_all(&p2).unwrap();
    let third = import(&home, python.path());
    assert_eq!(third["kept"], 1, "{third}");
    assert_eq!(third["updated"], 0, "{third}");
    let shown = home.show("c1");
    assert_eq!(format!("{:?}", shown.status), "Ok");
    assert_eq!(shown.agent.as_deref(), Some("second-agent"));

    // Pruned child p3 of chat c3, then c3 continued as primary with p4: p3 keeps its handle and report, c3 resolves to the primary chat (also after an index rebuild).
    let dir_c3 = claude_transcript(store.path(), "conv-c3");
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c3", "kind": "child", "harness": "claude",
            "harness_session_id": "conv-c3", "native_store": dir_c3, "spawn_id": "p3",
            "agent": "child-agent", "session_instance_id": "i3",
            "started_at": "2026-12-22T10:00:00Z"
        }),
    );
    let p3 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p3");
    fs::create_dir_all(p3.join("launches/1")).unwrap();
    fs::write(p3.join("launches/1/report.md"), "Report of p3").unwrap();
    fs::write(
        p3.join("state.json"),
        json!({
            "v": 5, "id": "p3", "kind": "child", "chat_id": "c3", "session_instance_id": "i3",
            "harness": "claude", "harness_session_id": "conv-c3", "agent": "child-agent",
            "status": "succeeded", "started_at": "2026-12-22T10:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 0, "finished_at": "2026-12-22T10:05:00Z"}
        })
        .to_string(),
    )
    .unwrap();
    let fourth = import(&home, python.path());
    assert_eq!(fourth["new"], 1, "{fourth}");
    assert_eq!(home.show("p3").report, "Report of p3");

    fs::remove_dir_all(&p3).unwrap();
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c3", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c3", "native_store": dir_c3, "spawn_id": "p4",
            "agent": "primary-agent", "session_instance_id": "i4",
            "started_at": "2026-12-23T10:00:00Z"
        }),
    );
    let fifth = import(&home, python.path());
    assert_eq!(fifth["new"], 1, "{fifth}");
    for rebuilt in [false, true] {
        if rebuilt {
            home.kill_daemon();
            home.delete_index();
        }
        let p3_show = home.show("p3");
        assert_eq!(p3_show.handle, "p3");
        assert_eq!(p3_show.report, "Report of p3");
        let c3_show = home.show("c3");
        assert_eq!(c3_show.handle, "c3");
        assert_eq!(c3_show.agent.as_deref(), Some("primary-agent"));
    }

    // Pruned child p5 in c5, then primary p6 in c5 pruned with transcript gone:
    // the left-behind primary stays in left-behind.jsonl, outranks p5's alias for c5,
    // and blocks p6 from falling through to another project's p6.
    let dir_c5 = claude_transcript(store.path(), "conv-c5");
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c5", "kind": "child", "harness": "claude",
            "harness_session_id": "conv-c5", "native_store": dir_c5, "spawn_id": "p5",
            "agent": "child5", "session_instance_id": "i5",
            "started_at": "2026-12-24T10:00:00Z"
        }),
    );
    let p5 = python
        .path()
        .join("projects")
        .join(PROJECT)
        .join("spawns/p5");
    fs::create_dir_all(&p5).unwrap();
    fs::write(
        p5.join("state.json"),
        json!({
            "v": 5, "id": "p5", "kind": "child", "chat_id": "c5", "session_instance_id": "i5",
            "harness": "claude", "harness_session_id": "conv-c5", "agent": "child5",
            "status": "succeeded", "started_at": "2026-12-24T10:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 0, "finished_at": "2026-12-24T10:05:00Z"}
        })
        .to_string(),
    )
    .unwrap();
    let other_p6 = python.path().join("projects/other-hill/spawns/p6");
    fs::create_dir_all(&other_p6).unwrap();
    fs::write(
        other_p6.join("state.json"),
        json!({
            "v": 5, "id": "p6", "kind": "child", "harness": "claude", "agent": "other-agent",
            "status": "succeeded", "started_at": "2026-12-24T11:00:00Z", "launch": {"n": 1},
            "terminal": {"exit_code": 0, "finished_at": "2026-12-24T11:05:00Z"}
        })
        .to_string(),
    )
    .unwrap();
    let sixth = import(&home, python.path());
    assert_eq!(sixth["new"], 2, "{sixth}");

    fs::remove_dir_all(&p5).unwrap();
    fs::remove_file(dir_c5.join("conv-c5.jsonl")).unwrap();
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c5", "kind": "primary", "harness": "claude",
            "harness_session_id": "conv-c5", "native_store": dir_c5, "spawn_id": "p6",
            "agent": "primary5", "session_instance_id": "i6",
            "started_at": "2026-12-25T10:00:00Z"
        }),
    );
    let seventh = import(&home, python.path());
    assert_eq!(seventh["left_behind"], 1, "{seventh}");
    let proj_dir = tempfile::tempdir().unwrap();
    fs::write(
        proj_dir.path().join("meridian.toml"),
        format!("project.id = \"{PROJECT}\"\n"),
    )
    .unwrap();
    for id in ["c5", "p6"] {
        let out = home
            .command(&["spawn", "show", id, "--json"])
            .current_dir(proj_dir.path())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{id} should be left_behind: {out:?}");
        let err: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(err["error"]["code"], "left_behind", "{id}: {err}");
    }
    assert_eq!(home.show("p5").handle, "p5");
}

/// As Python would: in the same conversation and directory, as the agent is now, and with no more rights than it had.
#[test]
fn an_old_session_goes_on_here() {
    let home = Home::new();
    let python = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let root = home.work.path().canonicalize().unwrap();
    let task = tempfile::tempdir().unwrap();
    let task = task.path().canonicalize().unwrap();
    home.define_agent(
        &root,
        "---\nsubagents: [other]\n---\nYou are as you are now.",
    );
    let day = store.path().join("sessions/2026/12/20");
    fs::create_dir_all(&day).unwrap();
    let id = "01a2bd7d-0242-7a90-a0b5-a77a683c2577";
    let first = json!({
        "timestamp": "2026-12-20T10:00:00Z", "type": "session_meta", "payload": { "id": id, "cwd": root },
    });
    let transcript = day.join(format!("rollout-2026-12-20T10-00-00-{id}.jsonl"));
    fs::write(transcript, format!("{first}\n")).unwrap();
    let project = python.path().join("projects").join(PROJECT);
    fs::create_dir_all(project.join("policies")).unwrap();
    let policy = json!({
        "agent": "helper",
        "agent_profile": { "name": "helper", "path": root.join("helper.md"), "mode": "subagent" },
        "execution_policy": { "approval": "auto", "sandbox": "read-only" },
    });
    fs::write(project.join("policies/then.json"), policy.to_string()).unwrap();
    append_chat(
        python.path(),
        json!({
            "v": 1, "event": "start", "chat_id": "c5", "kind": "child", "harness": "codex",
            "harness_session_id": id, "native_store": store.path().join("sessions"), "spawn_id": "p5",
            "session_instance_id": "i5", "started_at": "2026-12-20T10:00:00Z",
        }),
    );
    record(python.path(), "p5", 1, "Before.");
    let spawn = project.join("spawns/p5/state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&spawn).unwrap()).unwrap();
    for (name, value) in [
        ("harness", json!("codex")),
        ("harness_session_id", json!(id)),
        ("chat_id", json!("c5")),
        ("session_instance_id", json!("i5")),
        ("launch_policy_hash", json!("then")),
        ("control_root", json!(root)),
        ("execution_cwd", json!(root)),
        ("task_cwd", json!(task)),
    ] {
        state[name] = value;
    }
    fs::write(&spawn, state.to_string()).unwrap();
    assert_eq!(import(&home, python.path())["new"], 1);

    let args = ["spawn", "--continue", "p5", "--prompt", "Go on."];
    let mut go_on = home.command(&[&args[..], &["--program", spawning::AGENT]].concat());
    let output = home::said_by(go_on.env("CODEX_HOME", store.path()));
    let (said, notes) = (home::text(&output.stdout), home::text(&output.stderr));
    assert!(said.contains("You are as you are now."), "{said}{notes}");
    assert!(notes.contains("the sandbox `read-only`"), "{notes}");
    let journal = fs::read_to_string(threads(&home).join("p5/journal.jsonl")).unwrap();
    let lines = journal
        .lines()
        .map(|it| serde_json::from_str::<Value>(it).unwrap());
    let facts = lines.flat_map(|it| it["facts"].as_array().unwrap().clone());
    let mut started = facts.filter(|it| it["type"] == "process.started");
    let recipe = started.next_back().unwrap()["recipe"].take();
    assert_eq!(recipe["resume"], id);
    assert_eq!(recipe["task_dir"], json!(task));
    assert_eq!(recipe["limits"]["approval"], "auto");
    assert_eq!(recipe["limits"]["remaining_depth"], 0);
    let link = home.state().with_file_name("projects").join(PROJECT);
    let link = link.join("sessions/c5/task").canonicalize();
    assert_eq!(link.unwrap(), task);
    assert_eq!(import(&home, python.path())["continued_here"], 1);
}
