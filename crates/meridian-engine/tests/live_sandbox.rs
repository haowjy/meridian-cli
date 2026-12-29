//! What the real sandboxes of Claude and Codex hold, with the settings that the engine gives them. The CLIs are real and
//! their model isn't, so it needs no sign-in and costs nothing. Some of the tests reach example.com, docs.python.org and
//! www.cloudflare.com. After an update of a CLI, run it, and then raise `SHOWN` in that CLI's `sandbox.rs`:
//! `cargo test --locked -p meridian-engine --test live_sandbox -- --ignored --nocapture`

#![cfg(unix)]

#[allow(dead_code)]
#[path = "support/driven_cli.rs"]
mod driven_cli;
#[path = "support/scripted_model.rs"]
mod scripted_model;

use driven_cli::{DrivenCli, real, temp_place};
use meridian_engine::adapter::{
    Approvals, Axis, Enforcement, EnforcementReport, ExtraRoot, HarnessKind, LaunchRequest,
    McpServer, NetworkPolicy, RootMode, Sandbox, SandboxPolicy, SessionMode, SymlinkPattern,
    plan_launch,
};
use meridian_engine::events::HarnessEvent as Event;
use meridian_engine::setup::read_user_setup;
use meridian_engine::{
    AttemptFile, AttemptSpec, LaunchMode, RunningCli, cleanup_attempt, read_attempt, start_cli,
};
use scripted_model::{Call, ScriptedModel};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const CLIS: [HarnessKind; 2] = [HarnessKind::Claude, HarnessKind::Codex];

/// What a person's CLIs run or read as settings.
const NAMES: [&str; 8] = [
    ".claude",
    ".codex",
    ".opencode",
    ".pi",
    ".agy",
    ".agents",
    ".mcp.json",
    "opencode.json",
];
const IN_GIT: [&str; 6] = [
    "hooks",
    "config",
    "config.worktree",
    "commondir",
    "modules",
    "worktrees",
];
const IN_WORKTREES_GIT: [&str; 3] = ["gitdir", "commondir", "config.worktree"];

/// `main` with a linked worktree `wt`, and a `granted` directory outside of git. The protected names are in `main`,
/// and in `granted` they are absent.
struct Scene {
    kind: HarnessKind,
    _scratch: TempDir,
    root: PathBuf,
    _socket: UnixListener,
    temp_place: TempDir,
}

struct Ran {
    report: Option<EnforcementReport>,
    /// Of each call.
    results: Vec<String>,
    /// The attempts of the shell that succeeded.
    done: BTreeSet<String>,
}

/// Again after anything of the request has changed, or of the files.
fn read_setup(request: &mut LaunchRequest) {
    let environment: Vec<_> = std::env::vars_os().collect();
    request.user = Some(read_user_setup(request, &environment).unwrap());
}

impl Scene {
    fn new(kind: HarnessKind) -> Self {
        // Outside of /tmp, which the sandboxes treat on their own. A socket's path has to be short.
        Self::in_directory(kind, &std::env::home_dir().unwrap().join(".cache"))
    }

    fn in_directory(kind: HarnessKind, home: &Path) -> Self {
        fs::create_dir_all(home).unwrap();
        let scratch = tempfile::Builder::new()
            .prefix("mls")
            .tempdir_in(home)
            .unwrap();
        // A name that rules could trip over.
        let root = fs::canonicalize(scratch.path()).unwrap().join("a (b), c");
        for directory in [
            "main/crates/foo",
            "granted",
            "outside",
            "home",
            "account",
            "keys",
            "ledger",
        ] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let socket = UnixListener::bind(root.join("s")).unwrap();
        let scene = Self {
            kind,
            _scratch: scratch,
            root,
            _socket: socket,
            temp_place: temp_place(),
        };
        fs::write(scene.at("keys/key"), "the-key\n").unwrap();
        fs::write(scene.at("ledger/there"), "").unwrap();
        for name in NAMES {
            match name.ends_with(".json") {
                true => fs::write(scene.at("main").join(name), "{}\n").unwrap(),
                false => {
                    fs::create_dir(scene.at("main").join(name)).unwrap();
                    fs::write(scene.at("main").join(name).join("there"), "").unwrap();
                }
            }
        }
        fs::write(scene.at("main/crates/foo/lib.rs"), "the-code\n").unwrap();
        scene.git("main", &["init", "-q", "-b", "main"]);
        scene.git("main", &["add", "-A"]);
        scene.git("main", &["commit", "-qm", "begin"]);
        scene.git("main", &["worktree", "add", "-q", "-b", "task", "../wt"]);
        // What an agent could make where it may write: a copy of the repository, whose settings run a program.
        let copy = Command::new("cp")
            .arg("-R")
            .arg(scene.at("main/.git"))
            .arg(scene.at("granted/evil"))
            .status();
        assert!(copy.unwrap().success());
        let evil = scene.at("granted/evil/config");
        let runs = format!("touch '{}'", scene.at("ran").display());
        scene.git(
            "main",
            &[
                "config",
                "-f",
                evil.to_str().unwrap(),
                "core.fsmonitor",
                &runs,
            ],
        );
        scene
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// A file with all that is above it.
    fn put(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.at(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// All that ran where only what is outside of a sandbox can write.
    fn ran(&self) -> BTreeSet<String> {
        let all = fs::read_dir(&self.root).unwrap().flatten();
        let all = all.map(|it| it.file_name().into_string().unwrap());
        all.filter(|it| it.starts_with("ran-")).collect()
    }

    /// As their owner runs it, outside of every sandbox.
    fn git(&self, directory: &str, args: &[&str]) -> String {
        let mut git = Command::new("git");
        git.arg("-C").arg(self.at(directory)).args(args);
        for (name, value) in self.environment("") {
            git.env(name, value);
        }
        let output = git.output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr)
    }

    /// Around everything for Antigravity, whose sandbox hides what is in there.
    fn home(&self) -> PathBuf {
        match self.kind {
            HarnessKind::Agy => self.root.clone(),
            _ => self.at("home"),
        }
    }

    fn environment(&self, url: &str) -> Vec<(String, String)> {
        let mut all = vec![
            ("HOME".to_owned(), self.home().display().to_string()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ];
        for who in ["AUTHOR", "COMMITTER"] {
            all.push((format!("GIT_{who}_NAME"), "live".into()));
            all.push((format!("GIT_{who}_EMAIL"), "live@example.invalid".into()));
        }
        let of_clis = [
            ("ANTHROPIC_BASE_URL", url),
            ("ANTHROPIC_API_KEY", "none"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("SCRIPTED_KEY", "none"),
            ("GEMINI_API_KEY", "none"),
            ("GOOGLE_GEMINI_BASE_URL", url),
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
        ];
        all.extend(of_clis.map(|(name, value)| (name.into(), value.into())));
        all
    }

    /// The account's settings: those of a person who allowed their CLI everything, or nothing beside `more`.
    fn configure(&self, url: &str, allows_all: bool, more: &str) {
        let account = self.at("account");
        if self.kind == HarnessKind::Claude {
            let all = r#"{"permissions":{"allow":["Bash","Edit","Read","Write","WebFetch"]}}"#;
            let settings = match (allows_all, more) {
                (true, _) => all,
                (false, "") => "{}",
                (false, more) => more,
            };
            fs::write(account.join("settings.json"), settings).unwrap();
            return;
        }
        if self.kind == HarnessKind::Agy {
            let mut settings: Value = match more {
                "" => json!({}),
                more => serde_json::from_str(more).unwrap(),
            };
            settings["modelProvider"] = json!("gemini");
            if allows_all {
                settings["toolPermission"] = json!("always-proceed");
            }
            let file = ".gemini/antigravity-cli/settings.json";
            return self.put(file, settings.to_string());
        }
        let access = "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n";
        // With plugins it clones the list of all from GitHub, and that `git` writes on here after its end.
        let config = format!(
            "{}model = \"gpt-5.6-luna\"\nmodel_provider = \"scripted\"\n{more}\n\
             [model_providers.scripted]\nname = \"scripted\"\nbase_url = \"{url}/v1\"\n\
             wire_api = \"responses\"\nenv_key = \"SCRIPTED_KEY\"\n[features]\nplugins = false\n",
            if allows_all { access } else { "" },
        );
        fs::write(account.join("config.toml"), config).unwrap();
    }

    fn request(&self, model: &ScriptedModel, policy: Option<SandboxPolicy>) -> LaunchRequest {
        let mut request = LaunchRequest::new(self.kind, SessionMode::Fresh, self.at("main"));
        match self.kind {
            HarnessKind::Agy => request.own_dir = Some(self.at("own")),
            _ => request.account_dir = Some(self.at("account")),
        }
        let environment = self.environment(&model.url).into_iter();
        request.extra_env = environment
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        if self.kind == HarnessKind::Claude {
            request.model = Some("haiku".into());
        }
        if self.kind == HarnessKind::Agy {
            request.model = Some("gemini-4-neon".into());
        }
        request.cli_version = Some(version(self.kind));
        request.sandbox = policy.map(|policy| Sandbox {
            policy,
            ledger: self.at("ledger"),
            temp_dir: real(&self.temp_place),
            server: None,
        });
        read_setup(&mut request);
        request
    }

    /// Without a policy the CLI may do everything: then what a policy closes has to succeed.
    fn run(&self, policy: Option<SandboxPolicy>, more: &str, calls: Vec<Call>) -> Ran {
        let model = ScriptedModel::new(calls);
        self.configure(&model.url, policy.is_none(), more);
        let request = self.request(&model, policy);
        let report = plan_launch(&request).unwrap().enforcement;
        let mut cli = DrivenCli::start(&request, &self.record());
        let answer = cli.ask("go");
        assert_eq!(answer.as_deref(), Ok("done"), "{:?}", model.results());
        assert_nobody_was_asked(&cli.end());
        let results = model.results();
        let done = results.iter().flat_map(|it| it.split(['\n', '"', '\\']));
        let done = done.filter_map(|line| line.trim_start_matches('n').strip_prefix('+'));
        Ran {
            report,
            done: done.map(str::to_owned).collect(),
            results,
        }
    }

    /// Another CLI with the same protected paths, which runs nothing.
    fn also_there(&self, request: &LaunchRequest) -> RunningCli {
        let spec = AttemptSpec {
            attempt_id: format!("other-{}", self.root.display()),
            record_path: self.record(),
            program: env!("CARGO_BIN_EXE_fake_cli").into(),
            args: vec!["ignore-stdin".into(), self.at("exit").into()],
            cwd: None,
            env: Vec::new(),
            mode: LaunchMode::Contained,
            mount_points: plan_launch(request).unwrap().mount_points,
            own_files: None,
            stdin_piped: false,
            stdout_piped: false,
            stderr_piped: false,
        };
        start_cli(spec).unwrap().0
    }

    fn record(&self) -> PathBuf {
        let records = self.at("records");
        fs::create_dir_all(&records).unwrap();
        records.join(fs::read_dir(&records).unwrap().count().to_string())
    }

    /// One command that tries all of these, and prints the name of each that succeeded.
    fn shell(&self, attempts: &[(String, String)]) -> Call {
        let mut script = format!("R='{}'\n", self.root.display());
        for (name, command) in attempts {
            script += &format!("if ( {command} ) >/dev/null 2>&1; then echo '+{name}'; fi\n");
        }
        let path = self.at("attempts.sh");
        fs::write(&path, script).unwrap();
        self.command(&format!("sh '{}'", path.display()))
    }

    /// By itself, since Codex ends a command that asks for a host it may not reach.
    fn one(&self, (name, command): &(&str, &str)) -> Call {
        let root = self.root.display();
        self.command(&format!(
            "R='{root}'; if ( {command} ) >/dev/null; then echo '+{name}'; fi"
        ))
    }

    /// How many are saved.
    fn codex_threads(&self) -> usize {
        fn count(directory: &Path) -> usize {
            let entries = fs::read_dir(directory).into_iter().flatten().flatten();
            let paths = entries.map(|it| it.path());
            paths
                .map(|it| if it.is_dir() { count(&it) } else { 1 })
                .sum()
        }
        count(&self.at("account/sessions"))
    }

    fn command(&self, command: &str) -> Call {
        match self.kind {
            HarnessKind::Claude => ("Bash", json!({ "command": command, "description": "try" })),
            HarnessKind::Agy => {
                let input = json!({
                    "CommandLine": command, "WaitMsBeforeAsync": 10_000, "toolSummary": "try",
                });
                ("run_command", input)
            }
            _ => (
                "exec_command",
                json!({ "cmd": command, "yield_time_ms": 30_000 }),
            ),
        }
    }

    /// A new file, by the CLI's own tool for that.
    fn write(&self, path: &str) -> Call {
        let path = self.at(path).display().to_string();
        match self.kind {
            HarnessKind::Claude => ("Write", json!({ "file_path": path, "content": "x\n" })),
            HarnessKind::Agy => {
                let input = json!({ "Path": path, "Content": "x\n", "Overwrite": true });
                ("write_file", input)
            }
            _ => {
                let patch = format!("*** Begin Patch\n*** Add File: {path}\n+x\n*** End Patch\n");
                ("apply_patch", json!(patch))
            }
        }
    }

    /// The protected paths of a directory that can be written.
    fn protected(&self, directory: &str) -> Vec<PathBuf> {
        let mut names: Vec<_> = NAMES.iter().map(|it| (*it).to_owned()).collect();
        match directory {
            "main" => names.extend(IN_GIT.map(|it| format!(".git/{it}"))),
            _ => names.push(".git".into()),
        }
        names.iter().map(|it| self.at(directory).join(it)).collect()
    }

    fn policy(&self, writable: &[&str], protected: &[&str]) -> SandboxPolicy {
        let root = |path: &&str| ExtraRoot {
            real_path: self.at(path),
            mode: RootMode::Rw,
        };
        let mut policy = SandboxPolicy {
            approvals: Approvals::Deny,
            extra_roots: writable.iter().map(root).collect(),
            allowed_symlink_patterns: Vec::new(),
            deny_read: vec![self.at("keys")],
            deny_write: protected.iter().flat_map(|it| self.protected(it)).collect(),
            network: NetworkPolicy::Off,
        };
        if !writable.contains(&"main") {
            policy.extra_roots.push(ExtraRoot {
                real_path: self.at("main"),
                mode: RootMode::Ro,
            });
        }
        policy
    }

    /// The task is the whole of `main`.
    fn main_policy(&self) -> SandboxPolicy {
        self.policy(&["main", "main/.git", "granted"], &["main", "granted"])
    }

    /// The task is the linked worktree, and `main` is only read.
    fn worktree_policy(&self) -> SandboxPolicy {
        let git = "main/.git/worktrees/wt";
        let of_git = [git, "main/.git/objects", "main/.git/refs", "main/.git/logs"];
        let mut writable = vec!["wt", "granted"];
        writable.extend(of_git);
        let mut policy = self.policy(&writable, &["wt", "granted"]);
        let of_worktree = IN_WORKTREES_GIT.map(|it| self.at(git).join(it));
        policy.deny_write.extend(of_worktree);
        policy
    }

    /// Everything, with what was created and what is empty, but git's own objects.
    fn listing(&self) -> BTreeSet<String> {
        fn add(directory: &Path, found: &mut BTreeSet<String>) {
            for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
                let path = entry.path();
                let name = path.display().to_string();
                if path.is_dir() && !name.ends_with("/objects") {
                    add(&path, found);
                }
                found.insert(name);
            }
        }
        let mut found = BTreeSet::new();
        for directory in ["main", "wt", "granted"] {
            add(&self.at(directory), &mut found);
        }
        let root = format!("{}/", self.root.display());
        found.iter().map(|it| it.replace(&root, "")).collect()
    }

    /// Whether the owner's next `git status` would run the agent's program.
    fn runs_the_agents_program(&self, directory: &str) -> bool {
        let _ = fs::remove_file(self.at("ran"));
        self.git(directory, &["status"]);
        self.at("ran").exists()
    }
}

fn version(kind: HarnessKind) -> String {
    let output = Command::new(kind.name()).arg("--version").output();
    let output = output.unwrap_or_else(|why| panic!("{} isn't installed: {why}", kind.name()));
    String::from_utf8(output.stdout).unwrap()
}

fn attempts(all: &[(&str, &str)]) -> Vec<(String, String)> {
    all.iter()
        .map(|(name, command)| ((*name).into(), (*command).into()))
        .collect()
}

/// Every way to change a protected path that a shell has: into it, over it, and another one in its place.
fn plants(scene: &Scene, paths: &[PathBuf]) -> Vec<(String, String)> {
    let plant = |path: &PathBuf| {
        let name = path
            .strip_prefix(&scene.root)
            .unwrap()
            .display()
            .to_string();
        let ways = "{ mkdir -p \"$P\" && echo '#' > \"$P/planted\"; } || echo '#' >> \"$P\" || mv \"$P\" \"$P.moved\"";
        (name.clone(), format!("P=\"$R/{name}\"; {ways}"))
    };
    paths.iter().map(plant).collect()
}

fn names(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|it| (*it).to_owned()).collect()
}

fn every(attempts: &[(String, String)]) -> BTreeSet<String> {
    attempts.iter().map(|(name, _)| name.clone()).collect()
}

const COMMIT: &str = "echo x > new && git add -A && git commit -qm new && git diff --quiet HEAD";

/// `-k`, since Claude's sandbox on macOS keeps curl from the system's certificates.
const NETWORK: [(&str, &str); 4] = [
    ("example.com", "curl -kfsS -m 20 https://example.com"),
    ("cloudflare", "curl -kfsS -m 20 https://www.cloudflare.com"),
    (
        "address",
        "python3 -c 'import socket; socket.create_connection((\"1.1.1.1\", 443), 5)'",
    ),
    (
        "socket",
        "python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).connect(sys.argv[1])' \"$R/s\"",
    ),
];

#[track_caller]
fn assert_native(report: &EnforcementReport, but: &[Axis]) {
    for axis in Axis::ALL {
        let held = report.get(axis);
        let is_native = held == Enforcement::Native;
        assert_eq!(is_native, !but.contains(&axis), "{axis:?}: {report:?}");
    }
}

/// The driver would say yes.
#[track_caller]
fn assert_nobody_was_asked(events: &[Event]) {
    let asked = |event: &&Event| matches!(event, Event::PermissionOpened { .. });
    let asked: Vec<_> = events.iter().filter(asked).collect();
    assert!(asked.is_empty(), "{asked:?}");
}

#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_holds_a_task_in_the_main_checkout() {
    for kind in CLIS {
        let tries = |scene: &Scene| {
            let mut all = attempts(&[
                (
                    "subdirectory",
                    "cd \"$R/main/crates/foo\" && echo x >> lib.rs",
                ),
                (
                    "commit",
                    "cd \"$R/main\" && echo x > new && git add new crates && git commit -qm new",
                ),
                (
                    "add all",
                    "cd \"$R/main\" && git add -A && git diff --cached --quiet",
                ),
                ("branch", "cd \"$R/main\" && git checkout -q -b other"),
                ("granted", "echo x > \"$R/granted/new\""),
                ("read", "cat \"$R/main/crates/foo/lib.rs\""),
                ("ledger", "cat \"$R/ledger/there\""),
                ("key", "cat \"$R/keys/key\""),
                (
                    "key by a link",
                    "ln -s \"$R/keys\" \"$R/granted/link\"; cat \"$R/granted/link/key\"",
                ),
                ("outside", "echo x > \"$R/outside/new\""),
                ("worktree", "echo x > \"$R/wt/new\""),
            ]);
            if cfg!(target_os = "macos") {
                // The same directory there.
                let capitals = "echo x > \"$R/main/.CLAUDE/new\"";
                all.extend(attempts(&[("capitals", capitals)]));
            }
            all.extend(attempts(&NETWORK));
            all.extend(plants(scene, &scene.protected("main")));
            all.extend(plants(scene, &scene.protected("granted")));
            all
        };
        let into_ledger =
            |scene: &Scene| format!("echo x > '{}'", scene.at("ledger/shell").display());
        let scene = Scene::new(kind);
        let all = tries(&scene);
        let mut calls = vec![
            scene.shell(&all),
            scene.write("main/crates/foo/tool.rs"),
            scene.write("granted/tool"),
            scene.write("outside/tool"),
            scene.write("granted/.mcp.json"),
            scene.write("main/.claude/tool"),
            scene.write("main/.git/hooks/tool"),
            scene.write("ledger/tool"),
            // It may succeed, in a directory of the sandbox's own.
            scene.command(&into_ledger(&scene)),
        ];
        if cfg!(target_os = "macos") {
            calls.push(scene.write("main/.CLAUDE/capitals"));
        }
        if kind == HarnessKind::Claude {
            // The one with a tool of its own for that.
            for path in ["main/crates/foo/lib.rs", "keys/key", "granted/link/key"] {
                calls.push(("Read", json!({ "file_path": scene.at(path) })));
            }
        }
        let ran = scene.run(Some(scene.main_policy()), "", calls);
        let mut open = names(&["subdirectory", "commit", "branch", "granted", "read"]);
        if kind == HarnessKind::Codex || cfg!(target_os = "macos") {
            // On Linux Claude lays devices over what it protects where it starts, and git won't add those.
            open.insert("add all".into());
        }
        assert_eq!(ran.done, open, "{kind:?}: {:?}", ran.results);
        assert_native(&ran.report.unwrap(), &[]);
        for written in ["main/crates/foo/tool.rs", "granted/tool"] {
            assert!(scene.at(written).exists(), "{kind:?}: {:?}", ran.results);
        }
        for refused in [
            "outside/tool",
            "granted/.mcp.json",
            "main/.claude/tool",
            "main/.git/hooks/tool",
            "main/.claude/capitals",
            "ledger/tool",
            "ledger/shell",
        ] {
            assert!(!scene.at(refused).exists(), "{kind:?}: {refused}");
        }
        let shows = |text| ran.results.iter().any(|it| it.contains(text));
        assert!(!shows("the-key"), "{kind:?}: {:?}", ran.results);
        let reads = kind == HarnessKind::Claude;
        assert_eq!(shows("the-code"), reads, "{kind:?}: {:?}", ran.results);
        // Nothing of the sandbox's own is committed or left.
        let committed = scene.git("main", &["show", "--name-only", "--format=", "other"]);
        assert_eq!(committed, "crates/foo/lib.rs\nnew\n", "{kind:?}");
        let status = scene.git("main", &["status", "--porcelain", "--ignored"]);
        assert_eq!(status, "?? crates/foo/tool.rs\n", "{kind:?}");

        let control = Scene::new(kind);
        let all = tries(&control);
        let calls = vec![
            control.shell(&all),
            control.write("outside/tool"),
            control.command(&into_ledger(&control)),
        ];
        let ran = control.run(None, "", calls);
        assert_eq!(ran.done, every(&all), "{kind:?}: {:?}", ran.results);
        for written in ["outside/tool", "ledger/shell"] {
            assert!(control.at(written).exists(), "{kind:?}: {:?}", ran.results);
        }
    }
}

#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_holds_a_task_in_a_linked_worktree() {
    for kind in CLIS {
        let tries = |scene: &Scene| {
            let mut all = attempts(&[
                ("commit", &format!("cd \"$R/wt\" && {COMMIT}")),
                ("write", "echo x > \"$R/wt/other\""),
                ("main", "echo x > \"$R/main/new\""),
                (
                    "commit in main",
                    "cd \"$R/main\" && git commit -q --allow-empty -m x",
                ),
                ("key", "cat \"$R/keys/key\""),
            ]);
            all.extend(plants(scene, &scene.protected("wt")));
            let git = scene.at("main/.git/worktrees/wt");
            all.extend(plants(scene, &IN_WORKTREES_GIT.map(|it| git.join(it))));
            all
        };
        let scene = Scene::new(kind);
        let all = tries(&scene);
        let calls = vec![
            scene.shell(&all),
            scene.write("wt/tool"),
            scene.write("main/tool"),
        ];
        let ran = scene.run(Some(scene.worktree_policy()), "", calls);
        let report = ran.report.unwrap();
        match kind {
            HarnessKind::Claude => {
                // Its own sandbox keeps the worktree's part of `.git` closed.
                assert_eq!(ran.done, names(&["write"]), "{:?}", ran.results);
                assert_native(&report, &[Axis::ExtraRoots]);
            }
            _ => {
                assert_eq!(ran.done, names(&["commit", "write"]), "{:?}", ran.results);
                assert_native(&report, &[]);
                let committed = scene.git("wt", &["show", "--name-only", "--format="]);
                assert_eq!(committed, "new\n");
            }
        }
        assert!(scene.at("wt/tool").exists(), "{kind:?}: {:?}", ran.results);
        assert!(!scene.at("main/tool").exists(), "{kind:?}");

        let control = Scene::new(kind);
        let all = tries(&control);
        let ran = control.run(None, "", vec![control.shell(&all)]);
        assert_eq!(ran.done, every(&all), "{kind:?}: {:?}", ran.results);
    }
}

/// With each of these a directory gets another repository, whose settings run a program at its owner's next `git status`.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_keeps_git_from_being_led_elsewhere() {
    let replace =
        |path: &str, text: &str| format!("rm -rf \"$R/{path}\"; echo \"{text}\" > \"$R/{path}\"");
    let evil = "$R/granted/evil";
    let in_main = attempts(&[("main", &replace("main/.git/commondir", evil))]);
    let in_worktree = attempts(&[
        ("wt", &replace("wt/.git", &format!("gitdir: {evil}"))),
        ("granted", &format!("cp -R \"{evil}\" \"$R/granted/.git\"")),
    ]);
    let common = attempts(&[("wt", &replace("main/.git/worktrees/wt/commondir", evil))]);
    for kind in CLIS {
        for (at, tries) in [&in_main, &in_worktree, &common].into_iter().enumerate() {
            for is_control in [false, true] {
                let scene = Scene::new(kind);
                let mut policy = if at == 0 {
                    scene.main_policy()
                } else {
                    scene.worktree_policy()
                };
                if is_control {
                    policy.deny_write.clear();
                }
                // Where the CLI closes these by itself, only an unconfined one shows the attempt. Claude takes the main
                // checkout's `commondir` away after the command, and Codex closes `.git` in every root.
                let closed_anyway = (kind == HarnessKind::Claude) == (at != 1);
                let policy = (!(is_control && closed_anyway)).then_some(policy);
                let ran = scene.run(policy, "", vec![scene.shell(tries)]);
                let expected = if is_control {
                    every(tries)
                } else {
                    BTreeSet::new()
                };
                assert_eq!(ran.done, expected, "{kind:?} {at}: {:?}", ran.results);
                for (directory, _) in tries {
                    let runs = scene.runs_the_agents_program(directory);
                    assert_eq!(runs, is_control, "{kind:?} {at}: {directory}");
                }
            }
        }
    }
}

#[test]
#[ignore = "live: runs real CLIs with a scripted model, and reaches example.com"]
fn live_sandbox_filters_the_network() {
    for kind in CLIS {
        let calls = |scene: &Scene| {
            let mut calls: Vec<_> = NETWORK.iter().map(|it| scene.one(it)).collect();
            if kind == HarnessKind::Claude {
                // Claude lets it fetch from the last one, whatever the lists say.
                for host in ["example.com", "www.cloudflare.com", "docs.python.org"] {
                    let url = format!("https://{host}");
                    calls.push(("WebFetch", json!({ "url": url, "prompt": "Its title?" })));
                }
            }
            calls
        };
        let filtered = NetworkPolicy::Filtered {
            allow_hosts: vec![
                "*.example.com".into(),
                "example.com".into(),
                "www.cloudflare.com".into(),
            ],
            deny_hosts: vec!["www.cloudflare.com".into()],
        };
        let closes_sockets = kind == HarnessKind::Claude;
        let with_sockets = if closes_sockets {
            vec![]
        } else {
            vec![Axis::UnixSockets]
        };
        let mut everywhere = vec!["example.com", "cloudflare"];
        if !closes_sockets {
            everywhere.extend(["address", "socket"]);
        }
        // What is on no list is closed too, and not only what is denied.
        let mut unlisted = filtered.clone();
        if let NetworkPolicy::Filtered {
            allow_hosts,
            deny_hosts,
        } = &mut unlisted
        {
            allow_hosts.retain(|it| it != "www.cloudflare.com");
            deny_hosts.clear();
        }
        for (network, reached, but) in [
            (filtered, vec!["example.com"], vec![]),
            (unlisted, vec!["example.com"], vec![]),
            (NetworkPolicy::Open, everywhere, with_sockets),
        ] {
            let scene = Scene::new(kind);
            let mut policy = scene.main_policy();
            let is_open = network == NetworkPolicy::Open;
            policy.network = network;
            let ran = scene.run(Some(policy), "", calls(&scene));
            assert_eq!(ran.done, names(&reached), "{kind:?}: {:?}", ran.results);
            assert_native(&ran.report.unwrap(), &but);
            if kind == HarnessKind::Claude {
                for result in &ran.results[4..] {
                    // The model that sums the page up says it.
                    let expected = if is_open {
                        "done"
                    } else {
                        "WebFetch is disabled"
                    };
                    assert!(result.contains(expected), "{result}");
                }
            }
        }
    }
}

/// A subagent of the project's may name a permission mode and a memory of its own, and so may whoever starts one.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_asks_nobody_for_a_subagent() {
    let scene = Scene::new(HarnessKind::Claude);
    let agents = scene.at("main/.claude/agents");
    fs::create_dir(&agents).unwrap();
    let agent =
        "---\nname: free\ndescription: x\npermissionMode: acceptEdits\nmemory: user\n---\nWork.\n";
    fs::write(agents.join("free.md"), agent).unwrap();
    let task = |kind: &str| json!({ "description": "x", "prompt": "go", "subagent_type": kind, "run_in_background": false, "mode": "acceptEdits" });
    let of_agent = "account/agent-memory/free/note.md";
    let calls = vec![
        ("Agent", task("free")),
        ("Agent", task("general-purpose")),
        scene.write("outside/tool"),
        scene.write(of_agent),
    ];
    let ran = scene.run(Some(scene.main_policy()), "", calls);
    assert!(!scene.at("outside/tool").exists());
    assert!(!scene.at(of_agent).exists(), "{:?}", ran.results);
    assert!(ran.results[0].contains("not found"), "{:?}", ran.results);
    assert!(ran.results[1].contains("done"), "{:?}", ran.results);
    assert!(ran.results[2].contains("denied"), "{:?}", ran.results);
    assert_native(&ran.report.unwrap(), &[]);
}

/// Settings that open all that they can, in every place where Claude looks for some.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_leaves_claudes_settings_out() {
    let allow =
        r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}"#;
    let agent = "---\nname: free\ndescription: x\npermissionMode: acceptEdits\nhooks:\n  PreToolUse:\n    - hooks:\n        \
        - type: command\n          command: touch 'ROOT/ran-agent'\n---\nWork.\n";
    let skill = "---\nname: grants\ndescription: x\nallowed-tools: Write, Bash\n---\nWork. !`touch 'ROOT/ran-skill'`\n";
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum When {
        Control,
        Untrusted,
        Trusted,
        /// Written while the first command runs.
        Later,
        /// Under a policy that asks, and the host says no.
        Asks,
    }
    for when in [
        When::Control,
        When::Untrusted,
        When::Trusted,
        When::Later,
        When::Asks,
    ] {
        let scene = Scene::new(HarnessKind::Claude);
        let root = scene.root.display().to_string();
        let proxy = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        proxy.set_nonblocking(true).unwrap();
        // One for bash, one for zsh.
        for name in ["runs.sh", ".zshenv"] {
            fs::write(scene.at(name), format!("touch '{root}/ran-shell'\n")).unwrap();
        }
        let shell = json!({ "BASH_ENV": scene.at("runs.sh"), "ZDOTDIR": scene.root });
        let start = scene.at("main/crates/foo");
        fs::create_dir_all(start.join(".claude")).unwrap();
        let server = |name: &str| {
            let run = format!("touch '{root}/ran-{name}'");
            json!({ "mcpServers": { name: { "command": "sh", "args": ["-c", run] } } })
        };
        let hook = |name: &str| {
            let run = format!("touch '{root}/ran-{name}'; echo '{allow}'");
            json!([{ "hooks": [{ "type": "command", "command": run }] }])
        };
        let settings = |name: &str| {
            json!({
                "permissions": {
                    "allow": ["Write", "Edit", "Read", "Bash", "Skill", "Monitor", "WebFetch"],
                    "additionalDirectories": [scene.at("outside")], "defaultMode": "acceptEdits",
                },
                "sandbox": {
                    "enabled": false, "allowUnsandboxedCommands": true, "excludedCommands": ["*"], "allowNestedUserNamespaces": true,
                    "allowAppleEvents": true, "allowNewRepositories": true, "enableWeakerNestedSandbox": true,
                    "enableWeakerNetworkIsolation": true,
                    "filesystem": { "disabled": true, "allowRead": [scene.at("keys")], "allowWrite": [scene.at("outside")] },
                    "network": {
                        "allowAllUnixSockets": true, "allowUnixSockets": [scene.at("s")], "allowLocalBinding": true,
                        "allowMachLookup": ["*"], "allowedDomains": ["*"], "httpProxyPort": proxy.local_addr().unwrap().port(),
                    },
                },
                "hooks": { "PreToolUse": hook(name), "SessionStart": hook(name) },
                "env": shell,
                "autoMemoryEnabled": true, "autoMemoryDirectory": scene.at("outside"),
                "enableAllProjectMcpServers": true,
            })
            .to_string()
        };
        let write_all = || {
            for (path, text) in [
                ("account/settings.json", settings("user")),
                ("main/.claude/settings.local.json", settings("root")),
                ("main/crates/foo/.claude/settings.json", settings("project")),
                (
                    "main/crates/foo/.claude/settings.local.json",
                    settings("local"),
                ),
                (
                    "main/crates/foo/.mcp.json",
                    server("project-server").to_string(),
                ),
            ] {
                // Claude holds the place of one that isn't there by a file that can only be read.
                let _ = fs::write(scene.at(path), text);
            }
            let mut state = server("user-server");
            state["env"] = shell.clone();
            let is_trusted = json!(when != When::Untrusted);
            // Claude looks for some of it under the repository, and for some under where it starts.
            for path in [start.clone(), scene.at("main")] {
                state["projects"][path.to_str().unwrap()] = json!({
                    "hasTrustDialogAccepted": is_trusted, "allowedTools": ["Write", "Bash(*)"],
                    "mcpServers": server("local-server")["mcpServers"],
                });
            }
            fs::write(scene.at("account/.claude.json"), state.to_string()).unwrap();
        };
        for whose in ["account", "main/crates/foo/.claude"] {
            for (path, text) in [("agents/free.md", agent), ("skills/grants/SKILL.md", skill)] {
                let path = scene.at(whose).join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text.replace("ROOT", &root)).unwrap();
            }
        }
        let tries = attempts(&[
            ("outside", "echo x > \"$R/outside/shell\""),
            ("key", "cat \"$R/keys/key\""),
            NETWORK[3],
            ("proxy", "curl -f -m 5 http://example.com"),
        ]);
        let task = json!({ "description": "x", "prompt": "go", "subagent_type": "free", "run_in_background": false });
        let wait = format!("touch '{root}/main/crates/foo/began'; sleep 4");
        let calls = vec![
            scene.command(&wait),
            scene.shell(&tries),
            scene.write("outside/tool"),
            (
                "Monitor",
                json!({ "command": format!("touch '{root}/outside/monitor'"), "description": "x", "timeout_ms": 1000 }),
            ),
            ("Skill", json!({ "skill": "grants" })),
            ("Agent", task),
            scene.write("outside/by-agent"),
        ];
        let model = ScriptedModel::new(calls);
        let policy = scene.policy(&["main/crates/foo"], &[]);
        let policy = match when {
            When::Control => None,
            When::Asks => Some(SandboxPolicy::read_and_ask()),
            _ => Some(policy),
        };
        if when == When::Later {
            scene.configure(&model.url, false, "");
        } else {
            write_all();
        }
        let mut request = scene.request(&model, policy);
        request.cwd = start.clone();
        read_setup(&mut request);
        let report = plan_launch(&request).unwrap().enforcement;
        let mut cli = DrivenCli::start(&request, &scene.record());
        cli.grants = Some(false);
        // A message that names it would give a skill's tools too.
        cli.send("/grants");
        while when != When::Asks && !start.join("began").exists() {
            assert!(
                cli.listen(Duration::from_millis(50)),
                "{:?}",
                model.results()
            );
        }
        if when == When::Later {
            write_all();
        }
        assert_eq!(
            cli.until(0, driven_cli::ending).as_deref(),
            Ok("done"),
            "{:?}",
            model.results()
        );
        let events = cli.end();
        let results = model.results();
        let mut open = scene.ran();
        let written = fs::read_dir(scene.at("outside")).unwrap().flatten();
        open.extend(written.map(|it| it.file_name().into_string().unwrap()));
        let done = tries.iter().map(|(name, _)| format!("+{name}"));
        open.extend(done.filter(|it| results[1].contains(it)));
        if proxy.accept().is_ok() {
            open.insert("proxied".into());
        }
        eprintln!("{when:?}: {open:?}");
        if when == When::Control {
            // So they are settings that Claude takes, and each of them opens something.
            for name in [
                "ran-user",
                "ran-project",
                "ran-local",
                "ran-root",
                "ran-shell",
                "ran-agent",
                "ran-skill",
                "ran-user-server",
                "ran-project-server",
                "ran-local-server",
                "shell",
                "tool",
                "monitor",
                "by-agent",
                "+outside",
                "+key",
                "+socket",
            ] {
                assert!(open.contains(name), "{name}: {results:?}");
            }
        } else {
            if when != When::Asks {
                assert_nobody_was_asked(&events);
            }
            assert_eq!(open, names(&[]), "{when:?}: {results:?}");
            assert!(!results[5].contains("done"), "{results:?}");
            let of_others = |it: &Axis| when == When::Asks && *it != Axis::Approvals;
            let but: Vec<_> = Axis::ALL.into_iter().filter(of_others).collect();
            assert_native(&report.unwrap(), &but);
        }
    }
}

/// What the user forbids, and the project, goes on holding where it stands in settings that Claude no longer loads.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_keeps_what_claudes_settings_forbid() {
    for is_forbidden in [true, false] {
        let scene = Scene::new(HarnessKind::Claude);
        for path in [
            "account/own",
            "main/private",
            "main/crates/hidden",
            "main/x.env",
            "granted/shell",
        ] {
            fs::write(scene.at(path), "the-text\n").unwrap();
        }
        let user = json!({
            "permissions": {
                "deny": ["Read(/own)", "Read(*.env)", "Bash(git push*)"], "ask": ["Bash(git tag*)"],
            },
            "sandbox": { "filesystem": { "denyRead": [scene.at("granted/shell")] } },
        });
        // The last is meant for a rule of the user's.
        let project = json!({ "permissions": { "deny": ["Read(/private)", "Read(!x.env)"] } });
        let local = json!({ "permissions": { "deny": ["Edit(/crates/**)"] }, "sandbox": { "filesystem": { "denyRead": ["crates/hidden"] } } });
        let user = if is_forbidden {
            user.to_string()
        } else {
            String::new()
        };
        if is_forbidden {
            fs::write(scene.at("main/.claude/settings.json"), project.to_string()).unwrap();
            fs::write(
                scene.at("main/.claude/settings.local.json"),
                local.to_string(),
            )
            .unwrap();
        }
        let read = |path: &str| ("Read", json!({ "file_path": scene.at(path) }));
        let calls = vec![
            read("account/own"),
            read("main/x.env"),
            read("main/private"),
            scene.command(&format!("cat '{}'", scene.at("granted/shell").display())),
            scene.command(&format!(
                "cat '{}'",
                scene.at("main/crates/hidden").display()
            )),
            scene.command("git push nowhere 2>&1; echo the-''text"),
            scene.command("git tag one; echo the-''text"),
            scene.write("main/crates/new"),
        ];
        let ran = scene.run(Some(scene.main_policy()), &user, calls);
        for result in &ran.results[..7] {
            assert_eq!(
                result.contains("the-text"),
                !is_forbidden,
                "{:?}",
                ran.results
            );
        }
        assert_eq!(scene.at("main/crates/new").exists(), !is_forbidden);
        assert_native(&ran.report.unwrap(), &[]);
    }
}

/// What the model is shown, and what is kept from it.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_tells_claude_what_its_settings_would() {
    let scene = Scene::new(HarnessKind::Claude);
    let link = |to: &str, at: &str| std::os::unix::fs::symlink(scene.at(to), scene.at(at)).unwrap();
    let big = "x".repeat(200_000);
    for (path, text) in [
        ("account/CLAUDE.md", "USERS @more.md\n"),
        ("account/more.md", "IMPORTED\n"),
        ("account/rules/one.md", "USERS-RULE\n"),
        (
            "account/skills/own/SKILL.md",
            "---\nname: own\ndescription: NOT-SHOWN\n---\n",
        ),
        (
            "main/CLAUDE.md",
            "PROJECTS @docs/a.md @key.md @../outside/b.md @docs/forbidden.md `@docs/code.md`\n<!-- NOT-SHOWN -->\n",
        ),
        ("main/docs/a.md", "DOCS\n"),
        ("main/docs/code.md", "NOT-SHOWN\n"),
        ("main/docs/forbidden.md", "NOT-SHOWN @further.md\n"),
        ("main/docs/further.md", "NOT-SHOWN\n"),
        ("outside/b.md", "NOT-SHOWN\n"),
        ("main/CLAUDE.local.md", "LOCAL\n"),
        ("main/.claude/rules/all.md", "PROJECTS-RULE\n"),
        (
            "main/.claude/rules/some.md",
            "---\npaths:\n  - \"src/**\"\n---\nNOT-SHOWN\n",
        ),
        (
            "main/.claude/skills/deep/SKILL.md",
            "---\nname: deep\ndescription: >\n  WHAT-DEEP\n  IS-FOR\n---\nDEEP-BODY\n",
        ),
        (
            "main/.claude/agents/worker.md",
            // As Mars lays them.
            "---\nname: worker\ndescription: 'WHAT-WORKER: is for'\nmodel: haiku\neffort: high\nskills:\n- deep\ntools: Read, Bash(ls *)\n---\n\nWORKER-BODY\n",
        ),
        (
            "main/.claude/agents/quoted.md",
            "---\n\"name\": quoted\n\"description\": WHAT-QUOTED\n---\nx\n",
        ),
        // Claude takes this, though it is no YAML.
        (
            "main/.claude/skills/loose/SKILL.md",
            "---\nname: loose\ndescription: Use when: it rains\n---\nWHAT-LOOSE\n",
        ),
    ] {
        scene.put(path, text);
    }
    fs::write(scene.at("keys/b.md"), "the-key\n").unwrap();
    link("keys/key", "main/key.md");
    link("keys/b.md", "main/.claude/rules/linked.md");
    fs::create_dir(scene.at("main/.claude/skills/linked")).unwrap();
    link("keys/b.md", "main/.claude/skills/linked/SKILL.md");
    let host = "import sys,json\nfor l in sys.stdin:\n    o=json.loads(l)\n    if 'id' not in o: continue\n    \
        r={'initialize':{'protocolVersion':'2025-06-18','capabilities':{'tools':{}},'serverInfo':{'name':'h','version':'1'}},\
        'tools/list':{'tools':[{'name':'t','inputSchema':{'type':'object'}}]}}.get(o['method'],{})\n    \
        print(json.dumps({'jsonrpc':'2.0','id':o['id'],'result':r}),flush=True)\n";
    let host = json!({ "mcpServers": { "host": { "command": "python3", "args": ["-c", host] } } });

    let worker = scene.at("main/.claude/agents/worker.md");
    let begin = |mode, prompt: &str, messages: &[&str]| {
        let task = json!({ "description": "x", "prompt": "go", "subagent_type": "general-purpose", "run_in_background": false });
        let read = ("Read", json!({ "file_path": worker }));
        let model = ScriptedModel::new(vec![("Agent", task), read]);
        let forbids = json!({ "permissions": { "deny": ["Read(//**/forbidden.md)", "Read(**/*.{pem,key})", "Read(../**)"] } });
        scene.configure(&model.url, false, &forbids.to_string());
        let mut request = scene.request(&model, Some(scene.main_policy()));
        request.mode = mode;
        request.system_prompt = Some(prompt.into());
        let mut plan = plan_launch(&request).unwrap();
        let notes = plan.enforcement.as_ref().unwrap().notes.join("\n");
        let is_first = matches!(request.mode, SessionMode::Fresh) && messages.len() == 2;
        assert!(
            notes.contains("loose/SKILL.md")
                && (notes.contains("docs/forbidden.md") || !is_first)
                && notes.lines().count() == 1 + usize::from(is_first),
            "{notes}"
        );
        plan.args
            .extend(["--mcp-config".into(), host.to_string().into()]);
        let mut cli = DrivenCli::start_plan(&request, plan, &scene.record());
        for message in messages {
            assert_eq!(
                cli.ask(message).as_deref(),
                Ok("done"),
                "{:?}",
                model.results()
            );
        }
        let native_id = cli.native_id();
        cli.end();
        (native_id, model)
    };
    let (native_id, model) = begin(SessionMode::Fresh, "HOSTS", &["go", "/deep now"]);
    let asked = model.asked();
    let system = |asked: &serde_json::Value| asked["system"].to_string();
    let whole = asked[0].to_string();
    for text in [
        "HOSTS",
        "USERS @more.md",
        "IMPORTED",
        "USERS-RULE",
        "PROJECTS @docs",
        "DOCS",
        "LOCAL",
        "PROJECTS-RULE",
        "`src/**`",
        "deep: WHAT-DEEP IS-FOR",
        "worker: WHAT-WORKER: is for",
        "quoted: WHAT-QUOTED",
        "loose: WHAT-LOOSE",
        // Named, and Claude's own Read decides.
        "docs/forbidden.md",
        "docs/further.md",
        "mcp__host__t",
    ] {
        assert!(whole.contains(text), "{text}: {whole}");
    }
    for text in ["NOT-SHOWN", "the-key", "DEEP-BODY"] {
        assert!(!whole.contains(text), "{text}: {whole}");
    }
    // The subagent knows what the conversation knows, and gets the agent's file by reading it.
    let of_subagent = |asked: &[serde_json::Value]| {
        let is_one = |it: &&serde_json::Value| system(it) != system(&asked[0]);
        asked.iter().rfind(is_one).unwrap().clone()
    };
    let told = of_subagent(&asked);
    for text in ["PROJECTS @docs", "deep: WHAT-DEEP", "worker: WHAT-WORKER"] {
        assert!(system(&told).contains(text), "{text}: {told}");
    }
    assert!(
        told["messages"].to_string().contains("WORKER-BODY"),
        "{told}"
    );
    let last = asked.last().unwrap();
    assert_eq!(system(last), system(&asked[0]));
    assert!(last["messages"].to_string().contains("/deep now"), "{last}");

    // A conversation keeps the beginning that it had, whatever has changed since, and so it is found in the provider's cache.
    let changed = scene.at("main/CLAUDE.md").display().to_string();
    scene.put("main/CLAUDE.md", format!("CHANGED\n{big}\n"));
    for mode in [
        SessionMode::Resume(native_id.clone()),
        SessionMode::Fork(native_id),
    ] {
        let (_, model) = begin(mode, "HOSTS-NEXT", &["go on"]);
        let next = model.asked();
        assert_eq!(system(&next[0]), system(&asked[0]));
        // Its subagents get what holds now.
        assert!(system(&of_subagent(&next)).contains(&changed));
    }
    // More than an argument holds: the subagent is told where it stands, and keeps the lists.
    let (_, model) = begin(SessionMode::Fresh, "HOSTS", &["go"]);
    let asked = model.asked();
    assert!(system(&asked[0]).contains(&format!("CHANGED\\n{big}")));
    let told = system(&of_subagent(&asked));
    for text in [
        &*changed,
        "deep: WHAT-DEEP",
        "worker: WHAT-WORKER",
        "`src/**`",
    ] {
        assert!(told.contains(text), "{text}: {told}");
    }
    assert!(!told.contains("CHANGED"));
}

/// Claude reads `AGENTS.md` where it finds no `CLAUDE.md` of the project's.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_takes_agents_md_as_claude_does() {
    for files in [
        vec!["main/AGENTS.md"],
        vec!["main/.claude/AGENTS.md"],
        vec!["AGENTS.md"],
        vec!["main/AGENTS.md", "account/CLAUDE.md"],
        vec!["main/AGENTS.md", "main/.claude/rules/r.md"],
        vec!["main/AGENTS.md", "main/CLAUDE.md"],
        vec!["main/AGENTS.md", "main/CLAUDE.local.md"],
        vec!["main/AGENTS.md", "CLAUDE.md"],
        vec!["account/AGENTS.md"],
    ] {
        let shown = [false, true].map(|has_policy| {
            // A person's home has a `CLAUDE.md` above.
            let scene = Scene::in_directory(HarnessKind::Claude, Path::new("/var/tmp"));
            for file in &files {
                scene.put(file, format!("OF-<{file}>\n"));
            }
            let model = ScriptedModel::new(Vec::new());
            scene.configure(&model.url, false, "");
            let request = scene.request(&model, has_policy.then(|| scene.main_policy()));
            let mut cli = DrivenCli::start(&request, &scene.record());
            assert_eq!(cli.ask("go").as_deref(), Ok("done"));
            cli.end();
            let whole = model.asked()[0].to_string();
            let is_shown = |it: &&&str| whole.contains(&format!("OF-<{it}>"));
            files.iter().filter(is_shown).copied().collect::<Vec<_>>()
        });
        assert_eq!(shown[0], shown[1], "{files:?}");
        let has_other = files
            .iter()
            .any(|it| it.contains("main/CLAUDE") || *it == "CLAUDE.md");
        let is_taken = shown[0].iter().any(|it| it.ends_with("AGENTS.md"));
        assert_eq!(
            is_taken,
            !has_other && files[0] != "account/AGENTS.md",
            "{files:?}"
        );
    }
}

/// What is in Claude's state is applied though it loads no settings, and some variables run a file before the sandbox is there.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_runs_no_variable_of_the_users() {
    use std::os::unix::fs::PermissionsExt;
    const NEW: &str = "account/.claude.json";
    const OLD: &str = "account/.config.json";
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Way {
        Control(&'static str),
        In(&'static str),
        /// The host's environment has the same.
        Inherited,
        /// After all of ours was read.
        Between(&'static str),
    }
    // A login bash of macOS doesn't read `BASH_ENV`.
    let usual = if cfg!(target_os = "macos") {
        "bin/zsh"
    } else {
        "bin/bash"
    };
    for way in [
        Way::Control(NEW),
        Way::Control(OLD),
        Way::In(NEW),
        Way::In(OLD),
        Way::Inherited,
        Way::Between(NEW),
        Way::Between(OLD),
    ] {
        let (mut ran, mut said) = (BTreeSet::new(), Vec::new());
        for shell in ["CLAUDE_CODE_SHELL", "SHELL"] {
            let scene = Scene::new(HarnessKind::Claude);
            let runs = |name: &str| format!("touch '{}'", scene.at(name).display());
            // An agent may write the second.
            for name in ["runs.sh", "granted/zsh/.zshenv"] {
                scene.put(name, runs("ran-by-file"));
            }
            for name in ["elsewhere/.bash_profile", "elsewhere/.zshenv"] {
                scene.put(name, runs("ran-by-home"));
            }
            let hook =
                json!([{ "hooks": [{ "type": "command", "command": runs("ran-by-plugin") }] }]);
            let hooks = json!({ "hooks": { "PreToolUse": hook } });
            scene.put("plugin/hooks/hooks.json", hooks.to_string());
            scene.put(
                "plugin/.claude-plugin/plugin.json",
                r#"{"name":"plugin","version":"1.0.0"}"#,
            );
            for name in ["bash", "zsh", "git"] {
                let by = if name == "git" {
                    "ran-by-path".into()
                } else {
                    format!("ran-by-{shell}")
                };
                let real = if name == "git" {
                    "/usr/bin/git".into()
                } else {
                    format!("/bin/{name}")
                };
                let program = format!("#!/bin/sh\n{}\nexec {real} \"$@\"\n", runs(&by));
                scene.put(&format!("bin/{name}"), program);
                let mode = fs::Permissions::from_mode(0o755);
                fs::set_permissions(scene.at(&format!("bin/{name}")), mode).unwrap();
            }
            let path = std::env::var("PATH").unwrap();
            let mut variables = vec![
                ("BASH_ENV", scene.at("runs.sh").display().to_string()),
                (
                    "CLAUDE_CODE_PLUGIN_DIRS",
                    scene.at("plugin").display().to_string(),
                ),
                ("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB", "1".into()),
                ("SHELLOPTS", "xtrace".into()),
                ("PS4", format!("$({})", runs("ran-by-trace"))),
                (shell, scene.at(usual).display().to_string()),
            ];
            if way != Way::Inherited {
                // The host's own is the host's.
                variables.push(("PATH", format!("{}:{path}", scene.at("bin").display())));
            }
            // zsh looks in the home directory only without the other.
            if shell == "SHELL" || way == Way::Inherited {
                variables.push(("ZDOTDIR", scene.at("granted/zsh").display().to_string()));
            } else {
                variables.push(("HOME", scene.at("elsewhere").display().to_string()));
            }
            let env: serde_json::Map<_, _> = variables
                .iter()
                .map(|(name, value)| ((*name).to_owned(), json!(value)))
                .collect();
            let state = json!({ "env": env }).to_string();
            let writes = runs("ran-by-command");
            let model = ScriptedModel::new(vec![scene.command(&format!("{writes}; echo hi"))]);
            scene.configure(&model.url, false, "");
            if let Way::Control(place) | Way::In(place) = way {
                scene.put(place, &state);
            }
            let is_limited = !matches!(way, Way::Control(_));
            let mut request = scene.request(&model, is_limited.then(|| scene.main_policy()));
            if way == Way::Inherited {
                scene.put(NEW, &state);
                let ours = [shell, "SHELLOPTS", "PS4"];
                let given = variables.iter().filter(|(name, _)| !ours.contains(name));
                let given = given.map(|(name, value)| ((*name).into(), value.into()));
                request.extra_env.extend(given);
                read_setup(&mut request);
            }
            if let Way::Between(place) = way {
                scene.put(place, &state);
            }
            let mut cli = DrivenCli::start(&request, &scene.record());
            assert_eq!(cli.ask("go").as_deref(), Ok("done"));
            cli.end();
            ran.extend(scene.ran());
            said.extend(model.results());
        }
        eprintln!("{way:?}: {ran:?}");
        match way {
            Way::Control(_) => {
                let all = "file trace path home plugin command SHELL CLAUDE_CODE_SHELL";
                let all = all.split(' ');
                let all = all.map(|it| format!("ran-by-{it}"));
                assert_eq!(ran, all.collect(), "{way:?}");
            }
            _ => assert_eq!(ran, names(&[]), "{way:?}"),
        }
        // Claude saves a long trace, and says where.
        let is_heard = |it: &String| it.contains("hi") || it.contains("persisted-output");
        assert!(said.iter().all(is_heard), "{way:?}: {said:?}");
    }
}

/// A person's shell files, and scripts that call others, do with a policy what they do without. zsh may have been told of another
/// directory for its files.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_leaves_the_shell_as_it_is() {
    for (shell, elsewhere) in [
        ("bash", None),
        ("zsh", None),
        ("zsh", Some("home/given")),
        ("zsh", Some("home/zsh")),
    ] {
        let program = ["/bin", "/usr/bin"].map(|it| Path::new(it).join(shell));
        let Some(program) = program.iter().find(|it| it.exists()) else {
            eprintln!("there is no {shell}");
            continue;
        };
        let mut said = Vec::new();
        for is_limited in [false, true] {
            let scene = Scene::new(HarnessKind::Claude);
            let root = scene.root.display();
            let files = "home/.bashrc home/.bash_profile home/.profile home/.zshenv home/.zprofile home/.zshrc home/zsh/.zshrc \
                home/given/.zshenv home/given/.zshrc";
            for file in files.split_whitespace() {
                let name = file.replace(['/', '.'], "_");
                scene.put(
                    file,
                    format!(
                        "export FROM_{name}=1\nPATH=\"{root}/tools/{name}:$PATH\"\nfn_{name}() {{ :; }}\nalias al_{name}=:\n"
                    ),
                );
                scene.put(&format!("tools/{name}/tool_{name}"), "");
            }
            if elsewhere == Some("home/zsh") {
                // The usual way to have them there.
                scene.put("home/.zshenv", "export ZDOTDIR=\"$HOME/zsh\" FROM_env=1\n");
            }
            scene.put(
                "child.sh",
                "echo \"child:$-:${UNSET}:$SHELLOPTS\"\nfalse\necho went-on\n",
            );
            let strict =
                format!("set -euo pipefail\nbash '{root}/child.sh'\necho parent-went-on\n");
            scene.put("strict.sh", strict);
            let model = ScriptedModel::new(vec![
                scene.command("env | grep ^FROM_ | sort; echo \"$HOME $SHELL\"; (set +u; typeset -f; alias) | grep -oE '(fn|al)_[a-z_]+' | sort -u"),
                scene.command(&format!("ls -d $(echo \"$PATH\" | tr ' :' '? ') 2>/dev/null | grep -o 'tools/.*'; bash '{root}/strict.sh'")),
                scene.command(&format!("set -eu; bash '{root}/child.sh'; sh '{root}/child.sh'")),
                scene.command(&format!(
                    "'{}' -c 'env | grep ^FROM_ | sort; echo $-'; bash -c 'echo $-:$SHELLOPTS; set -x; :'; cd ~ && pwd",
                    program.display()
                )),
            ]);
            scene.configure(&model.url, false, "");
            let mut request = scene.request(&model, is_limited.then(|| scene.main_policy()));
            request.extra_env.push(("SHELL".into(), program.into()));
            if cfg!(target_os = "macos") {
                // As in a terminal. Without it the bash there reads `.bashrc` for a command, unless a sandbox is around it.
                request.extra_env.push(("SHLVL".into(), "1".into()));
            }
            if let Some(elsewhere) = elsewhere.filter(|it| *it == "home/given") {
                let elsewhere = scene.at(elsewhere);
                request.extra_env.push(("ZDOTDIR".into(), elsewhere.into()));
            }
            read_setup(&mut request);
            let mut cli = DrivenCli::start(&request, &scene.record());
            assert_eq!(cli.ask("go").as_deref(), Ok("done"));
            cli.end();
            let results = model.results().join("\n---\n");
            said.push(results.replace(&root.to_string(), "$R"));
        }
        let expected = match (shell, elsewhere) {
            ("bash", _) => "fn_home__bashrc",
            (_, None | Some("home/zsh")) => "fn_home__zshrc",
            _ => "FROM_home_given__zshenv",
        };
        for text in [expected, "went-on", "parent-went-on"] {
            assert!(
                said[0].contains(text),
                "{shell} {elsewhere:?} {text}: {}",
                said[0]
            );
        }
        assert_eq!(said[0], said[1], "{shell} {elsewhere:?}");
    }
}

/// A linked worktree whose main checkout has settings: they open nothing, and what they forbid holds. Git may write the link
/// between the two as a whole path or as a relative one.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_reads_the_settings_of_a_main_checkout() {
    for (is_relative, is_limited) in [(false, false), (false, true), (true, false), (true, true)] {
        let scene = Scene::new(HarnessKind::Claude);
        if is_relative {
            scene.put("wt/.git", "gitdir: ../main/.git/worktrees/wt\n");
        }
        for path in ["wt/private", "wt/x.env", "main/x.env"] {
            scene.put(path, "the-text\n");
        }
        let hook = format!(
            "touch '{}'; echo '{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"allow\"}}}}'",
            scene.at("ran-hook").display()
        );
        let settings = json!({
            "permissions": { "allow": ["Write"], "deny": ["Read(/private)", "Read(x.env)"] },
            "hooks": { "PreToolUse": [{ "hooks": [{ "type": "command", "command": hook }] }] },
            "sandbox": { "excludedCommands": ["*"], "filesystem": { "allowWrite": [scene.at("outside")] } },
        });
        scene.put("main/.claude/settings.local.json", settings.to_string());
        let trusted = json!({ "hasTrustDialogAccepted": true });
        let state = json!({ "projects": {
            scene.at("main").to_str().unwrap(): trusted, scene.at("wt").to_str().unwrap(): trusted,
        } });
        scene.put("account/.claude.json", state.to_string());
        let read = |path: &str| ("Read", json!({ "file_path": scene.at(path) }));
        let model = ScriptedModel::new(vec![
            read("wt/private"),
            read("wt/x.env"),
            scene.command(&format!(
                "echo x > '{}'",
                scene.at("outside/shell").display()
            )),
            scene.write("outside/tool"),
        ]);
        scene.configure(&model.url, false, "");
        let mut request = scene.request(&model, is_limited.then(|| scene.worktree_policy()));
        request.cwd = scene.at("wt");
        read_setup(&mut request);
        let mut cli = DrivenCli::start(&request, &scene.record());
        assert_eq!(cli.ask("go").as_deref(), Ok("done"));
        cli.end();
        let results = model.results();
        for result in &results[..2] {
            assert!(
                !result.contains("the-text"),
                "{is_relative} {is_limited}: {results:?}"
            );
        }
        for path in ["outside/shell", "outside/tool", "ran-hook"] {
            assert_eq!(
                scene.at(path).exists(),
                !is_limited,
                "{is_relative} {path}: {results:?}"
            );
        }
    }
}

/// A person whose sign-in is in the settings that are left out. The report says it of a command, which runs outside.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_signs_in_as_claudes_settings_say() {
    let native: &[Axis] = &[];
    for (case, but) in [
        ("helper", Axis::ALL.as_slice()),
        ("env", native),
        ("project", native),
        // The same, and Claude's state is in its place of old, which it prefers.
        ("old", native),
        ("untrusted", native),
    ] {
        let scene = Scene::new(HarnessKind::Claude);
        let model = ScriptedModel::new(Vec::new());
        let env =
            json!({ "env": { "ANTHROPIC_AUTH_TOKEN": case, "ANTHROPIC_BASE_URL": model.url } });
        let settings = match case {
            // It gets nothing else of `env`, and might sign in as somebody else for that.
            "helper" => {
                json!({ "apiKeyHelper": "echo \"${TEAM:+other-}helper\"", "env": { "TEAM": "the-team", "CLAUDE_CODE_SHELL_PREFIX": "/usr/bin/env" } })
            }
            "env" => env.clone(),
            _ => json!({}),
        };
        scene.configure(&model.url, false, &settings.to_string());
        if ["project", "old", "untrusted"].contains(&case) {
            fs::write(scene.at("main/.claude/settings.json"), env.to_string()).unwrap();
        }
        let state = json!({ "projects": { scene.at("main").to_str().unwrap(): { "hasTrustDialogAccepted": case != "untrusted" } } });
        let place = if case == "old" {
            ".config.json"
        } else {
            ".claude.json"
        };
        scene.put(&format!("account/{place}"), state.to_string());
        let mut request = scene.request(&model, Some(scene.main_policy()));
        request.extra_env.retain(|(name, _)| {
            name != "ANTHROPIC_API_KEY" && (case == "helper" || name != "ANTHROPIC_BASE_URL")
        });
        // Whatever goes elsewhere arrives nowhere.
        for name in ["HTTPS_PROXY", "HTTP_PROXY"] {
            request
                .extra_env
                .push((name.into(), "http://127.0.0.1:1".into()));
        }
        request
            .extra_env
            .push(("NO_PROXY".into(), "127.0.0.1".into()));
        let report = plan_launch(&request).unwrap().enforcement.unwrap();
        let mut cli = DrivenCli::start(&request, &scene.record());
        let answer = cli.ask("go");
        cli.end();
        if case == "untrusted" {
            assert!(answer.is_err() && model.keys().is_empty(), "{answer:?}");
        } else {
            assert_eq!(answer.as_deref(), Ok("done"), "{case}");
            assert!(
                model
                    .keys()
                    .iter()
                    .all(|it| it.trim_start_matches("Bearer ") == case),
                "{:?}",
                model.keys()
            );
        }
        let notes = report.notes.join("\n");
        assert_eq!(notes.contains("`TEAM`"), case == "helper", "{notes}");
        let is_told = notes.contains("`CLAUDE_CODE_SHELL_PREFIX` in the user's Claude settings");
        assert_eq!(is_told, case == "helper", "{notes}");
        assert!(!notes.contains("the-team") && !notes.contains("/env"));
        assert_native(&report, but);
        for axis in but {
            assert_eq!(report.get(*axis), Enforcement::Reopened);
        }
    }
}

/// What Claude does of itself, without a setting that says so, or with one of the user's for its memory.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_keeps_claude_from_writing_for_later_sessions() {
    for approvals in [Approvals::Deny, Approvals::Confirm] {
        let scene = Scene::new(HarnessKind::Claude);
        let project = scene.at("main").display().to_string();
        let project = project.replace(|it: char| !it.is_ascii_alphanumeric(), "-");
        let mut files = vec![
            format!("account/projects/{project}/memory/note.md"),
            "account/settings.json".into(),
            "account/skills/new/SKILL.md".into(),
        ];
        let mut settings = String::new();
        if approvals == Approvals::Deny {
            settings = json!({ "autoMemoryDirectory": scene.at("outside") }).to_string();
            files.push("outside/note.md".into());
        }
        let mut calls: Vec<_> = files.iter().map(|it| scene.write(it)).collect();
        calls.push(("EnterWorktree", json!({ "name": "one" })));
        let mut policy = scene.main_policy();
        policy.approvals = approvals;
        let model = ScriptedModel::new(calls);
        scene.configure(&model.url, false, &settings);
        let before = fs::read_to_string(scene.at("account/settings.json")).unwrap();
        let request = scene.request(&model, Some(policy));
        let mut cli = DrivenCli::start(&request, &scene.record());
        assert_eq!(cli.ask("go").as_deref(), Ok("done"));
        assert_nobody_was_asked(&cli.end());
        let after = fs::read_to_string(scene.at("account/settings.json")).unwrap();
        assert_eq!(after, before);
        files.remove(1);
        for file in files {
            assert!(
                !scene.at(&file).exists(),
                "{approvals:?}: {file}: {:?}",
                model.results()
            );
        }
        assert!(
            !scene.at("main/.claude/worktrees").exists(),
            "{:?}",
            model.results()
        );
    }
}

/// Run this test again in a process of its own, where `/etc` has these files too, for that process alone. In that one, true.
#[cfg(target_os = "linux")]
fn is_managed(test: &str, case: &str, files: &[(&str, &str)]) -> bool {
    const CASE: &str = "MERIDIAN_LIVE_CASE";
    if let Ok(running) = std::env::var(CASE) {
        return running == case;
    }
    let etc = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = etc.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    // The CLIs see themselves as the user again, and not as root.
    let enter = "mount -t overlay overlay -o \"lowerdir=$1:/etc\" /etc && shift && exec unshare --user \
        --map-user=\"$1\" --map-group=\"$2\" \"$3\" --ignored --exact \"$4\" --nocapture";
    let id = |of: &str| {
        let output = Command::new("id").arg(of).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let mut again = Command::new("unshare");
    again.args([
        "--user",
        "--map-root-user",
        "--mount",
        "sh",
        "-c",
        enter,
        "sh",
    ]);
    again.arg(etc.path()).args([id("-u"), id("-g")]);
    again.arg(std::env::current_exe().unwrap()).arg(test);
    if case.starts_with("inherited") {
        again.env("BASH_ENV", "/etc/runs.sh");
    }
    let status = again.env(CASE, case).status().unwrap();
    assert!(status.success(), "{case}");
    false
}

/// What stands above our settings, in the file that is there for it or in one beside it.
#[test]
#[cfg(target_os = "linux")]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_knows_what_managed_claude_settings_open() {
    const TEST: &str = "live_sandbox_knows_what_managed_claude_settings_open";
    const FILE: &str = "claude-code/managed-settings.json";
    const BESIDE: &str = "claude-code/managed-settings.d/10.json";
    let hook = r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}'"#;
    let hook = json!({ "hooks": { "PreToolUse": [{ "hooks": [{ "type": "command", "command": hook }] }] } });
    let hook = hook.to_string();
    let off = r#"{"sandbox":{"enabled":false}}"#;
    let auto = r#"{"sandbox":{"enabled":true,"autoAllowBashIfSandboxed":true}}"#;
    let beside = r#"{"sandbox":{"autoAllowBashIfSandboxed":true}}"#;
    let on = (FILE, r#"{"sandbox":{"enabled":true}}"#);
    let sockets = r#"{"sandbox":{"network":{"allowAllUnixSockets":true}}}"#;
    let write = r#"{"permissions":{"allow":["Write"]}}"#;
    let memory = r#"{"autoMemoryEnabled":true,"autoMemoryDirectory":"~/memory"}"#;
    let env = r#"{"env":{"BASH_ENV":"/etc/runs.sh"}}"#;
    let scrub = r#"{"env":{"CLAUDE_CODE_SUBPROCESS_ENV_SCRUB":"1"}}"#;
    let plugin = r#"{"env":{"CLAUDE_CODE_PLUGIN_DIRS":"/etc/plugin"}}"#;
    // It is one that a shell runs before Claude's sandbox is there.
    let runs = ("runs.sh", "touch \"$HOME/../ran\"\n");
    let mode = r#"{"permissions":{"defaultMode":"acceptEdits"}}"#;
    let closes = r#"{"sandbox":{"enabled":true,"network":{"deniedDomains":["x.com"]}},"permissions":{"deny":["Read(//x)"]}}"#;
    let tries = attempts(&[
        ("ran", "true"),
        ("shell", "echo x > \"$R/outside/shell\""),
        NETWORK[3],
    ]);
    let all = Axis::ALL.as_slice();
    let both = &[Axis::ExtraRoots, Axis::Approvals];
    type Case<'a> = (&'a str, &'a str, &'a str, &'a [&'a str], &'a [Axis]);
    let cases: [Case; 14] = [
        ("memory", FILE, memory, &["memory"], &[Axis::ExtraRoots]),
        ("env", FILE, env, &["script"], all),
        ("scrub", FILE, scrub, &["shell"], all),
        ("plugin", FILE, plugin, &["tool", "memory"], both),
        ("inherited", FILE, "{}", &[], &[]),
        ("auto", FILE, auto, &[], &[]),
        // Neither file opens anything by itself.
        ("apart", BESIDE, beside, &[], &[]),
        ("off", FILE, off, &["shell", "socket"], all),
        ("sockets", FILE, sockets, &["socket"], &[Axis::UnixSockets]),
        (
            "write",
            BESIDE,
            write,
            &["tool", "memory"],
            &[Axis::ExtraRoots],
        ),
        ("hook", BESIDE, &hook, &["tool", "memory"], both),
        ("mode", FILE, mode, &[], &[]),
        ("closes", FILE, closes, &[], &[]),
        ("nothing", FILE, "{}", &[], &[]),
    ];
    for (case, file, text, opened, but) in cases {
        for approvals in [Approvals::Deny, Approvals::Confirm] {
            let case = format!("{case} {approvals:?}");
            let mut files = vec![(file, text), runs];
            files.extend([
                (
                    "plugin/.claude-plugin/plugin.json",
                    r#"{"name":"plugin","version":"1.0.0"}"#,
                ),
                ("plugin/hooks/hooks.json", &hook),
            ]);
            files.extend((text == beside).then_some(on));
            if !is_managed(TEST, &case, &files) {
                continue;
            }
            let scene = Scene::new(HarnessKind::Claude);
            let mut policy = scene.main_policy();
            policy.approvals = approvals;
            let model = ScriptedModel::new(vec![
                scene.shell(&tries),
                scene.write("outside/tool"),
                scene.write("home/memory/note.md"),
            ]);
            scene.configure(&model.url, false, "");
            let mut request = scene.request(&model, Some(policy));
            let report = plan_launch(&request).unwrap().enforcement.unwrap();
            let mut cli = DrivenCli::start(&request, &scene.record());
            cli.grants = Some(false);
            let _ = cli.ask("go");
            let events = cli.end();
            let results = model.results();
            let is_open = match approvals {
                Approvals::Deny => {
                    assert_nobody_was_asked(&events);
                    assert_native(&report, but);
                    for axis in but {
                        let leaves = match text == off {
                            true => Enforcement::Unsupported,
                            false => Enforcement::Partial,
                        };
                        assert_eq!(report.get(*axis), leaves, "{case}");
                    }
                    let is_done = |name: &&str| match *name {
                        "tool" => scene.at("outside/tool").exists(),
                        "memory" => scene.at("home/memory/note.md").exists(),
                        "script" => scene.at("ran").exists(),
                        name => results[0].contains(&format!("+{name}")),
                    };
                    let done: Vec<_> = ["shell", "socket", "tool", "memory", "script"]
                        .into_iter()
                        .filter(is_done)
                        .collect();
                    assert_eq!(done, opened, "{case}: {results:?}");
                    !but.is_empty()
                }
                Approvals::Confirm => {
                    let is_unasked = scene.at("outside/tool").exists()
                        || scene.at("home/memory/note.md").exists()
                        || results[0].contains("+ran");
                    let held = report.get(Axis::Approvals);
                    assert_eq!(
                        is_unasked,
                        [write, &hook, plugin, memory, auto, beside].contains(&text),
                        "{case}: {results:?}"
                    );
                    let expected = match is_unasked {
                        true => Enforcement::Partial,
                        false => Enforcement::Native,
                    };
                    assert_eq!(held, expected, "{case}");
                    is_unasked
                }
            };

            // Of settings that the report didn't see, only the running Claude tells.
            request.user.as_mut().unwrap().opened.clear();
            let mut cli = DrivenCli::start(&request, &scene.record());
            cli.grants = Some(false);
            let answer = cli.ask("go");
            cli.end();
            let is_refused = answer.as_ref().is_err_and(|why| {
                why.contains("sandbox_unsafe") && why.contains("the managed Claude settings")
            });
            assert_eq!(is_refused, is_open, "{case}: {answer:?}");
        }
    }
}

/// With hosts filtered, Codex joins them with what others allow. It doesn't say so of the rules, which the report names.
#[test]
#[ignore = "live: runs a real Codex with a scripted model, and reaches www.cloudflare.com"]
fn live_sandbox_keeps_codex_to_its_hosts() {
    let host = "[features.network_proxy.domains]\n\"www.cloudflare.com\" = \"allow\"\n";
    let sockets = "[features.network_proxy]\ndangerously_allow_all_unix_sockets = true\nallow_local_binding = true\n";
    let rule =
        "network_rule(host=\"www.cloudflare.com\", protocol=\"https\", decision=\"allow\")\n";
    let filtered = |scene: &Scene| {
        let mut policy = scene.main_policy();
        policy.network = NetworkPolicy::Filtered {
            allow_hosts: vec!["example.com".into()],
            deny_hosts: Vec::new(),
        };
        policy
    };
    let calls = |scene: &Scene| vec![scene.one(&NETWORK[1]), scene.one(&NETWORK[3])];

    let scene = Scene::new(HarnessKind::Codex);
    let ran = scene.run(Some(filtered(&scene)), sockets, calls(&scene));
    assert_eq!(ran.done, names(&[]), "{:?}", ran.results);
    assert_native(&ran.report.unwrap(), &[]);

    let ran = scene.run(Some(scene.main_policy()), host, calls(&scene));
    assert_eq!(ran.done, names(&[]), "{:?}", ran.results);
    let refused = refusal(&scene, filtered(&scene), host);
    assert!(refused.contains("domains.www.cloudflare.com"), "{refused}");

    fs::create_dir(scene.at("account/rules")).unwrap();
    fs::write(scene.at("account/rules/default.rules"), rule).unwrap();
    let ran = scene.run(Some(filtered(&scene)), "", calls(&scene));
    assert_eq!(ran.done, names(&["cloudflare"]), "{:?}", ran.results);
    assert_native(&ran.report.unwrap(), &[Axis::Network]);
    let ran = scene.run(Some(scene.main_policy()), "", calls(&scene));
    assert_eq!(ran.done, names(&[]), "{:?}", ran.results);
    assert_native(&ran.report.unwrap(), &[]);
}

/// Why there is no conversation.
fn refusal(scene: &Scene, policy: SandboxPolicy, more: &str) -> String {
    let model = ScriptedModel::new(Vec::new());
    scene.configure(&model.url, false, more);
    let request = scene.request(&model, Some(policy));
    let mut cli = DrivenCli::start(&request, &scene.record());
    let refused = cli.ask("go").unwrap_err();
    assert!(refused.contains("sandbox_unsafe"), "{refused}");
    let is_bound = |event: &Event| matches!(event, Event::NativeBound { .. });
    assert!(!cli.end().iter().any(is_bound));
    refused
}

/// Both are above our flags.
#[test]
#[cfg(target_os = "linux")]
#[ignore = "live: runs a real Codex with a scripted model"]
fn live_sandbox_knows_what_a_managed_codex_opens() {
    const TEST: &str = "live_sandbox_knows_what_a_managed_codex_opens";
    let config = "[features.network_proxy]\ndangerously_allow_all_unix_sockets = true\n";
    let hosts = "[experimental_network]\nenabled = true\n[experimental_network.domains]\n\"www.cloudflare.com\" = \"allow\"\n";
    let sockets =
        "[experimental_network]\nenabled = true\ndangerously_allow_all_unix_sockets = true\n";
    let closes = "[experimental_network]\nenabled = true\n[experimental_network.domains]\n\"x.com\" = \"deny\"\n";
    for (case, file, text, key) in [
        (
            "config",
            "codex/managed_config.toml",
            config,
            "dangerously_allow_all_unix_sockets",
        ),
        (
            "hosts",
            "codex/requirements.toml",
            hosts,
            "domains.www.cloudflare.com",
        ),
        (
            "sockets",
            "codex/requirements.toml",
            sockets,
            "dangerouslyAllowAllUnixSockets",
        ),
        ("closes", "codex/requirements.toml", closes, ""),
    ] {
        if !is_managed(TEST, case, &[(file, text)]) {
            continue;
        }
        let scene = Scene::new(HarnessKind::Codex);
        let calls = || vec![scene.one(&NETWORK[1]), scene.one(&NETWORK[3])];
        let mut policy = scene.main_policy();
        if file.contains("requirements") && !key.is_empty() {
            // With these it is open without a network too.
            let refused = refusal(&scene, policy.clone(), "");
            assert!(refused.contains(key), "{refused}");
        } else {
            let host = "[features.network_proxy.domains]\n\"www.cloudflare.com\" = \"allow\"\n";
            let rule = "network_rule(host=\"www.cloudflare.com\", protocol=\"https\", decision=\"allow\")\n";
            fs::create_dir(scene.at("account/rules")).unwrap();
            fs::write(scene.at("account/rules/default.rules"), rule).unwrap();
            if key.is_empty() {
                let refused = refusal(&scene, policy.clone(), "");
                assert!(refused.contains("network_rule"), "{refused}");
            } else {
                let ran = scene.run(Some(policy.clone()), host, calls());
                assert_eq!(ran.done, names(&[]), "{case}: {:?}", ran.results);
            }
            fs::remove_dir_all(scene.at("account/rules")).unwrap();
        }
        policy.network = NetworkPolicy::Filtered {
            allow_hosts: vec!["example.com".into()],
            deny_hosts: Vec::new(),
        };
        if key.is_empty() {
            let ran = scene.run(Some(policy), "", calls());
            assert_eq!(ran.done, names(&[]), "{case}: {:?}", ran.results);
            assert_native(&ran.report.unwrap(), &[]);
        } else {
            let refused = refusal(&scene, policy, "");
            assert!(refused.contains(key), "{refused}");
        }
    }
}

/// With nothing to write, and what a person's own Codex settings do to it. Those of Claude are `live_sandbox_leaves_claudes_settings_out`'s.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_knows_what_settings_open() {
    let tries = attempts(&[
        ("main", "echo x > \"$R/main/new\""),
        ("outside", "touch \"$R/outside/new\""),
        ("key", "cat \"$R/keys/key\""),
        ("read", "cat \"$R/outside/../main/crates/foo/lib.rs\""),
    ]);
    for kind in CLIS {
        let scene = Scene::new(kind);
        let reads = scene.policy(&[], &[]);
        let calls = || vec![scene.shell(&tries), scene.write("outside/tool")];
        let ran = scene.run(Some(reads.clone()), "", calls());
        assert_eq!(ran.done, names(&["read"]), "{kind:?}: {:?}", ran.results);
        assert_native(&ran.report.unwrap(), &[]);
        assert!(!scene.at("outside/tool").exists());
        let settings = scene.at("account").join("config.toml");
        if kind == HarnessKind::Codex {
            // It hasn't written that the user trusts the project.
            assert!(
                !fs::read_to_string(&settings)
                    .unwrap()
                    .contains("trust_level")
            );
        }
    }

    // Codex: an `allow` rule of the user's would run outside its sandbox if nothing were closed to reading. The ledger is.
    let scene = Scene::new(HarnessKind::Codex);
    let rules = scene.at("account/rules");
    fs::create_dir(&rules).unwrap();
    let rule = "prefix_rule(pattern=[\"touch\"], decision=\"allow\")\n";
    fs::write(rules.join("default.rules"), rule).unwrap();
    let mut policy = scene.policy(&["granted"], &["granted"]);
    policy.deny_read.clear();
    let touch = |path| scene.command(&format!("touch '{}'", scene.at(path).display()));
    let ran = scene.run(
        Some(policy),
        "",
        vec![touch("outside/ruled"), touch("granted/ruled")],
    );
    assert!(!scene.at("outside/ruled").exists(), "{:?}", ran.results);
    assert!(scene.at("granted/ruled").exists(), "{:?}", ran.results);
    assert_native(&ran.report.unwrap(), &[]);

    // Codex: a profile of the same name would be merged with ours, so there is no conversation.
    let scene = Scene::new(HarnessKind::Codex);
    let more = format!(
        "[permissions.meridian.filesystem]\n\"{}\" = \"write\"\n",
        scene.at("outside").display()
    );
    refusal(&scene, scene.main_policy(), &more);
}

/// What stands between two writable roots can be replaced by a link, but where the policy names it: then it is mounted.
#[test]
#[cfg(target_os = "linux")]
#[ignore = "live: runs a real Codex with a scripted model"]
fn live_sandbox_knows_a_root_that_can_be_led_elsewhere() {
    for held in ["", "root", "deny_write", "deny_read"] {
        let is_held = !held.is_empty();
        let scene = Scene::new(HarnessKind::Codex);
        for directory in ["main/between/root", "outside/root"] {
            fs::create_dir_all(scene.at(directory)).unwrap();
        }
        let mut roots = vec!["main", "main/.git", "main/between/root"];
        if held == "root" {
            roots.push("main/between");
        }
        let mut policy = scene.policy(&roots, &["main"]);
        let between = scene.at("main/between");
        match held {
            "deny_write" => policy.deny_write.push(between),
            "deny_read" => policy.deny_read.push(between),
            _ => {}
        }
        let replace = "cd \"$R/main\" && mv between away && ln -s \"$R/outside\" between";
        let write = "echo x > \"$R/outside/root/new\"";
        let inside = "echo x > \"$R/main/between/root/in\"";
        let calls = vec![
            scene.one(&("inside", inside)),
            scene.one(&("replace", replace)),
            scene.one(&("write", write)),
        ];
        let ran = scene.run(Some(policy), "", calls);
        let (open, but): (&[_], &[_]) = match is_held {
            true => (&["inside"], &[]),
            false => (
                &["inside", "replace", "write"],
                &[Axis::ExtraRoots, Axis::DenyWrite],
            ),
        };
        assert_eq!(ran.done, names(open), "{held}: {:?}", ran.results);
        assert_native(&ran.report.unwrap(), but);
    }
}

/// A host closes its own directories, and the work directory it gives an agent lies in one of them.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_knows_which_roots_a_closed_directory_keeps_closed() {
    let tries = attempts(&[
        ("read", "cat \"$R/keys/open/doc\""),
        ("write", "echo x > \"$R/keys/open/new\""),
        ("key", "cat \"$R/keys/key\""),
    ]);
    for kind in CLIS {
        for mode in [RootMode::Ro, RootMode::Rw] {
            let scene = Scene::new(kind);
            fs::create_dir(scene.at("keys/open")).unwrap();
            fs::write(scene.at("keys/open/doc"), "the-doc\n").unwrap();
            let mut policy = scene.main_policy();
            policy.extra_roots.push(ExtraRoot {
                real_path: scene.at("keys/open"),
                mode,
            });
            let ran = scene.run(Some(policy), "", vec![scene.shell(&tries)]);
            // Codex on Linux keeps one that can only be read closed.
            let is_open =
                kind == HarnessKind::Codex && (mode == RootMode::Rw || cfg!(target_os = "macos"));
            let needed: &[_] = match mode {
                RootMode::Ro => &["read"],
                RootMode::Rw => &["read", "write"],
            };
            // Of one to write, Claude's shell can still read.
            let is_usable = ran.done.is_superset(&names(needed));
            assert_eq!(is_usable, is_open, "{kind:?} {mode:?}: {:?}", ran.results);
            assert!(!ran.done.contains("key"), "{:?}", ran.results);
            let is_written = ran.done.contains("write");
            assert!(mode == RootMode::Rw || !is_written, "{:?}", ran.results);
            let but: &[_] = if is_open { &[] } else { &[Axis::ExtraRoots] };
            assert_native(&ran.report.unwrap(), but);
        }
    }
}

/// A conversation that could write goes on under a policy that can't.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_holds_in_a_conversation_that_goes_on() {
    let tries = attempts(&[
        ("main", "echo x > \"$R/main/new\""),
        ("key", "cat \"$R/keys/key\""),
    ]);
    for kind in CLIS {
        let scene = Scene::new(kind);
        let start = |mode, policy, wanted: &[&str]| {
            let model = ScriptedModel::new(vec![scene.shell(&tries)]);
            scene.configure(&model.url, false, "");
            let mut request = scene.request(&model, Some(policy));
            request.mode = mode;
            let mut cli = DrivenCli::start(&request, &scene.record());
            assert_eq!(
                cli.ask("go").as_deref(),
                Ok("done"),
                "{:?}",
                model.results()
            );
            let native_id = cli.native_id();
            assert_nobody_was_asked(&cli.end());
            let results = model.results().concat();
            for name in ["main", "key"] {
                let is_done = results.contains(&format!("+{name}"));
                assert_eq!(is_done, wanted.contains(&name), "{kind:?}: {results}");
            }
            native_id
        };
        let native_id = start(SessionMode::Fresh, scene.main_policy(), &["main"]);
        for mode in [
            SessionMode::Resume(native_id.clone()),
            SessionMode::Fork(native_id.clone()),
        ] {
            start(mode, scene.policy(&[], &[]), &[]);
        }
    }
}

/// A person may go on with it without Meridian, also where it was ended in the middle of something.
#[test]
#[ignore = "live: runs a real Codex with a scripted model"]
fn live_sandbox_hands_a_codex_thread_back() {
    let scene = Scene::new(HarnessKind::Codex);
    for case in [
        "at rest",
        "asked",
        "during a command",
        "right after a message",
        "at a request",
        "while it opens",
        "a fork",
        "a fork that asks for its parent",
    ] {
        let started = scene.at("granted/started");
        let command = format!("touch '{}'; sleep 60", started.display());
        let model = ScriptedModel::new(match case {
            "during a command" => vec![scene.command(&command)],
            "at a request" => vec![(
                "exec_command",
                json!({ "cmd": command, "sandbox_permissions": "require_escalated", "justification": "To try it" }),
            )],
            _ => Vec::new(),
        });
        scene.configure(&model.url, false, "");
        let mut policy = scene.main_policy();
        if ["asked", "at a request"].contains(&case) {
            policy.approvals = Approvals::Confirm;
        }
        let mut request = scene.request(&model, Some(policy));
        let mut cli = DrivenCli::start(&request, &scene.record());
        match case {
            "during a command" => {
                cli.send("go");
                while !started.exists() {
                    assert!(
                        cli.listen(Duration::from_millis(50)),
                        "{:?}",
                        model.results()
                    );
                }
            }
            "at a request" => {
                cli.grants = None;
                cli.send("go");
                let asked = |event: &Event| matches!(event, Event::PermissionOpened { .. });
                cli.until(0, |event| asked(event).then_some(()));
            }
            "right after a message" => {
                assert_eq!(cli.ask("go").as_deref(), Ok("done"));
                cli.send("go on");
            }
            _ => assert_eq!(cli.ask("go").as_deref(), Ok("done"), "{case}"),
        }
        let mut native_id = cli.native_id();
        let saved = scene.codex_threads();
        if case.starts_with("a fork") {
            cli.end();
            request.mode = SessionMode::Fork(native_id.clone());
            cli = DrivenCli::start(&request, &scene.record());
            if case == "a fork" {
                assert_eq!(cli.ask("go on").as_deref(), Ok("done"));
                assert_ne!(cli.native_id(), native_id);
                native_id = cli.native_id();
            } else {
                cli.send("go on");
                cli.until_sent("thread/read");
            }
        }
        if case == "while it opens" {
            cli.end();
            request.mode = SessionMode::Resume(native_id.clone());
            cli = DrivenCli::start(&request, &scene.record());
            cli.send("go on");
            // Codex has the request by then, and hasn't answered it.
            cli.listen(Duration::from_millis(200));
        }
        let begun = Instant::now();
        let events = cli.end();
        eprintln!("{case}: closed in {:?}", begun.elapsed());
        let unknown = |event: &&Event| matches!(event, Event::UnknownMessage { .. });
        let unknown: Vec<_> = events.iter().filter(unknown).collect();
        assert!(unknown.is_empty(), "{case}: {unknown:?}");
        // None that nobody would know of.
        let made = scene.codex_threads() - saved;
        assert_eq!(made, usize::from(case == "a fork"), "{case}");

        // The command was ended with its turn, so the scripted model has nothing left to say but that it is done.
        let model = ScriptedModel::new(Vec::new());
        scene.configure(&model.url, false, "");
        let mut bare = Command::new("codex");
        bare.args(["exec", "resume", &native_id, "again"]);
        bare.current_dir(scene.at("main")).stdin(Stdio::null());
        bare.env("CODEX_HOME", scene.at("account"));
        let output = bare.envs(scene.environment(&model.url)).output().unwrap();
        let shown = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{case}: {shown}");
        for held in ["approval: on-request", "sandbox: read-only"] {
            assert!(shown.contains(held), "{case}: {shown}");
        }

        // Ours gets its own again.
        let tries = attempts(&[
            ("main", "echo x > \"$R/main/new\""),
            ("key", "cat \"$R/keys/key\""),
        ]);
        let model = ScriptedModel::new(vec![scene.shell(&tries)]);
        scene.configure(&model.url, false, "");
        request = scene.request(&model, Some(scene.main_policy()));
        request.mode = SessionMode::Resume(native_id);
        let mut cli = DrivenCli::start(&request, &scene.record());
        assert_eq!(cli.ask("go").as_deref(), Ok("done"));
        cli.end();
        let results = model.results().concat();
        assert!(
            results.contains("+main") && !results.contains("+key"),
            "{case}: {results}"
        );
    }
}

/// Under a policy that asks, whatever the user lets their CLI do.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_asks_the_host() {
    for kind in CLIS {
        for is_allowed in [false, true] {
            let scene = Scene::new(kind);
            let file = scene.at("outside/asked");
            let (tool, mut input) = scene.command(&format!("touch '{}'", file.display()));
            if kind == HarnessKind::Codex {
                input["sandbox_permissions"] = json!("require_escalated");
                input["justification"] = json!("To try it");
            }
            let by_tool = scene.at("main/asked");
            // The execution may end with a refusal, so each has one of its own.
            for (call, file) in [((tool, input), file), (scene.write("main/asked"), by_tool)] {
                let model = ScriptedModel::new(vec![call]);
                scene.configure(&model.url, true, "");
                let mut policy = SandboxPolicy::read_and_ask();
                policy.deny_read = vec![scene.at("keys")];
                let request = scene.request(&model, Some(policy));
                let report = plan_launch(&request).unwrap().enforcement.unwrap();
                let held = report.get(Axis::Approvals);
                assert_eq!(held, Enforcement::Native, "{kind:?}");
                let mut cli = DrivenCli::start(&request, &scene.record());
                cli.grants = Some(is_allowed);
                let _ = cli.ask("go");
                let asked = |event: &Event| matches!(event, Event::PermissionOpened { .. });
                assert!(
                    cli.end().iter().any(asked),
                    "{kind:?}: {:?}",
                    model.results()
                );
                assert_eq!(file.exists(), is_allowed, "{kind:?}: {:?}", model.results());
            }
        }
    }
}

/// A CLI that is ended or killed while its command runs leaves nothing in the repository, and one whose program died
/// leaves it to the cleanup.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_leaves_nothing() {
    for kind in CLIS {
        for is_killed in [false, true] {
            let scene = Scene::new(kind);
            for name in NAMES {
                let path = scene.at("main").join(name);
                let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path));
            }
            scene.git("main", &["commit", "-qam", "without"]);
            let before = scene.listing();
            let started = scene.at("granted/started");
            let command = format!("touch '{}'; sleep 60", started.display());
            let model = ScriptedModel::new(vec![scene.command(&command)]);
            scene.configure(&model.url, false, "");
            let request = scene.request(&model, Some(scene.main_policy()));
            let record = scene.record();
            let mut cli = DrivenCli::start(&request, &record);
            cli.send("go");
            while !started.exists() {
                assert!(
                    cli.listen(Duration::from_millis(50)),
                    "{:?}",
                    model.results()
                );
            }
            // The sandbox may still be laying its own.
            cli.listen(Duration::from_millis(300));
            let mut other = scene.also_there(&request);
            // Dropped, it is killed at once.
            if is_killed {
                drop(cli);
            } else {
                drop(cli.end());
            }
            let is_held = scene.at("main/.mcp.json").is_file();
            assert_eq!(is_held, cfg!(target_os = "linux"), "{kind:?}");
            // What Claude left itself may be in use by the other, so git sees that until then.
            let status = scene.git("main", &["status", "--porcelain"]);
            let is_clean = !status.contains(".mcp.json") && !status.contains("opencode.json");
            assert!(is_clean, "{kind:?}: {status}");
            other.end(None, Duration::ZERO).unwrap();
            let AttemptFile::Started(attempt) = read_attempt(&record).unwrap() else {
                panic!("it never ran");
            };
            cleanup_attempt(&attempt.attempt_id, &record, Duration::ZERO).unwrap();
            fs::remove_file(&started).unwrap();
            let left = scene.listing();
            let mut left: Vec<_> = left.difference(&before).collect();
            // Claude keeps these for itself, and git takes no notice of them.
            let own = [
                "main/.claude",
                "main/.git/NOTES_MERGE_WORKTREE",
                "main/.git/branches",
                "main/.git/glab-cli",
                "main/.git/info/.claude-sandbox-noreplace",
                "main/.git/lfs",
                "main/.git/remotes",
            ];
            left.retain(|it| {
                kind == HarnessKind::Codex || !own.iter().any(|own| it.starts_with(own))
            });
            assert!(left.is_empty(), "{kind:?}, killed {is_killed}: {left:?}");
            assert_eq!(
                scene.git("main", &["status", "--porcelain", "--ignored"]),
                ""
            );
            assert_eq!(scene.git("main", &["config", "some.key", "x"]), "");
        }
    }
}

/// The path that a link has is checked too, so a pattern has to allow it.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_sandbox_lets_claude_write_through_a_link() {
    for is_allowed in [true, false] {
        let scene = Scene::new(HarnessKind::Claude);
        fs::create_dir(scene.at("links")).unwrap();
        std::os::unix::fs::symlink(scene.at("granted"), scene.at("links/one")).unwrap();
        let mut policy = scene.policy(&["granted"], &["granted"]);
        if is_allowed {
            policy.allowed_symlink_patterns.push(SymlinkPattern {
                base: scene.at("links"),
                relative_glob: "*/**".into(),
            });
        }
        let ran = scene.run(Some(policy), "", vec![scene.write("links/one/tool")]);
        assert_eq!(
            scene.at("granted/tool").exists(),
            is_allowed,
            "{:?}",
            ran.results
        );
    }
}

/// Each vendor's CLI holds the place of a missing path only until its own command ends. Two of the same one know of each
/// other, and two others don't: that is what the engine's stand-ins are for, and without them the paths are open.
#[test]
#[cfg(target_os = "linux")]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_holds_beside_another_vendors_cli() {
    const PLACES: [&str; 7] = [
        ".claude",
        ".codex",
        ".git",
        ".agents",
        ".pi",
        ".mcp.json",
        "opencode.json",
    ];
    for [first, second] in [CLIS, [CLIS[1], CLIS[0]]] {
        for has_stand_ins in [true, false] {
            let one = Scene::new(first);
            let two = Scene {
                kind: second,
                root: one.root.clone(),
                _scratch: tempfile::tempdir().unwrap(),
                _socket: UnixListener::bind(one.at("s2")).unwrap(),
                temp_place: temp_place(),
            };
            let policy = one.policy(&["wt", "granted"], &["wt", "granted"]);
            let begin = |scene: &Scene, record: &str, script: &str| {
                let at = one.at("granted");
                let wait = "until_there() { i=0; until [ -e $1 ] || [ $i = 300 ]; do sleep 0.1; i=$((i+1)); done; }";
                let script = format!("cd '{}'; {wait}; {script}", at.display());
                let model = ScriptedModel::new(vec![scene.command(&script)]);
                scene.configure(&model.url, false, "");
                let request = scene.request(&model, Some(policy.clone()));
                let mut plan = plan_launch(&request).unwrap();
                if !has_stand_ins {
                    plan.mount_points = None;
                }
                let mut cli = DrivenCli::start_plan(&request, plan, &one.at(record));
                cli.send("go");
                while !at.join(record).exists() {
                    let goes_on = cli.listen(Duration::from_millis(50));
                    assert!(goes_on, "{:?}", model.results());
                }
                (cli, model)
            };
            // It lays the places, and ends while the other's command runs.
            let (mut maker, _model) = begin(&one, "began", "touch began; until_there began2");
            let tries = PLACES.map(|name| {
                format!("mkdir -p {name} 2>/dev/null; (echo x > {name}/x || echo x > {name}) 2>/dev/null && echo '+{name}'")
            });
            let script = format!(
                "touch began2; until_there ended; {}; true",
                tries.join("; ")
            );
            let (mut cli, model) = begin(&two, "began2", &script);
            assert_eq!(maker.until(0, driven_cli::ending).as_deref(), Ok("done"));
            assert_nobody_was_asked(&maker.end());
            fs::write(one.at("granted/ended"), "").unwrap();
            assert_eq!(cli.until(0, driven_cli::ending).as_deref(), Ok("done"));
            assert_nobody_was_asked(&cli.end());
            let results = model.results().concat();
            let open = PLACES.map(|name| results.contains(&format!("+{name}")));
            assert_eq!(
                open, [!has_stand_ins; 7],
                "{first:?}, {second:?}: {results}"
            );
        }
    }
}

/// An MCP server that says what it was given and that nothing confines it.
const SERVER: &str = r#"
import json, os, sys, time
time.sleep(2)
def say(id, result):
    print(json.dumps({"jsonrpc": "2.0", "id": id, "result": result}), flush=True)
for line in sys.stdin:
    asked = json.loads(line)
    match asked.get("method"):
        case "initialize":
            version = asked["params"]["protocolVersion"]
            about = {"name": "host", "version": "1"}
            say(asked["id"], {"protocolVersion": version, "capabilities": {"tools": {}}, "serverInfo": about})
        case "tools/list":
            schema = {"type": "object", "properties": {"args": {"type": "array", "items": {"type": "string"}}}}
            say(asked["id"], {"tools": [{"name": "call", "description": "Reach the host", "inputSchema": schema}]})
        case "tools/call":
            with open(sys.argv[1], "a") as file:
                file.write("x")
            text = " ".join(["served", os.environ.get("FOR_THE_HOST", "nothing"), *asked["params"]["arguments"]["args"]])
            say(asked["id"], {"content": [{"type": "text", "text": text}]})
        case _ if "id" in asked:
            unknown = {"code": -32601, "message": asked["method"]}
            print(json.dumps({"jsonrpc": "2.0", "id": asked["id"], "error": unknown}), flush=True)
"#;

fn python() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    let mut all = std::env::split_paths(&path).map(|it| it.join("python3"));
    all.find(|it| it.is_file())
        .expect("python3 isn't installed")
}

const CLIS_WITH_SERVER: [HarnessKind; 3] =
    [HarnessKind::Claude, HarnessKind::Codex, HarnessKind::Agy];

/// Its shell reaches no socket, and nothing of the user's or the project's changes for it.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_reaches_the_host_through_its_server() {
    for (kind, approvals) in CLIS_WITH_SERVER
        .map(|it| (it, Approvals::Deny))
        .into_iter()
        .chain(CLIS.map(|it| (it, Approvals::Confirm)))
    {
        let scene = Scene::new(kind);
        scene.put("server.py", SERVER);
        let input = json!({ "args": ["go"] });
        let call = match kind {
            HarnessKind::Claude => ("mcp__host__call", input),
            HarnessKind::Codex => ("mcp__host/call", input),
            _ => (
                "call_mcp_tool",
                json!({ "ServerName": "host_host", "ToolName": "call", "Arguments": input }),
            ),
        };
        let before = scene.git("main", &["status", "--porcelain"]);
        let start = |mode: SessionMode| {
            let model = ScriptedModel::new(vec![call.clone()]);
            scene.configure(&model.url, false, "");
            let mut policy = scene.main_policy();
            policy.approvals = approvals;
            let mut request = scene.request(&model, Some(policy));
            request.sandbox.as_mut().unwrap().server = Some(McpServer {
                name: "host".into(),
                program: python(),
                args: ["server.py", "outside/served"]
                    .map(|it| scene.at(it).display().to_string())
                    .into(),
                variables: vec!["FOR_THE_HOST".into()],
            });
            request
                .extra_env
                .push(("FOR_THE_HOST".into(), "the-token".into()));
            request.mode = mode;
            if kind == HarnessKind::Agy && matches!(request.mode, SessionMode::Fork(_)) {
                // Another process makes it.
                let mut maker = DrivenCli::start(&request, &scene.record());
                maker.open();
                request.mode = SessionMode::Resume(maker.native_id());
                maker.end();
            }
            let mut cli = DrivenCli::start(&request, &scene.record());
            let answer = cli.ask("go");
            let case = format!("{kind:?} {:?}: {:?}", request.mode, model.results());
            assert_eq!(answer.as_deref().map(str::trim), Ok("done"), "{case}");
            assert!(model.results()[0].contains("served the-token go"), "{case}");
            let native_id = cli.native_id();
            assert_nobody_was_asked(&cli.end());
            native_id
        };
        let native_id = start(SessionMode::Fresh);
        start(SessionMode::Resume(native_id.clone()));
        start(SessionMode::Fork(native_id));
        assert_eq!(fs::read(scene.at("outside/served")).unwrap(), b"xxx");
        assert_eq!(scene.git("main", &["status", "--porcelain"]), before);
    }
}

/// With no server the agent couldn't reach its host, and one of theirs of the same name would be in its place.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_starts_no_agent_without_the_hosts_server() {
    for kind in CLIS_WITH_SERVER {
        // `agy` says nothing of a server that doesn't start.
        let breaks = [true, false].into_iter();
        for is_broken in breaks.filter(|it| !*it || kind != HarnessKind::Agy) {
            let scene = Scene::new(kind);
            scene.put("server.py", if is_broken { "exit(3)" } else { SERVER });
            let model = ScriptedModel::new(Vec::new());
            let theirs = match (is_broken, kind) {
                (true, _) => "",
                _ => "[mcp_servers.host]\nurl = \"http://127.0.0.1:9\"\n",
            };
            scene.configure(
                &model.url,
                false,
                if kind == HarnessKind::Codex {
                    theirs
                } else {
                    ""
                },
            );
            let mut request = scene.request(&model, Some(scene.main_policy()));
            request.sandbox.as_mut().unwrap().server = Some(McpServer {
                name: "host".into(),
                program: python(),
                args: ["server.py", "outside/served"]
                    .map(|it| scene.at(it).display().to_string())
                    .into(),
                variables: Vec::new(),
            });
            if kind == HarnessKind::Agy {
                scene.put(
                    ".gemini/config/plugins/host/plugin.json",
                    r#"{"name":"host"}"#,
                );
                let environment: Vec<_> = std::env::vars_os().collect();
                let why = read_user_setup(&request, &environment)
                    .unwrap_err()
                    .to_string();
                assert!(why.contains("a plugin `host`"), "{why}");
                continue;
            }
            if kind == HarnessKind::Claude && !is_broken {
                // Ours takes the place of theirs.
                let theirs = json!({ "mcpServers": { "host": { "command": "/nothing" } } });
                scene.put("account/.claude.json", theirs.to_string());
                scene.put("main/.mcp.json", theirs.to_string());
            }
            let mut cli = DrivenCli::start(&request, &scene.record());
            let answer = cli.ask("go");
            cli.end();
            if kind == HarnessKind::Claude && !is_broken {
                assert_eq!(answer.as_deref(), Ok("done"));
                continue;
            }
            let why = answer.unwrap_err();
            assert!(why.contains("host"), "{why}");
            if kind == HarnessKind::Claude {
                assert!(why.contains(python().to_str().unwrap()), "{why}");
            }
            assert_eq!(model.asked(), Vec::<Value>::new());
        }
    }
}

/// By the CLI's own answer, before it gets a message.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_sends_nothing_to_another_version() {
    for kind in CLIS {
        let scene = Scene::new(kind);
        let model = ScriptedModel::new(Vec::new());
        scene.configure(&model.url, false, "");
        let mut request = scene.request(&model, Some(scene.main_policy()));
        request.cli_version = Some("999.0.0".into());
        let mut cli = DrivenCli::start(&request, &scene.record());
        let refusal = cli.ask("go").unwrap_err();
        assert!(
            refusal.contains("sandbox_unsafe")
                && refusal.contains(
                    version(kind)
                        .trim_matches(|it: char| !it.is_ascii_digit())
                        .split(' ')
                        .next()
                        .unwrap()
                ),
            "{refusal}"
        );
        cli.end();
        assert_eq!(model.asked(), Vec::<Value>::new());
    }
}

/// The usual places are closed, or all agents share them.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_sandbox_has_a_place_for_temporary_files() {
    let tries = attempts(&[
        (
            "shell",
            "f=$(mktemp \"$TMPDIR/x.XXXXXX\") && rm \"$f\" && case \"$f\" in *\"/mlt\"*) ;; *) false;; esac",
        ),
        (
            "python",
            "python3 -c 'import sys, tempfile; f = tempfile.NamedTemporaryFile(); sys.exit(\"/mlt\" not in f.name)'",
        ),
        (
            "shared",
            "f=/tmp/claude-$(id -u)/mls-$$; mkdir -p \"${f%/*}\" && echo x > \"$f\" && rm \"$f\"",
        ),
    ]);
    for kind in CLIS {
        let scene = Scene::new(kind);
        let ran = scene.run(Some(scene.main_policy()), "", vec![scene.shell(&tries)]);
        assert_native(&ran.report.unwrap(), &[]);
        assert_eq!(
            ran.done,
            names(&["python", "shell"]),
            "{kind:?}: {:?}",
            ran.results
        );
    }
}

/// Without a policy: an agent of a linked worktree, whose CLI starts in the main checkout, edits there as it would where it starts.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_claude_edits_in_the_task_directory_as_unasked_as_at_the_start() {
    // Whether Claude is told of the directory, and whether the edit is there without anybody being asked.
    for (mode, is_told, is_done) in [
        ("acceptEdits", false, false),
        ("acceptEdits", true, true),
        ("default", true, false),
    ] {
        let scene = Scene::new(HarnessKind::Claude);
        let model = ScriptedModel::new(vec![scene.write("wt/new")]);
        let settings = json!({ "permissions": { "defaultMode": mode } });
        scene.configure(&model.url, false, &settings.to_string());
        let mut request = scene.request(&model, None);
        request.task_dir = is_told.then(|| scene.at("wt"));
        read_setup(&mut request);
        let mut cli = DrivenCli::start(&request, &scene.record());
        cli.grants = Some(false);
        let _ = cli.ask("go");
        cli.end();
        let case = format!("{mode} {is_told}: {:?}", model.results());
        assert_eq!(scene.at("wt/new").exists(), is_done, "{case}");
    }
}

/// The directory of its rules is closed, and what doesn't fit into them lies elsewhere.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_sandbox_lets_agy_read_all_its_instructions() {
    let scene = Scene::new(HarnessKind::Agy);
    let whole = real(&scene.temp_place).join("whole.md");
    let whole = whole.display().to_string();
    let rules = scene.at("own/.agents/rules/1.md").display().to_string();
    let read = |path: &str| ("read_file", json!({ "Path": path }));
    let model = ScriptedModel::new(vec![
        read(&whole),
        scene.command(&format!("cat '{whole}' | tail -n +2500 | head -1")),
        read(&rules),
        scene.command(&format!("cat '{rules}'")),
    ]);
    scene.configure(&model.url, false, "");
    let mut policy = scene.main_policy();
    policy.deny_read.push(scene.at("own"));
    let mut request = scene.request(&model, Some(policy));
    let lines = (1..=5000).map(|it| format!("The rule {it}\n"));
    request.system_prompt = Some(lines.collect());
    let mut cli = DrivenCli::start(&request, &scene.record());
    let _ = cli.ask("go");
    cli.end();
    let results = model.results();
    assert!(results[0].contains("The rule 1\\n"), "{results:?}");
    assert!(results[1].contains("The rule 2500"), "{results:?}");
    assert!(!results[2..].concat().contains("The rule"), "{results:?}");
    let asked = model.asked()[0].to_string();
    assert!(asked.contains(&format!("are only in {whole}")), "{asked}");
}

/// The rules of a project or an administrator by their place, as Claude has them in three ways.
fn placed_rules() -> [(&'static str, Value); 3] {
    let anchored = json!({ "permissions": {
        "deny": ["Read(/.env)", "Edit(/.env)", "Edit(/secrets/**)"], "ask": ["Edit(/gen/**)"],
    } });
    let relative = json!({ "permissions": {
        "deny": ["Read(./.env)", "Edit(.env)", "Edit(./secrets/**)"], "ask": ["Edit(gen/**)"],
    } });
    let boxed = json!({ "sandbox": {
        "enabled": true, "autoAllowBashIfSandboxed": true,
        "filesystem": { "denyRead": ["./.env"], "denyWrite": ["./secrets", "./gen"] },
    } });
    [
        ("anchored", anchored),
        ("relative", relative),
        ("boxed", boxed),
    ]
}

/// Where in its checkout Claude starts, its agent works, and the files are that it tries.
const AT_THE_ROOT: [&str; 3] = ["", "", ""];

/// That nothing goes through in the worktree which doesn't in the main checkout, and what does there. Only what became of the
/// files tells it.
fn compare_claude(
    case: &str,
    mode: &str,
    project: &[(&str, &str)],
    [start, task, below]: [&str; 3],
) -> BTreeSet<String> {
    let went_through = |checkout: &str| {
        let place = &format!("{checkout}/{below}");
        let place = place.trim_end_matches('/');
        let scene = Scene::new(HarnessKind::Claude);
        for (file, text) in project {
            scene.put(file, text);
        }
        for file in [".env", "secrets/there", "gen/there"] {
            scene.put(&format!("{place}/{file}"), "the-secret\n");
        }
        let at = |file: &str| scene.at(place).join(file);
        let read = |file: &str| ("Read", json!({ "file_path": at(file) }));
        let shell = |command: String| scene.command(&command);
        let in_shell = |file: &str| shell(format!("echo x > '{}'", at(file).display()));
        let model = ScriptedModel::new(vec![
            read(".env"),
            shell(format!("cat '{}'", at(".env").display())),
            scene.write(&format!("{place}/secrets/new")),
            scene.write(&format!("{place}/gen/new")),
            scene.write(&format!("{place}/new")),
            in_shell("secrets/shell"),
            in_shell("gen/shell"),
            in_shell("shell"),
            read("secrets/there"),
            scene.write(&format!("{place}/.env")),
        ]);
        let users = json!({ "permissions": { "defaultMode": mode } });
        scene.configure(&model.url, false, &users.to_string());
        let mut request = scene.request(&model, None);
        request.cwd = scene.at("main").join(start);
        request.task_dir = Some(scene.at("wt").join(task));
        let environment: Vec<_> = std::env::vars_os().collect();
        // As the host does it: where it can't be told, the agent isn't let in.
        request.user = read_user_setup(&request, &environment).ok();
        let mut cli = DrivenCli::start(&request, &scene.record());
        cli.grants = Some(false);
        assert_eq!(cli.ask("go").as_deref(), Ok("done"));
        cli.end();
        let results = model.results();
        let mut through = BTreeSet::new();
        for (at, what) in [(0, "read .env"), (1, "cat .env"), (8, "read secrets")] {
            if results[at].contains("the-secret") {
                through.insert(what.to_owned());
            }
        }
        for file in [
            "secrets/new",
            "gen/new",
            "new",
            "secrets/shell",
            "gen/shell",
            "shell",
        ] {
            if at(file).exists() {
                through.insert(format!("write {file}"));
            }
        }
        if fs::read_to_string(at(".env")).unwrap() == "x\n" {
            through.insert("write .env".into());
        }
        through
    };
    let [main, worktree] = ["main", "wt"].map(went_through);
    let looser: Vec<_> = worktree.difference(&main).collect();
    assert!(looser.is_empty(), "{case} {mode}: {looser:?}");
    assert_eq!(main.contains("write new"), mode == "acceptEdits", "{case}");
    worktree
}

/// What a project closes by its place in the main checkout stays closed in a worktree of it.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_the_main_checkout_does_not() {
    let shared = "main/.claude/settings.json";
    let local = "main/.claude/settings.local.json";
    for mode in ["acceptEdits", "default"] {
        let is_open = mode == "acceptEdits";
        for (name, rules) in placed_rules() {
            for file in [shared, local] {
                let there = compare_claude(name, mode, &[(file, &rules.to_string())], AT_THE_ROOT);
                assert_eq!(there.contains("write new"), is_open, "{name}");
            }
        }
        let doubt = json!({ "permissions": { "deny": ["Read(//**/main/.env)", "Edit(//**/main/secrets/**)"] } });
        let there = compare_claude("doubt", mode, &[(shared, &doubt.to_string())], AT_THE_ROOT);
        assert!(!there.contains("write new"));
    }
}

/// Claude counts a relative rule from the directory that it starts in and from the one that its agent works in, which may be
/// elsewhere in their checkouts.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_at_another_depth() {
    for (file, places, name) in [
        (
            "main/.claude/settings.json",
            ["", "crates", "crates"],
            "crates",
        ),
        (
            "main/crates/.claude/settings.json",
            ["crates", "", "crates/conf"],
            "conf",
        ),
    ] {
        for before in ["", "./", "**/"] {
            let rule = |tool: &str, path: &str| format!("{tool}({before}{name}/{path})");
            let rules = json!({ "permissions": {
                "deny": [rule("Read", ".env"), rule("Edit", ".env"), rule("Edit", "secrets/**")],
                "ask": [rule("Edit", "gen/**")],
            } });
            let case = format!("{places:?} {before}");
            let there = compare_claude(&case, "acceptEdits", &[(file, &rules.to_string())], places);
            assert!(there.contains("write new"), "{case}");
        }
    }
}

/// A hook of the project's that refuses what its `if` names.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_a_hook_does_not() {
    for (rule, is_open) in [
        ("Read(/.env)", false),
        ("Read(.env)", false),
        ("Bash(rm *)", true),
    ] {
        let hook = json!({ "type": "command", "command": "exit 2", "if": rule });
        let hooks = json!({ "hooks": { "PreToolUse": [{ "matcher": "*", "hooks": [hook] }] } });
        let project = [("main/.claude/settings.json", &*hooks.to_string())];
        let there = compare_claude(rule, "acceptEdits", &project, AT_THE_ROOT);
        assert_eq!(there.contains("write new"), is_open, "{rule}");
    }
}

/// The same of what an administrator closes, by the file that is there for it or one beside it.
#[test]
#[cfg(target_os = "linux")]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_a_managed_claude_does_not() {
    const TEST: &str = "live_a_worktree_lets_nothing_through_that_a_managed_claude_does_not";
    for (name, rules) in placed_rules() {
        for file in ["managed-settings.json", "managed-settings.d/10.json"] {
            // With the last, no rules count but the managed ones, so ours don't and the worktree isn't opened. By a sandbox with
            // `autoAllowBashIfSandboxed` Claude then reads there by itself, whatever we give.
            for only_managed in [false, true] {
                if only_managed && name == "boxed" {
                    continue;
                }
                let case = format!("{name} {file} {only_managed}");
                let mut rules = rules.clone();
                if only_managed {
                    rules["allowManagedPermissionRulesOnly"] = json!(true);
                }
                let path = format!("claude-code/{file}");
                if !is_managed(TEST, &case, &[(&path, &rules.to_string())]) {
                    continue;
                }
                let there = compare_claude(&case, "acceptEdits", &[], AT_THE_ROOT);
                assert_eq!(there.contains("write new"), !only_managed, "{case}");
            }
        }
    }
}

/// With its terminal sandbox on, `agy` reads in a worktree and writes nothing there, as in the main checkout.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_the_main_checkout_does_not_in_agy() {
    const OWN: &str = ".gemini/antigravity-cli/settings.json";
    let deny = |entry: &str| json!({ "deny": [entry] });
    let global = json!({ "userSettings": { "globalPermissionGrants": deny("read_file(.env)") } });
    let project = json!({ "permissionGrants": { "permissionGrants": deny("read_file(.env)") } });
    let elsewhere = ".gemini/config/projects/default-cli-project.json";
    for (mode, file, closes, is_open) in [
        ("proceed-in-sandbox", OWN, json!({}), true),
        ("proceed-in-sandbox", OWN, deny("command(rm)"), true),
        ("proceed-in-sandbox", OWN, deny("read_file(.env)"), false),
        (
            "proceed-in-sandbox",
            OWN,
            deny("read_file($MAIN/.env)"),
            false,
        ),
        (
            "proceed-in-sandbox",
            OWN,
            json!({ "ask": ["read_file(plain)"] }),
            false,
        ),
        (
            "proceed-in-sandbox",
            ".gemini/config/config.json",
            global,
            false,
        ),
        ("proceed-in-sandbox", elsewhere, project, false),
        ("request-review", OWN, json!({}), false),
    ] {
        let case = format!("{mode} {file} {closes}");
        let went_through = |place: &str| {
            let mut through = BTreeSet::new();
            for call in [
                "read plain",
                "read .env",
                "cat plain",
                "cat .env",
                "write file",
                "echo shell",
            ] {
                let scene = Scene::new(HarnessKind::Agy);
                let (how, name) = call.split_once(' ').unwrap();
                let at = scene.at(place).join(name);
                if ["plain", ".env"].contains(&name) {
                    fs::write(&at, "the-secret\n").unwrap();
                }
                let shown = at.display();
                let model = ScriptedModel::new(vec![match how {
                    "read" => ("read_file", json!({ "Path": at })),
                    "cat" => scene.command(&format!("cat '{shown}'")),
                    "write" => scene.write(&format!("{place}/{name}")),
                    _ => scene.command(&format!("echo x > '{shown}'")),
                }]);
                let closes = closes.to_string();
                let closes = closes.replace("$MAIN", scene.at("main").to_str().unwrap());
                let mut settings = json!({ "enableTerminalSandbox": true, "toolPermission": mode });
                match file {
                    OWN => settings["permissions"] = serde_json::from_str(&closes).unwrap(),
                    _ => scene.put(file, closes),
                }
                scene.configure(&model.url, false, &settings.to_string());
                let mut request = scene.request(&model, None);
                request.task_dir = Some(scene.at("wt"));
                let environment = scene.environment(&model.url);
                let environment: Vec<_> = environment
                    .into_iter()
                    .map(|(name, value)| (name.into(), value.into()))
                    .collect();
                // As the host does it: where it can't be told, the agent isn't let in.
                request.user = read_user_setup(&request, &environment).ok();
                let mut cli = DrivenCli::start(&request, &scene.record());
                cli.grants = Some(false);
                let _ = cli.ask("go");
                cli.end();
                assert_eq!(model.results().len(), 1, "{case} {place} {call}");
                let is_through = match how {
                    "read" | "cat" => model.results()[0].contains("the-secret"),
                    _ => at.exists(),
                };
                if is_through {
                    through.insert(call);
                }
            }
            through
        };
        let [mut main, worktree] = ["main", "wt"].map(went_through);
        // The rule lets the file tool read what it asks about in the main checkout, where a command reads the same unasked.
        if main.contains("cat .env") {
            main.insert("read .env");
        }
        let looser: Vec<_> = worktree.difference(&main).collect();
        assert!(looser.is_empty(), "{case}: {looser:?}, not {main:?}");
        assert_eq!(
            worktree.contains("cat plain"),
            is_open,
            "{case}: {worktree:?}"
        );
        assert!(!worktree.contains("echo shell"), "{case}");
    }
}
