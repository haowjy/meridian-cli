//! What each CLI's settings and report make of a policy. What the settings do is `tests/live_sandbox.rs`'s.

use meridian_engine::adapter::{
    AcpProgram, Approvals, Axis, Carried, Enforcement, ExtraRoot, HarnessKind, LaunchPlan,
    LaunchRequest, McpServer, NetworkPolicy, Opening, RootMode, SandboxPolicy, SessionMode,
    SymlinkPattern, System, TEMP_DIR_BYTES, UserSetup, capabilities, plan_launch,
};
use meridian_engine::core::{Engine, Input};
use meridian_engine::setup::read_user_setup;
use serde_json::{Value, json};
use std::path::PathBuf;

/// A whole path on the system that the test runs on, as `/work`.
fn at(path: &str) -> PathBuf {
    match cfg!(windows) {
        true => PathBuf::from(format!("C:{}", path.replace('/', "\\"))),
        false => path.into(),
    }
}

/// The task is a linked worktree of `/work`.
fn worktree() -> SandboxPolicy {
    let root = |path, mode| ExtraRoot {
        real_path: at(path),
        mode,
    };
    SandboxPolicy {
        approvals: Approvals::Deny,
        extra_roots: vec![
            root("/work", RootMode::Ro),
            root("/wt", RootMode::Rw),
            root("/work/.git/objects", RootMode::Rw),
        ],
        allowed_symlink_patterns: Vec::new(),
        deny_read: vec![at("/keys")],
        deny_write: vec![at("/wt/.claude"), at("/work/.git/commondir")],
        network: NetworkPolicy::Off,
    }
}

fn request(kind: HarnessKind, system: System, policy: SandboxPolicy) -> LaunchRequest {
    let mut request = LaunchRequest::new(kind, SessionMode::Fresh, at("/work"));
    request.sandbox = Some(policy);
    request.ledger = at("/ledger");
    request.system = system;
    request.user = Some(UserSetup {
        carried: Some(Carried::default()),
        ..UserSetup::default()
    });
    request.cli_version = Some("9.0.0".into());
    if kind == HarnessKind::Acp {
        request.cli_path = Some("agent".into());
        request.acp = Some(AcpProgram::default());
    }
    request
}

fn setting(plan: &LaunchPlan, flag: &str) -> Option<Value> {
    let at = plan.args.iter().position(|it| it == flag)?;
    serde_json::from_str(plan.args[at + 1].to_str()?).ok()
}

#[test]
fn every_cli_says_of_each_axis_what_holds_or_why_not() {
    let asked = LaunchRequest::new(HarnessKind::Codex, SessionMode::Fresh, at("/work"));
    assert_eq!(asked.system == System::Windows, cfg!(windows));
    for kind in HarnessKind::ALL {
        for system in [System::Linux, System::MacOs, System::Windows] {
            let has_sandbox = matches!(kind, HarnessKind::Claude | HarnessKind::Codex);
            let can_hold = has_sandbox && system != System::Windows;
            let asked = request(kind, system, worktree());
            let report = plan_launch(&asked).unwrap().enforcement.unwrap();
            for axis in Axis::ALL {
                let held = report.get(axis);
                let case = format!("{kind:?} {system:?} {axis:?}: {held:?}");
                let is_native = held == Enforcement::Native;
                let commits = kind != HarnessKind::Claude || axis != Axis::ExtraRoots;
                assert_eq!(is_native, can_hold && commits, "{case}");
            }
            // Nothing is enforced on a guess.
            let guesses: [fn(&mut LaunchRequest); 3] = [
                |it| it.cli_version = None,
                |it| it.cli_version = Some("2.1.357".into()),
                |it| it.user = None,
            ];
            for (at, guess) in guesses.iter().enumerate() {
                let mut asked = asked.clone();
                guess(&mut asked);
                if (kind, at) == (HarnessKind::Codex, 1) {
                    asked.cli_version = Some("0.179.0".into());
                }
                let Ok(plan) = plan_launch(&asked) else {
                    continue;
                };
                let report = plan.enforcement.unwrap();
                let is_native = |axis: &Axis| report.get(*axis) == Enforcement::Native;
                assert!(!Axis::ALL.iter().any(is_native), "{kind:?} {at}");
            }
        }
    }
}

fn opening(leaves: Enforcement, by: &str) -> Opening {
    Opening {
        axis: Axis::Sandbox,
        leaves,
        only_under: Some(Approvals::Deny),
        by: by.into(),
        remedy: "Do this.".into(),
    }
}

/// A person reads a line for each cause, whatever it opens.
#[test]
fn a_report_says_each_cause_once_and_the_worst_of_them_counts() {
    let mut asked = request(HarnessKind::Claude, System::Linux, worktree());
    asked.user.as_mut().unwrap().opened = vec![
        opening(Enforcement::Reopened, "a list"),
        opening(Enforcement::Unsupported, "a switch"),
    ];
    let report = plan_launch(&asked).unwrap().enforcement.unwrap();
    assert_eq!(report.get(Axis::Network), Enforcement::Unsupported);
    let said = |axes: &[Axis], enough| {
        let lines = report.weaknesses(axes, enough).map(|it| it.to_string());
        // Claude can't commit there either way.
        let lines = lines.filter(|it| !it.contains("can't write in"));
        lines.collect::<Vec<_>>()
    };
    let switch = "Not enforced (all limits): a switch. Do this.";
    assert_eq!(
        said(&Axis::ALL, Enforcement::Native),
        [
            "Enforced with an exception (all limits): a list. Do this.",
            switch
        ]
    );
    assert_eq!(said(&Axis::ALL, Enforcement::Reopened), [switch]);
    assert_eq!(
        said(&[Axis::Network, Axis::DenyRead], Enforcement::Reopened),
        ["Not enforced (what it may not read, the network): a switch. Do this."]
    );
}

/// The report was made with a list of the user's that opens every axis.
#[test]
fn claude_gets_no_message_where_managed_settings_open_what_they_didnt_before() {
    let mut asked = request(HarnessKind::Claude, System::Linux, worktree());
    asked.user.as_mut().unwrap().opened = vec![opening(Enforcement::Reopened, "a list")];
    let off = json!({ "sandbox": { "enabled": false } });
    let known = "`sandbox.enabled` in the managed Claude settings";
    let ours = "flagSettings";
    for (managed, other, is_known, is_sent) in [
        (&json!({}), ours, false, true),
        // Claude has to say that it loaded ours, and none of the user's.
        (&json!({}), "policySettings", false, false),
        (&json!({}), "userSettings", false, false),
        (&off, ours, false, false),
        (&off, ours, true, true),
    ] {
        if is_known {
            let mut known = opening(Enforcement::Unsupported, known);
            known.remedy = "Whoever manages this machine can change that.".into();
            asked.user.as_mut().unwrap().opened.push(known);
        }
        let mut claude = opened(&asked);
        let sources = json!([
            { "source": "policySettings", "settings": managed }, { "source": other, "settings": {} },
        ]);
        let answer = json!({
            "subtype": "success", "request_id": "engine:settings", "response": { "sources": sources },
        });
        let line = json!({ "type": "control_response", "response": answer });
        let step = claude.stdout_line(&line.to_string());
        assert_eq!(step.lines_to_write.len(), usize::from(is_sent), "{step:?}");
        assert_eq!(format!("{step:?}").contains("sandbox_unsafe"), !is_sent);
    }
}

#[test]
fn claude_gets_a_policy_for_its_shell_and_for_its_tools() {
    let mut asked = request(HarnessKind::Claude, System::Linux, worktree());
    let plan = plan_launch(&asked).unwrap();
    let line = format!("{:?}", plan.args);
    assert!(line.contains(r#""--permission-mode", "dontAsk""#), "{line}");
    assert!(line.contains(r#""--setting-sources", """#), "{line}");
    let settings = setting(&plan, "--settings").unwrap();
    if cfg!(unix) {
        let files = &settings["sandbox"]["filesystem"];
        assert_eq!(files["allowWrite"], json!(["/wt", "/work/.git/objects"]));
        // Claude lets the shell write where it starts.
        let closed = json!(["/wt/.claude", "/work/.git/commondir", "/ledger", "/work"]);
        assert_eq!(files["denyWrite"], closed);
        assert_eq!(files["denyRead"], json!(["/keys", "/ledger"]));
        let denied = settings["permissions"]["deny"].as_array().unwrap();
        for rule in [
            "Edit(//wt/.claude/**)",
            "Edit(//work/**)",
            "Read(//keys/**)",
            "Read(//ledger/**)",
            "WebFetch",
        ] {
            assert!(denied.contains(&json!(rule)), "{rule}");
        }
    }
    assert_eq!(
        settings["sandbox"]["network"]["deniedDomains"],
        json!(["*"])
    );
    let places = plan.mount_points.unwrap().stand_ins;
    assert_eq!(places.len(), 1, "{places:?}");

    // It asks there too, and its rules spell a drive in their own way.
    asked.system = System::Windows;
    asked.sandbox = Some(SandboxPolicy {
        approvals: Approvals::Confirm,
        ..worktree()
    });
    let settings = setting(&plan_launch(&asked).unwrap(), "--settings").unwrap();
    if cfg!(windows) {
        let denied = settings["permissions"]["deny"].as_array().unwrap();
        assert!(denied.contains(&json!("Read(//c/keys/**)")), "{denied:?}");
    }
}

/// With a message for it.
fn opened(asked: &LaunchRequest) -> Engine {
    let mut engine = Engine::new(asked, None);
    engine.input(Input::Opened);
    engine.input(Input::Message {
        id: "a".into(),
        text: "go".into(),
        may_join: true,
    });
    engine
}

/// Its first answer, in which Claude and Codex say their version.
fn initialized(kind: HarnessKind, version: Option<&str>) -> String {
    let id = "engine:initialize";
    let line = match kind {
        HarnessKind::Codex => {
            let agent = version.map(|it| format!("meridian-engine/{it} (Pop!_OS 24.4.0; x86_64)"));
            json!({ "id": id, "result": { "userAgent": agent } })
        }
        _ => {
            let answer = json!({ "claude_code_version": version });
            let response = json!({ "subtype": "success", "request_id": id, "response": answer });
            json!({ "type": "control_response", "response": response })
        }
    };
    line.to_string()
}

/// A launcher may start another version than the one that its report was made for.
#[test]
fn a_cli_with_a_policy_gets_no_message_in_another_version() {
    for kind in [HarnessKind::Claude, HarnessKind::Codex] {
        for (planned, runs, is_fine) in [
            (Some("v9.0.0 (its name)"), Some("9.0.0"), true),
            (Some("9.0.0"), Some("9.0.1"), false),
            (Some("9.0.0"), Some("9.0.0-alpha.1"), false),
            (Some("9.0.0"), None, false),
            // Then the report says that nothing is sure.
            (None, Some("9.0.1"), true),
        ] {
            let mut asked = request(kind, System::Linux, worktree());
            asked.cli_version = planned.map(str::to_owned);
            let step = opened(&asked).stdout_line(&initialized(kind, runs));
            let said = format!("{step:?}");
            assert_eq!(said.contains("sandbox_unsafe"), !is_fine, "{said}");
            assert_eq!(step.request_signal_interrupt, !is_fine, "{said}");
        }
    }
}

/// What it would write to open a thread.
fn codex_thread(asked: &LaunchRequest) -> Value {
    let mut codex = opened(asked);
    codex.stdout_line(&initialized(HarnessKind::Codex, Some("9.0.0")));
    let result = json!({ "requirements": null });
    codex.stdout_line(&json!({ "id": "engine:requirements", "result": result }).to_string());
    let result = json!({ "config": {}, "layers": [] });
    let step = codex.stdout_line(&json!({ "id": "engine:config", "result": result }).to_string());
    let [line] = &step.lines_to_write[..] else {
        panic!("{step:?}");
    };
    let line: Value = serde_json::from_str(line).unwrap();
    line["params"].clone()
}

#[test]
fn codex_gets_a_policy_as_a_profile_of_the_thread() {
    let mut asked = request(HarnessKind::Codex, System::Linux, worktree());
    let thread = codex_thread(&asked);
    assert_eq!(thread["approvalPolicy"], "never");
    // It would take the place of the profile.
    assert_eq!(thread["sandbox"], Value::Null);
    assert_eq!(thread["config"]["default_permissions"], "meridian");
    let profile = &thread["config"]["permissions"]["meridian"];
    if cfg!(unix) {
        let files = json!({
            ":root": "read", "/work": "read", "/wt": "write", "/work/.git/objects": "write",
            "/wt/.claude": "read", "/work/.git/commondir": "read", "/keys": "deny", "/ledger": "deny",
        });
        assert_eq!(profile["filesystem"], files);
    }
    assert_eq!(profile["network"], json!({ "enabled": false }));
    let line = |asked: &LaunchRequest| format!("{:?}", plan_launch(asked).unwrap().args);
    assert!(line(&asked).contains("untrusted"));

    asked.user.as_mut().unwrap().is_project_trusted = true;
    asked.sandbox.as_mut().unwrap().network = NetworkPolicy::Filtered {
        allow_hosts: vec!["example.com".into()],
        deny_hosts: Vec::new(),
    };
    let args = line(&asked);
    assert!(
        !args.contains("untrusted") && args.contains("network_proxy"),
        "{args}"
    );
    let thread = codex_thread(&asked);
    let network = &thread["config"]["permissions"]["meridian"]["network"];
    let domains = json!({ "example.com": "allow" });
    assert_eq!(*network, json!({ "enabled": true, "domains": domains }));

    // With nothing denied, a rule of the user's would run a command outside of the sandbox.
    asked.sandbox = Some(SandboxPolicy::read_and_ask());
    let thread = codex_thread(&asked);
    if cfg!(unix) {
        let files = &thread["config"]["permissions"]["meridian"]["filesystem"];
        assert_eq!(*files, json!({ ":root": "read", "/ledger": "deny" }));
    }
    assert_eq!(thread["approvalPolicy"], "on-request");
    // There Codex would write the access of each path into the disk.
    asked.system = System::Windows;
    assert_eq!(
        codex_thread(&asked)["config"],
        json!({ "default_permissions": ":read-only" })
    );
}

/// A shell that the CLI starts around its sandbox would run the file.
#[test]
fn a_shells_own_file_reaches_no_cli_with_a_policy() {
    for kind in HarnessKind::ALL {
        let mut asked = request(kind, System::Linux, worktree());
        asked.extra_env = ["BASH_ENV", "ENV", "ZDOTDIR", "KEPT"]
            .map(|it| (it.into(), "/work/runs".into()))
            .into();
        let has = |asked: &LaunchRequest, name: &str| {
            let plan = plan_launch(asked).unwrap();
            plan.env.iter().any(|(it, _)| it == name)
        };
        assert!(has(&asked, "KEPT") && !has(&asked, "BASH_ENV"), "{kind:?}");
        assert!(!has(&asked, "ENV") && !has(&asked, "ZDOTDIR"), "{kind:?}");
        asked.sandbox = None;
        assert!(has(&asked, "BASH_ENV"), "{kind:?}");
    }
}

/// Without a policy the shell reaches the host itself, and a CLI whose shell does so always takes none.
#[test]
fn only_an_agent_under_a_policy_gets_the_hosts_server() {
    for kind in HarnessKind::ALL {
        let mut asked = request(kind, System::Linux, worktree());
        asked.own_dir = Some(at("/own"));
        asked.server = Some(McpServer {
            name: "host".into(),
            program: "the-program".into(),
            args: Vec::new(),
            variables: vec!["TOKEN".into()],
        });
        let takes = capabilities(kind).takes_server;
        let has = |asked: &LaunchRequest| {
            let plan = format!("{:?}", plan_launch(asked).unwrap());
            plan.contains("the-program")
                || kind == HarnessKind::Codex && {
                    let server = &codex_thread(asked)["config"]["mcp_servers"]["host"];
                    server["command"] == "the-program" && server["env_vars"] == json!(["TOKEN"])
                }
        };
        if takes {
            assert!(has(&asked), "{kind:?}");
        } else {
            let refusal = plan_launch(&asked).unwrap_err().to_string();
            assert!(refusal.contains("MCP server"), "{kind:?}: {refusal}");
        }
        asked.sandbox = None;
        if kind != HarnessKind::Codex {
            assert!(!has(&asked), "{kind:?}");
        }
    }
}

/// Claude would take another without a word.
#[test]
fn a_place_for_temporary_files_with_a_long_path_is_refused() {
    let mut asked = request(HarnessKind::Claude, System::Linux, worktree());
    asked.temp_dir = Some(at(&format!("/{}", "t".repeat(TEMP_DIR_BYTES))));
    assert!(
        plan_launch(&asked)
            .unwrap_err()
            .to_string()
            .contains("30 bytes")
    );
    // Without a policy it isn't used.
    asked.sandbox = None;
    plan_launch(&asked).unwrap();
}

#[test]
fn a_policy_that_rules_would_misread_is_refused() {
    let refusals: [fn(&mut SandboxPolicy); 8] = [
        |it| {
            it.allowed_symlink_patterns = vec![SymlinkPattern {
                base: at("/wt"),
                relative_glob: String::new(),
            }];
        },
        |it| it.deny_read = vec!["keys".into()],
        |it| it.deny_read = vec![at("/work/../keys")],
        |it| it.deny_write = vec![at("/work/*.json")],
        |it| it.extra_roots[0].real_path = at("/"),
        |it| it.extra_roots[0].real_path = at("/wt"),
        |it| it.extra_roots[0].real_path = at("/ledger/in"),
        |it| {
            it.network = NetworkPolicy::Filtered {
                allow_hosts: vec!["https://example.com".into()],
                deny_hosts: Vec::new(),
            };
        },
    ];
    let refusal = |asked: &LaunchRequest| plan_launch(asked).unwrap_err().to_string();
    let mut asked = request(HarnessKind::Codex, System::Linux, worktree());
    asked.ledger = PathBuf::new();
    assert!(refusal(&asked).contains("no directory"));
    for (number, change) in refusals.iter().enumerate() {
        let mut policy = worktree();
        change(&mut policy);
        let asked = request(HarnessKind::Codex, System::Linux, policy);
        let why = refusal(&asked);
        assert!(
            why.starts_with("the sandbox policy is invalid"),
            "{number}: {why}"
        );
    }
}

#[test]
fn the_users_files_say_whom_they_trust_and_what_they_open() {
    let scratch = tempfile::tempdir().unwrap();
    let account = scratch.path().join("account");
    std::fs::create_dir(&account).unwrap();
    let project = scratch.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("CLAUDE.md"), "be brief").unwrap();
    // On macOS a link leads to the scratch directory, and Claude goes by where it really is.
    let real = match cfg!(windows) {
        true => project.clone(),
        false => project.canonicalize().unwrap(),
    };
    let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let environment = [(home_variable.into(), account.clone().into_os_string())];
    let read = |kind, project: &PathBuf| {
        let mut asked = LaunchRequest::new(kind, SessionMode::Fresh, project.clone());
        asked.account_dir = Some(account.clone());
        asked.ledger = at("/ledger");
        // Windows is given none that asks nobody.
        asked.sandbox = Some(SandboxPolicy::read_and_ask());
        read_user_setup(&asked, &environment)
    };
    for kind in [HarnessKind::Claude, HarnessKind::Codex, HarnessKind::Pi] {
        let mut setup = read(kind, &project).unwrap();
        setup.account_dir = None;
        setup.carried = None;
        assert_eq!(setup, UserSetup::default(), "{kind:?}");
    }
    let name = project.to_str().unwrap();
    let config = format!("[projects.{}]\ntrust_level = \"trusted\"\n", json!(name));
    std::fs::write(account.join("config.toml"), config).unwrap();
    let name = real.to_str().unwrap().replace('\\', "/");
    let state = json!({ "projects": { name: { "hasTrustDialogAccepted": true } } });
    std::fs::write(account.join(".claude.json"), state.to_string()).unwrap();
    // What they allow is left out, and what they forbid is kept.
    let settings = json!({
        "permissions": { "allow": ["Edit(//etc/**)"], "deny": ["Read(//etc/**)", "Bash(/bin/rm *)"] },
        "apiKeyHelper": "key",
    });
    std::fs::write(account.join("settings.json"), settings.to_string()).unwrap();
    for kind in [HarnessKind::Claude, HarnessKind::Codex] {
        assert!(read(kind, &project).unwrap().is_project_trusted, "{kind:?}");
        // Neither takes a directory's trust for what is in it.
        assert!(!read(kind, &project.join("in")).unwrap().is_project_trusted);
    }
    let setup = read(HarnessKind::Claude, &project).unwrap();
    let carried = setup.carried.unwrap();
    assert!(carried.prompt.contains("be brief"), "{}", carried.prompt);
    let kept = &carried.settings;
    assert_eq!(kept["permissions"]["deny"], settings["permissions"]["deny"]);
    assert_eq!(kept["permissions"]["allow"], Value::Null);
    assert_eq!(kept["apiKeyHelper"], "key");
    let opened = setup.opened;
    let named = &opened[0];
    assert_eq!((opened.len(), named.axis), (1, Axis::Sandbox));
    assert!(named.by.contains("apiKeyHelper"), "{named:?}");

    // Where the CLI looks by itself, in the environment that it will have, and not in this process's.
    let home = [(
        home_variable.into(),
        scratch.path().join("home").into_os_string(),
    )];
    let of_home = scratch.path().join("home/.claude");
    std::fs::create_dir_all(&of_home).unwrap();
    std::fs::write(of_home.join("settings.json"), settings.to_string()).unwrap();
    let mut asked = LaunchRequest::new(HarnessKind::Claude, SessionMode::Fresh, project.clone());
    asked.sandbox = Some(SandboxPolicy::read_and_ask());
    assert!(read_user_setup(&asked, &home).is_err());
    asked.ledger = at("/ledger");
    assert_eq!(read_user_setup(&asked, &home).unwrap().opened, opened);
    let elsewhere = scratch.path().join("elsewhere").into_os_string();
    asked.extra_env = vec![("CLAUDE_CONFIG_DIR".into(), elsewhere)];
    assert_eq!(read_user_setup(&asked, &home).unwrap().opened, []);
    assert!(read_user_setup(&asked, &[]).is_err());

    // A provider may sign in by a command that its own files name, whoever turns it on. Claude's state counts in its place of
    // old, if it is there. It reads over a byte order mark.
    let state = json!({ "env": { "CLAUDE_CODE_USE_BEDROCK": "1", "OTHER": "the-text" } });
    std::fs::write(account.join(".config.json"), format!("\u{feff}{state}")).unwrap();
    std::fs::write(account.join("settings.json"), "").unwrap();
    let setup = read(HarnessKind::Claude, &project).unwrap();
    assert!(!setup.is_project_trusted);
    assert_eq!(setup.opened.len(), 1, "{:?}", setup.opened);
    assert!(setup.opened[0].by.contains("CLAUDE_CODE_USE_BEDROCK"));
    let carried = setup.carried.unwrap();
    assert_eq!(carried.settings["env"]["OTHER"], "");
    assert_eq!(carried.notes, [""; 0]);

    // What the user forbids may not get lost on the way.
    asked.extra_env.clear();
    asked.user = None;
    assert!(plan_launch(&asked).is_err());

    std::fs::write(account.join("settings.json"), "{ broken").unwrap();
    let why = read(HarnessKind::Claude, &project).unwrap_err().to_string();
    assert!(why.contains("settings.json"), "{why}");
}

#[test]
fn opencode_opens_no_session_where_a_policy_lets_tools_run_unasked() {
    let own = json!({ "type": "document", "info": { "policies": [
        { "action": "experimental.tool.auto", "resource": "*", "effect": "deny" },
    ] } });
    let users = json!({ "type": "document", "path": "/home/opencode.json", "info": { "policies": [
        { "action": "experimental.tool.auto", "resource": "shell:git *", "effect": "allow" },
    ] } });
    for (documents, is_safe) in [(json!([own]), true), (json!([users, own]), false)] {
        let policy = SandboxPolicy::read_and_ask();
        let mut opencode = opened(&request(HarnessKind::OpenCode, System::Linux, policy));
        opencode.stdout_line(r#"{"stream":"open"}"#);
        let connected = json!({ "event": { "id": "evt_7", "type": "server.connected" } });
        let asked = opencode.stdout_line(&connected.to_string()).lines_to_write;
        assert!(
            asked.len() == 1 && asked[0].contains("/api/config?"),
            "{asked:?}"
        );
        let reply = json!({ "reply": "open:config", "status": 200, "body": documents });
        let step = opencode.stdout_line(&reply.to_string());
        let opens = step
            .lines_to_write
            .iter()
            .any(|it| it.contains("/api/session"));
        assert_eq!(opens, is_safe, "{step:?}");
        assert_eq!(step.request_signal_interrupt, !is_safe, "{step:?}");
    }
}
