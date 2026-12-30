//! What a CLI is given for an agent that works in another directory than the CLI starts in.

use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode, System, plan_launch};
use meridian_engine::setup::task_dir_settings;
use serde_json::{Value, json};

/// What is the user's own no launch may need, since the CLI reads that itself.
#[test]
fn a_task_directory_is_opened_only_with_what_the_project_closes() {
    let scratch = tempfile::tempdir().unwrap();
    // Without `\\?\` on Windows, as a host gives it.
    let root = meridian_engine::plain_path(&scratch.path().canonicalize().unwrap());
    let write = |file: &str, text: &str| {
        let file = root.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("main/.git/HEAD", "x");
    write("trees/wt/.git", "gitdir: ../../main/.git/worktrees/wt");
    for file in [
        ".claude/settings.json",
        ".claude.json",
        ".codex/config.toml",
    ] {
        write(&format!("home/{file}"), "{ broken");
    }
    let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let environment = [(home_variable.into(), root.join("home").into())];
    let planned = |kind, system, task: &str| {
        let mut asked = LaunchRequest::new(kind, SessionMode::Fresh, root.join("main"));
        asked.system = system;
        asked.task_dir = Some(root.join(task));
        asked.task_dir_settings = task_dir_settings(&asked, &environment).ok().flatten();
        let args = plan_launch(&asked).unwrap().args;
        let given = args.iter().position(|it| it == "--settings");
        let settings = given.map(|at| args[at + 1].to_str().unwrap());
        let settings = settings.map(|it| serde_json::from_str::<Value>(it).unwrap());
        assert_eq!(settings, asked.task_dir_settings);
        settings
    };
    let claude = || planned(HarnessKind::Claude, System::Linux, "trees/wt");
    let there = root.join("trees/wt");
    assert_eq!(
        claude().unwrap()["permissions"]["additionalDirectories"],
        json!([there])
    );
    // It works there anyway.
    assert_eq!(
        planned(HarnessKind::Claude, System::Linux, "main/crates"),
        None
    );
    let shared = "main/.claude/settings.json";
    let local = "main/.claude/settings.local.json";
    let project = json!({
        "permissions": { "allow": ["Edit(/**)"], "deny": ["Read(/.env)", "Edit(.env)", "Edit(./a/b)", "Read(//**)", "Bash(/bin/rm *)", "WebFetch(domain:x.com$MAIN)"] },
        "sandbox": {
            "filesystem": { "denyRead": ["./.env"] },
            "network": { "deniedDomains": ["x.com"] },
            "credentials": { "envVars": [{ "name": "TOKEN", "mode": "mask" }], "files": [{ "path": "key", "mode": "deny" }] },
        },
    });
    let whole = root.join("main").display().to_string().replace('\\', "/");
    write(shared, &project.to_string().replace("$MAIN", &whole));
    write(local, r#"{"permissions":{"ask":["Edit(/gen/**)"]}}"#);
    // Only what counts from the directory that Claude starts in: the rest holds in both.
    let settings = claude().unwrap();
    let rules = &settings["permissions"];
    if cfg!(unix) {
        let there = there.display();
        let closed = ["Read", "Edit"].into_iter().zip([".env", "a/b"]);
        let closed = closed.map(|(tool, path)| format!("{tool}(/{there}/{path})"));
        assert_eq!(rules["deny"], closed.collect::<Value>());
        assert_eq!(rules["ask"], json!([format!("Edit(/{there}/gen/**)")]));
    }
    assert_eq!(rules["allow"], Value::Null);
    let closed = ["./.env", "key"].map(|it| root.join("trees").join("wt").join(it));
    let expected = json!({ "filesystem": { "denyRead": closed, "denyWrite": [] } });
    assert_eq!(settings["sandbox"], expected);

    // What can't be said of the other directory for sure.
    let main = root.join("main").display().to_string().replace('\\', "/");
    let main = match main.split_once(':') {
        Some((drive, rest)) => format!("/{}{rest}", drive.to_lowercase()),
        None => main,
    };
    let deny = |rule: String| json!({ "permissions": { "deny": [rule] } }).to_string();
    let masked = |path: &str| json!({ "sandbox": { "credentials": { "files": [{ "path": path, "mode": "mask" }] } } });
    for doubt in [
        "{ broken".to_owned(),
        r#"{"permissions":{"deny":"Read(/.env)"}}"#.into(),
        r#"{"permissions":{"ask":[7]}}"#.into(),
        r#"{"sandbox":{"filesystem":{"ask":["./gen"]}}}"#.into(),
        r#"{"allowManagedPermissionRulesOnly":true}"#.into(),
        masked("key").to_string(),
        deny(format!("Read(/{main}/.env)")),
        deny(format!("Read(/{}/m*/.env)", main.trim_end_matches("/main"))),
        deny(format!("Read(/{})", main.trim_end_matches("/main"))),
        deny("Read(//**/key)".into()),
        deny("Read(//**/main/.env)".into()),
        deny("Read(../main/.env)".into()),
        deny("Read(/../main/.env)".into()),
        deny("Read(!/.env)".into()),
        deny("Read(~other/.env)".into()),
        deny(format!("Bash(cat '{}/.env')", root.join("main").display())),
        deny(format!("Bash(ls {})", root.join("main").display())),
        json!({ "sandbox": { "filesystem": { "denyWrite": [format!("{main}/secrets")] } } })
            .to_string(),
    ] {
        write(local, &doubt);
        assert_eq!(claude(), None, "{doubt}");
    }
    let beside = root.join("main.old").display().to_string();
    write(local, &deny(format!("Bash(ls {beside})")));
    assert!(claude().is_some());
    write(local, "");
    write("w[1]/.git", "gitdir: ../main/.git/worktrees/w1");
    assert_eq!(planned(HarnessKind::Claude, System::Linux, "w[1]"), None);

    // Codex needs nothing, and reads nothing.
    let mut asked = LaunchRequest::new(HarnessKind::Codex, SessionMode::Fresh, root.join("main"));
    asked.task_dir = Some(there.clone());
    assert_eq!(task_dir_settings(&asked, &environment).unwrap(), None);

    // Reading, only where a command reads the main checkout unasked. Theirs too, since this list takes the place of it.
    let config = "home/.gemini/config/config.json";
    let project = "home/.gemini/config/projects/default-cli-project.json";
    let agy = |system, is_on: bool, mode: &str, closes: Value| {
        let mut settings = json!({
            "enableTerminalSandbox": is_on, "toolPermission": mode, "permissions": closes,
        });
        settings["permissions"]["allow"] = json!(["command(git)"]);
        write(
            "home/.gemini/antigravity-cli/settings.json",
            &settings.to_string(),
        );
        let given = planned(HarnessKind::Agy, system, "trees/wt");
        let rule = format!("read_file({})", there.display());
        let expected = json!({ "permissions": { "allow": ["command(git)", rule] } });
        given.is_some_and(|it| {
            assert_eq!(it, expected);
            true
        })
    };
    const MODE: &str = "proceed-in-sandbox";
    for (system, is_on, mode, is_given) in [
        (System::Linux, true, MODE, true),
        (System::MacOs, true, MODE, true),
        (System::Windows, true, MODE, false),
        (System::Linux, false, MODE, false),
        (System::Linux, true, "request-review", false),
        (System::Linux, true, "always-proceed", false),
        (System::Linux, true, "strict", false),
    ] {
        assert_eq!(agy(system, is_on, mode, json!({})), is_given, "{mode}");
    }
    let whole = |file: &str| root.join(file).display().to_string();
    for (entry, is_given) in [
        ("command(rm)".to_owned(), true),
        ("command(*)".into(), false),
        (format!("read_file({})", whole("keys")), true),
        (format!("read_file({})", whole("main/.env")), false),
        (format!("read_file({})", root.display()), false),
        (format!("command(cat {})", whole("main/.env")), false),
        ("read_file(.env)".into(), false),
        ("read_file(~/main/.env)".into(), false),
        ("read_file(/**/.env)".into(), false),
        ("read_file".into(), false),
    ] {
        for list in ["deny", "ask"] {
            let closes = json!({ list: [entry] });
            assert_eq!(
                agy(System::Linux, true, MODE, closes.clone()),
                is_given,
                "{closes}"
            );
            let elsewhere = [
                (
                    config,
                    json!({ "userSettings": { "globalPermissionGrants": closes } }),
                ),
                (
                    project,
                    json!({ "permissionGrants": { "permissionGrants": closes } }),
                ),
            ];
            for (file, settings) in elsewhere {
                write(file, &settings.to_string());
                let given = agy(System::Linux, true, MODE, json!({}));
                assert_eq!(given, is_given, "{file} {closes}");
                write(file, "");
            }
        }
    }
}
