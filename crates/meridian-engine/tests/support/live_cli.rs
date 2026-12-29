//! What every live test starts a real CLI with, and what takes away again what that CLI saved.
//!
//! A CLI whose sign-in can be handed to a scratch home or account gets one, which is deleted. One that keeps its
//! sign-in where only it can renew it runs in the person's own account. Its sessions are then found by the
//! directory that they worked in, whose name nothing else has, however the test ended.

#![allow(
    dead_code,
    unused_imports,
    reason = "each live test uses what its CLI needs"
)]

#[path = "driven_cli.rs"]
mod driven_cli;

pub use driven_cli::{DrivenCli, drain, ending};

use meridian_engine::adapter::{HarnessKind, LaunchRequest, Sandbox, SandboxPolicy, SessionMode};
use meridian_engine::{ResolvedCommand, resolve_executable};
use serde_json::Value;
use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

/// Where Antigravity keeps its settings and sessions, in a home.
pub const AGY_SETTINGS: &str = ".gemini/antigravity-cli";

pub struct LiveCli {
    pub name: &'static str,
    resolved: ResolvedCommand,
    /// Beside the test's own environment.
    pub env: Vec<(OsString, OsString)>,
    /// The variable that names its account directory, and that directory.
    pub account: Option<(&'static str, PathBuf)>,
    /// Where it saves sessions in the person's own account: a directory for each one that it worked in.
    pub projects: Option<PathBuf>,
    scratch: TempDir,
    temp_place: TempDir,
    records: Cell<u32>,
}

impl LiveCli {
    /// The CLI that a person starts by this name. Without it the test fails: one that passed would say that
    /// the CLI works.
    pub fn new(name: &'static str) -> Self {
        let resolved = resolve_executable(Path::new(name), None);
        let resolved = resolved.unwrap_or_else(|why| panic!("{name} isn't installed here: {why}"));
        // Letters and digits alone, which every CLI leaves as they are in the names it makes of a path.
        let scratch = tempfile::Builder::new()
            .prefix("meridianlive")
            .rand_bytes(12)
            .tempdir()
            .unwrap();
        let mut live = Self {
            name,
            resolved,
            env: Vec::new(),
            account: None,
            projects: None,
            scratch,
            temp_place: driven_cli::temp_place(),
            records: Cell::new(0),
        };
        live.directory("work");
        live.give_account();
        live
    }

    fn give_account(&mut self) {
        let home = std::env::home_dir().unwrap();
        let own = |variable: &str, usual: &str| {
            std::env::var_os(variable).map_or_else(|| home.join(usual), PathBuf::from)
        };
        match self.name {
            // It renews its sign-in by replacing the file, which a scratch account would keep to itself.
            "claude" => self.projects = Some(own("CLAUDE_CONFIG_DIR", ".claude").join("projects")),
            "grok" => {
                self.account = Some(("GROK_HOME", self.directory("account")));
                let sign_in = own("GROK_HOME", ".grok").join("auth.json");
                self.env.push(("GROK_AUTH_PATH".into(), sign_in.into()));
                // From the person's own home it takes Claude Code's permissions and hooks.
                self.give_home();
            }
            "codex" => {
                let account = self.directory("account");
                let sign_in = account.join("auth.json");
                let own = own("CODEX_HOME", ".codex").join("auth.json");
                // A link, so that a renewed sign-in reaches the person's own account.
                #[cfg(unix)]
                std::os::unix::fs::symlink(own, sign_in).unwrap();
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(own, sign_in).unwrap();
                self.account = Some(("CODEX_HOME", account));
            }
            "pi" => {
                let account = self.directory("account");
                // A copy, since only API keys are used, which Pi doesn't renew.
                let own = own("PI_CODING_AGENT_DIR", ".pi/agent").join("auth.json");
                fs::copy(own, account.join("auth.json")).expect("Pi isn't signed in");
                self.account = Some(("PI_CODING_AGENT_DIR", account));
            }
            "agy" => {
                self.give_home();
                let settings = self.directory(&format!("home/{AGY_SETTINGS}"));
                // Its sign-in is in the system's keyring, or in a file beside its settings. An empty file above
                // them says which.
                let own = home.join(AGY_SETTINGS);
                for (from, to) in [
                    (own.as_path(), settings.as_path()),
                    (own.parent().unwrap(), settings.parent().unwrap()),
                ] {
                    for entry in fs::read_dir(from).expect("agy isn't signed in").flatten() {
                        let name = entry.file_name();
                        if ["antigravity-oauth-token", "antigravity-unified-session"]
                            .iter()
                            .any(|it| name.to_string_lossy().starts_with(it))
                        {
                            fs::copy(entry.path(), to.join(name)).unwrap();
                        }
                    }
                }
            }
            // Its sign-in is in the database that holds its sessions too.
            "opencode" => {}
            other => panic!("live tests don't know where {other} keeps its account"),
        }
    }

    /// With none of the person's own settings, which allow different things on each machine.
    fn give_home(&mut self) {
        let home = self.directory("home");
        let variables = ["HOME", "USERPROFILE"].map(|name| (name.into(), home.clone().into()));
        self.env.extend(variables);
    }

    /// A new directory, or one made before, that is gone after the test.
    pub fn directory(&self, name: &str) -> PathBuf {
        let path = self.scratch.path().join(name);
        fs::create_dir_all(&path).unwrap();
        path.canonicalize().unwrap()
    }

    /// It reads, and asks for everything else.
    pub fn ask_first(&self) -> Option<Sandbox> {
        Some(Sandbox {
            policy: SandboxPolicy::read_and_ask(),
            ledger: self.directory("ledger"),
            temp_dir: driven_cli::real(&self.temp_place),
            server: None,
        })
    }

    /// The directory that the CLI works in.
    pub fn work(&self) -> PathBuf {
        self.directory("work")
    }

    /// For an attempt's record: a new one each time.
    pub fn record(&self) -> PathBuf {
        self.records.set(self.records.get() + 1);
        self.directory("records")
            .join(self.records.get().to_string())
    }

    pub fn request(&self, kind: HarnessKind, mode: SessionMode) -> LaunchRequest {
        // As the daemon gives it: with `\\?\` on Windows.
        let work = fs::canonicalize(self.work()).unwrap();
        let mut request = LaunchRequest::new(kind, mode, work);
        request.extra_env = self.env.clone();
        request.own_dir = Some(self.directory("own"));
        request.account_dir = self
            .account
            .as_ref()
            .map(|(_, directory)| directory.clone());
        request
    }

    pub fn start(&self, request: &LaunchRequest) -> DrivenCli {
        DrivenCli::start(request, &self.record())
    }

    /// Its whole environment, for a start without an adapter.
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let account = self.account.iter();
        let account = account.map(|(name, directory)| ((*name).into(), directory.into()));
        let set: Vec<_> = self.env.iter().cloned().chain(account).collect();
        std::env::vars_os()
            .filter(|(name, _)| name != "CLAUDECODE" && !set.iter().any(|(it, _)| it == name))
            .chain(set.iter().cloned())
            .collect()
    }

    /// As a person runs it, without the engine.
    pub fn command(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Command {
        let mut command = Command::new(&self.resolved.program);
        command.args(&self.resolved.args).args(args);
        command.env_clear().envs(self.environment());
        command.current_dir(self.work()).stdin(Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let output = self.command(args).output().map_err(|it| it.to_string())?;
        match output.status.success() {
            true => Ok(output.stdout),
            false => Err(format!("{args:?}: {output:?}")),
        }
    }

    fn delete_sessions(&self) -> Result<(), String> {
        let ours = self.scratch.path().file_name().unwrap().to_str().unwrap();
        if self.name == "opencode" {
            let listed = self.run(&["session", "list", "--standalone", "--format", "json"])?;
            // It prints nothing when there is none.
            let listed = match listed.trim_ascii() {
                b"" => Vec::new(),
                listed => {
                    serde_json::from_slice::<Vec<Value>>(listed).map_err(|it| it.to_string())?
                }
            };
            for session in listed {
                let directory = session["directory"]
                    .as_str()
                    .ok_or("a session names no directory")?;
                if directory.contains(ours) {
                    let id = session["id"].as_str().ok_or("a session has no ID")?;
                    self.run(&["session", "delete", "--standalone", id])?;
                }
            }
        }
        let in_directory = |error: io::Error, it: &Path| format!("{}: {error}", it.display());
        if let Some(projects) = &self.projects {
            for project in fs::read_dir(projects).map_err(|it| in_directory(it, projects))? {
                let project = project.map_err(|it| in_directory(it, projects))?.path();
                if project.to_string_lossy().contains(ours) {
                    fs::remove_dir_all(&project).map_err(|it| in_directory(it, &project))?;
                }
            }
        }
        // `TempDir` would say nothing of what it can't delete.
        let scratch = self.scratch.path();
        fs::remove_dir_all(scratch).map_err(|it| in_directory(it, scratch))
    }
}

impl Drop for LiveCli {
    fn drop(&mut self) {
        let Err(left) = self.delete_sessions() else {
            return;
        };
        let left = format!("{}: sessions may be left: {left}", self.name);
        // A second panic would end the tests that still run.
        match std::thread::panicking() {
            true => eprintln!("{left}"),
            false => panic!("{left}"),
        }
    }
}

/// A shell command that waits and then prints `<word>-42`. Each shell that a CLI may take on this system reads it
/// alike. On Windows it has no quotes, which some CLIs escape so that `cmd.exe` misreads them. Elsewhere the text
/// is not in the command, so that no model can answer with it unrun.
pub fn wait_and_say(seconds: u32, word: &str) -> String {
    match cfg!(windows) {
        true => format!("powershell -NoProfile -Command Start-Sleep {seconds}; echo {word}-42"),
        false => format!("sleep {seconds}; echo {word}-$((40+2))"),
    }
}

/// A shell command that prints `<word>-42` once the file that comes with it is there. The test makes that, so nothing
/// depends on how fast a model answers. Without it the command ends after five minutes.
pub fn wait_to_say(directory: &Path, word: &str) -> (String, PathBuf) {
    let (name, command, script) = match cfg!(windows) {
        true => (
            "wait.ps1",
            "powershell -NoProfile -ExecutionPolicy Bypass -File wait.ps1",
            "foreach ($i in 1..300) { if (Test-Path go) { break }; Start-Sleep 1 }",
        ),
        false => (
            "wait.sh",
            "sh wait.sh",
            "i=0; while [ ! -e go ] && [ $((i += 1)) -le 300 ]; do sleep 1; done",
        ),
    };
    fs::write(directory.join(name), format!("{script}\necho {word}-42\n")).unwrap();
    (command.into(), directory.join("go"))
}
