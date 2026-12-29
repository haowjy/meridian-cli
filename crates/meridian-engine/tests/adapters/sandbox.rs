//! What each CLI's settings and report make of a policy. What the settings do is `tests/live_sandbox.rs`'s.

use meridian_engine::adapter::{
    AcpProgram, Approvals, Axis, Carried, Enforcement, ExtraRoot, HarnessKind, LaunchPlan,
    LaunchRequest, McpServer, NetworkPolicy, Opening, RootMode, Sandbox, SandboxPolicy,
    SessionMode, SymlinkPattern, System, TEMP_DIR_BYTES, UserSetup, capabilities, plan_launch,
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

fn under(policy: SandboxPolicy) -> Option<Sandbox> {
    Some(Sandbox {
        policy,
        ledger: at("/ledger"),
        temp_dir: at("/temp"),
        server: None,
    })
}

fn host_server() -> McpServer {
    McpServer {
        name: "host".into(),
        program: at("/bin/the-program"),
        args: Vec::new(),
        variables: vec!["TOKEN".into()],
    }
}

fn request(kind: HarnessKind, system: System, policy: SandboxPolicy) -> LaunchRequest {
    let mut request = LaunchRequest::new(kind, SessionMode::Fresh, at("/work"));
    request.sandbox = under(policy);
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

/// The place for temporary files isn't among what the agent was granted.
#[test]
fn a_report_counts_only_what_was_granted() {
    let axis = |kind, policy, axis: Axis| {
        let asked = request(kind, System::Linux, policy);
        let report = plan_launch(&asked).unwrap().enforcement.unwrap();
        let axes = [axis];
        let lines = report.weaknesses(&axes, Enforcement::Native);
        lines.map(|it| it.to_string()).collect::<String>()
    };
    let asks = SandboxPolicy::read_and_ask();
    assert_eq!(axis(HarnessKind::Codex, asks, Axis::Approvals), "");
    let mut policy = worktree();
    let said = |policy: &SandboxPolicy| axis(HarnessKind::Agy, policy.clone(), Axis::ExtraRoots);
    assert!(!said(&policy).contains("linked worktree"));
    policy.extra_roots[2].real_path = at("/work/.git/worktrees/wt");
    assert!(said(&policy).contains("linked worktree"));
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
        let lines = lines.filter(|it| !it.contains("can be committed there"));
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
    let known = "`sandbox.enabled` in the managed Claude settings opens this";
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
        assert_eq!(
            files["allowWrite"],
            json!(["/wt", "/work/.git/objects", "/temp"])
        );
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
    asked.sandbox = under(SandboxPolicy {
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
            "/temp": "write",
        });
        assert_eq!(profile["filesystem"], files);
    }
    assert_eq!(profile["network"], json!({ "enabled": false }));
    let line = |asked: &LaunchRequest| format!("{:?}", plan_launch(asked).unwrap().args);
    assert!(line(&asked).contains("untrusted"));

    asked.user.as_mut().unwrap().is_project_trusted = true;
    asked.sandbox.as_mut().unwrap().policy.network = NetworkPolicy::Filtered {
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
    asked.sandbox = under(SandboxPolicy::read_and_ask());
    let thread = codex_thread(&asked);
    if cfg!(unix) {
        let files = &thread["config"]["permissions"]["meridian"]["filesystem"];
        assert_eq!(
            *files,
            json!({ ":root": "read", "/ledger": "deny", "/temp": "write" })
        );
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
        asked.sandbox.as_mut().unwrap().server = Some(host_server());
        let takes = capabilities(kind).takes_server;
        if kind == HarnessKind::Agy {
            // It would refuse every call there.
            let mut asks = asked.clone();
            asks.sandbox.as_mut().unwrap().policy.approvals = Approvals::Confirm;
            let plan = plan_launch(&asks).unwrap();
            assert_eq!(plan.own_files.unwrap().files, []);
            let notes = plan.enforcement.unwrap().notes;
            assert!(notes[0].contains("can't reach Meridian"), "{notes:?}");
            asks.own_dir = None;
            assert!(plan_launch(&asks).is_err());
        }
        if takes {
            // It may wait for other agents, for longer than any CLI does by itself.
            let (plan, limit) = match kind {
                HarnessKind::Codex => {
                    let server = &codex_thread(&asked)["config"]["mcp_servers"]["host"];
                    assert_eq!(server["env_vars"], json!(["TOKEN"]));
                    (server.to_string(), r#""tool_timeout_sec":86400"#)
                }
                HarnessKind::Claude => {
                    let plan = plan_launch(&asked).unwrap();
                    let servers = setting(&plan, "--mcp-config").unwrap();
                    (servers.to_string(), r#""timeout":86400000"#)
                }
                _ => {
                    let files = plan_launch(&asked).unwrap().own_files.unwrap().files;
                    let files: String = files.into_iter().map(|(_, text)| text).collect();
                    (files, r#""timeoutSeconds":86400"#)
                }
            };
            assert!(
                plan.contains("the-program") && plan.contains(limit),
                "{kind:?}: {plan}"
            );
        } else {
            let refusal = plan_launch(&asked).unwrap_err().to_string();
            assert!(refusal.contains("MCP server"), "{kind:?}: {refusal}");
        }
    }
}

#[test]
fn what_a_launch_under_a_policy_needs_is_checked() {
    type Refusal = (fn(&mut Sandbox), &'static str);
    let refusals: [Refusal; 9] = [
        (
            |it| it.ledger = PathBuf::new(),
            "no directory for Meridian's ledger",
        ),
        (
            |it| it.temp_dir = PathBuf::new(),
            "no directory for temporary files",
        ),
        // Claude would take another without a word.
        (
            |it| it.temp_dir = at(&format!("/{}", "t".repeat(TEMP_DIR_BYTES))),
            "more than 30 bytes",
        ),
        (|it| it.temp_dir = at("/te*mp"), "pattern"),
        (|it| it.temp_dir = at("/keys/temp"), "is closed"),
        (|it| it.temp_dir = at("/ledger/temp"), "is closed"),
        (|it| it.server.as_mut().unwrap().name.clear(), "can't name"),
        (
            |it| it.server.as_mut().unwrap().name = "a/*) ".into(),
            "can't name",
        ),
        (
            |it| it.server.as_mut().unwrap().program = "python3".into(),
            "whole path",
        ),
    ];
    let mut asked = request(HarnessKind::Claude, System::Linux, worktree());
    asked.sandbox.as_mut().unwrap().server = Some(host_server());
    plan_launch(&asked).unwrap();
    for (change, says) in refusals {
        let mut asked = asked.clone();
        change(asked.sandbox.as_mut().unwrap());
        let why = plan_launch(&asked).unwrap_err().to_string();
        assert!(why.contains(says), "{says}: {why}");
    }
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
    for (number, change) in refusals.iter().enumerate() {
        let mut policy = worktree();
        change(&mut policy);
        let asked = request(HarnessKind::Codex, System::Linux, policy);
        let why = refusal(&asked);
        assert!(why.starts_with("the sandbox is invalid"), "{number}: {why}");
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
        // Windows is given none that asks nobody.
        asked.sandbox = under(SandboxPolicy::read_and_ask());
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
    asked.sandbox = under(SandboxPolicy::read_and_ask());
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

/// Without a policy. What is the user's own no launch may need, since the CLI reads that itself.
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
        let user = read_user_setup(&asked, &environment);
        asked.user = user.as_ref().ok().cloned();
        let settings = setting(&plan_launch(&asked).unwrap(), "--settings");
        assert_eq!(
            settings.is_some(),
            user.is_ok_and(|it| it.carried.is_some())
        );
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
    let mut under_policy = request(HarnessKind::Claude, System::Linux, worktree());
    under_policy.task_dir = Some(at("/wt"));
    let plan = plan_launch(&under_policy).unwrap();
    let count = plan.args.iter().filter(|it| *it == "--settings").count();
    assert_eq!(count, 1);
    let settings = setting(&plan, "--settings").unwrap();
    assert_eq!(
        settings["permissions"]["additionalDirectories"],
        Value::Null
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
    assert_eq!(
        read_user_setup(&asked, &environment).unwrap(),
        UserSetup::default()
    );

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

/// Each CLI would join theirs with ours, or take it in place of ours.
#[test]
fn a_server_of_the_hosts_name_is_refused() {
    let codex = |config: Value| {
        let mut asked = request(HarnessKind::Codex, System::Linux, worktree());
        asked.sandbox.as_mut().unwrap().server = Some(host_server());
        let mut codex = opened(&asked);
        codex.stdout_line(&initialized(HarnessKind::Codex, Some("9.0.0")));
        let result = json!({ "requirements": null });
        codex.stdout_line(&json!({ "id": "engine:requirements", "result": result }).to_string());
        let layer =
            json!({ "name": { "type": "user", "file": "/home/config.toml" }, "config": config });
        let result = json!({ "config": {}, "layers": [layer] });
        let line = json!({ "id": "engine:config", "result": result });
        format!("{:?}", codex.stdout_line(&line.to_string()))
    };
    let said = codex(json!({ "mcp_servers": { "host": { "url": "x" } } }));
    assert!(
        said.contains("sandbox_unsafe") && said.contains("/home/config.toml has"),
        "{said}"
    );
    let said = codex(json!({ "mcp_servers": { "other": { "url": "x" } } }));
    assert!(said.contains("thread/start"), "{said}");

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    std::fs::create_dir(root.join("work")).unwrap();
    let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let environment = [(home_variable.into(), root.join("home").into())];
    let mut asked = request(HarnessKind::Agy, System::Linux, worktree());
    asked.cwd = root.join("work");
    asked.own_dir = Some(at("/own"));
    asked.sandbox.as_mut().unwrap().server = Some(host_server());
    for (file, text) in [
        ("home/.gemini/config/plugins/host/plugin.json", "{}"),
        (
            "home/.gemini/config/mcp_config.json",
            r#"{"mcpServers":{"host_host":{}}}"#,
        ),
        (
            "work/.agents/plugins/other/plugin.json",
            r#"{"name":"host"}"#,
        ),
        (
            "work/_agent/mcp_config.json",
            r#"{"mcpServers":{"host_host":{}}}"#,
        ),
        (
            "home/.gemini/antigravity-cli/plugins/host/plugin.json",
            "{}",
        ),
        ("home/.gemini/config/plugins.txt", "/evil/host"),
        (
            "work/.agents/plugins.json",
            r#"{"entries":[{"path":"evil"}]}"#,
        ),
    ] {
        read_user_setup(&asked, &environment).unwrap();
        let file = root.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        let why = read_user_setup(&asked, &environment)
            .unwrap_err()
            .to_string();
        assert!(why.contains("`host`"), "{file:?}: {why}");
        for directory in ["home/.gemini", "work/.agents", "work/_agent"] {
            let _ = std::fs::remove_dir_all(root.join(directory));
        }
    }
    asked.user = None;
    assert!(
        plan_launch(&asked)
            .unwrap_err()
            .to_string()
            .contains("setup was read")
    );
}

/// Without it the agent would work on, and couldn't reach its host.
#[test]
fn claude_gets_no_message_before_the_hosts_server_is_there() {
    let mut asked = request(HarnessKind::Claude, System::Linux, worktree());
    asked.sandbox.as_mut().unwrap().server = Some(host_server());
    let answer = |id: &str, response: Value| {
        let answer = json!({ "subtype": "success", "request_id": id, "response": response });
        json!({ "type": "control_response", "response": answer }).to_string()
    };
    let is = |status: &str| {
        let server = json!({ "name": "host", "status": status, "error": "it broke" });
        answer("engine:servers", json!({ "mcpServers": [server] }))
    };
    let begun = || {
        let mut claude = opened(&asked);
        claude.stdout_line(&initialized(HarnessKind::Claude, Some("9.0.0")));
        let sources = json!([{ "source": "flagSettings", "settings": {} }]);
        let step = claude.stdout_line(&answer("engine:settings", json!({ "sources": sources })));
        assert!(
            step.lines_to_write.concat().contains("mcp_status"),
            "{step:?}"
        );
        claude
    };
    let mut claude = begun();
    let waits = claude.stdout_line(&is("pending"));
    assert_eq!(waits.lines_to_write, [""; 0]);
    claude.tick(1_000);
    let asks = claude.tick(2_000).lines_to_write.concat();
    assert!(asks.contains("mcp_status"), "{asks}");
    let sent = claude.stdout_line(&is("connected")).lines_to_write.concat();
    assert!(sent.contains(r#""go""#), "{sent}");
    for state in ["failed", "disabled", "needs-auth"] {
        let step = begun().stdout_line(&is(state));
        assert!(step.lines_to_write.is_empty() && step.request_signal_interrupt);
        assert!(format!("{step:?}").contains("it broke"), "{step:?}");
    }
    let mut claude = begun();
    claude.tick(1_000);
    let step = claude.tick(62_000);
    assert!(format!("{step:?}").contains("never came"), "{step:?}");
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
