//! A person at a machine of their own, as far as Meridian can tell: what a limited agent starts gets the environment of its user's login
//! shell, which the system's list of users names. Here the daemon is told another user, or a test would reach the real accounts of
//! whoever runs it. **A daemon that this isn't loaded into must never start something for a limited caller.**

use super::home::{Home, in_runtime, said_by};
use meridian::transport;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const USERS: &str = r#"
#define _GNU_SOURCE
#include <pwd.h>
#include <stdlib.h>
#include <sys/types.h>
static struct passwd *of_the_test(uid_t uid) {
    static struct passwd person;
    char *home = getenv("TEST_PERSON");
    if (!home) abort();
    person.pw_uid = uid;
    person.pw_name = "person";
    person.pw_dir = home;
    person.pw_shell = "/bin/sh";
    return &person;
}
#ifdef __APPLE__
__attribute__((used, section("__DATA,__interpose")))
static struct { const void *new, *old; } swapped = { of_the_test, getpwuid };
#else
struct passwd *getpwuid(uid_t uid) { return of_the_test(uid); }
#endif
"#;

pub struct Person {
    pub home: Home,
    /// Their home directory, with what their login shell reads.
    pub directory: PathBuf,
    /// Around that, for whatever else isn't in the project.
    pub around: tempfile::TempDir,
    library: PathBuf,
    daemon: Option<Child>,
}

impl Person {
    /// Beside a home of Python Meridian's, as it is for those who have both.
    pub fn new() -> Self {
        outside_of_tmp();
        let mut person = Self::of(Home::new());
        let mut place = tempfile::Builder::new();
        let root = place.prefix(".meridian-next").tempdir_in(&person.directory);
        person.home.root = root.unwrap();
        person
    }

    /// Of a home that is there already, and has no daemon. The project becomes a repository with a commit.
    pub fn of(home: Home) -> Self {
        let around = tempfile::tempdir().unwrap();
        let work = home.work.path();
        git(work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("lib.rs"), "code\n").unwrap();
        git(work, &["add", "-A"]);
        git(work, &["commit", "-qm", "begin"]);
        let place = around.path().canonicalize().unwrap();
        let directory = place.join("person");
        std::fs::create_dir(&directory).unwrap();
        let (source, library) = (place.join("users.c"), place.join("users.so"));
        std::fs::write(&source, USERS).unwrap();
        let mut compiler = Command::new("cc");
        let made = compiler.args(["-shared", "-fPIC", "-o"]);
        assert!(made.args([&library, &source]).status().unwrap().success());
        Self {
            home,
            directory,
            around,
            library,
            daemon: None,
        }
    }

    /// What finds their own programs first, and then those of these tests.
    pub fn path(&self) -> String {
        let command = self.home.command(&[]);
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap().1;
        let path = path.unwrap().to_str().unwrap();
        format!("{}:{path}", self.directory.join("bin").display())
    }

    /// What their login shell sets, beside that.
    pub fn log_in_with(&self, variables: &[(&str, String)]) {
        let mut profile = format!("export PATH='{}'\n", self.path());
        for (name, value) in variables {
            profile += &format!("export {name}='{value}'\n");
        }
        std::fs::write(self.directory.join(".profile"), profile).unwrap();
    }

    /// A program of theirs that a shell runs.
    pub fn install(&self, name: &str, lines: &str) {
        use std::os::unix::fs::PermissionsExt;
        let file = self.directory.join("bin").join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("#!/bin/sh\n{lines}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Before anything else in the home, or once the one before is killed.
    pub fn start_daemon(&mut self) {
        let mut daemon = self.home.command(&["daemon"]);
        daemon
            .env("HOME", &self.directory)
            .env("TEST_PERSON", &self.directory)
            .env("LD_PRELOAD", &self.library)
            .env("DYLD_INSERT_LIBRARIES", &self.library)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        self.daemon = Some(daemon.spawn().unwrap());
        // Until it listens, whoever asks for something would start another one.
        let limit = Instant::now() + super::home::LIMIT;
        let place = transport::Home::open(self.home.root.path()).unwrap();
        while in_runtime(place.connect()).is_err() {
            assert!(Instant::now() < limit, "the daemon doesn't listen");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Without a chance to clean up.
    pub fn kill_daemon(&mut self) {
        let mut daemon = self.daemon.take().unwrap();
        daemon.kill().unwrap();
        daemon.wait().unwrap();
    }

    /// As they run it themselves.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = self.home.command(args);
        for name in ["CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
            command.env_remove(name);
        }
        command
            .env("HOME", &self.directory)
            .env("PATH", self.path());
        command
    }

    /// Whether it succeeded, and all that it said.
    pub fn try_run(&self, args: &[&str]) -> (bool, String) {
        said(self.command(args))
    }

    #[track_caller]
    pub fn run(&self, args: &[&str]) -> String {
        let (done, said) = self.try_run(args);
        assert!(done, "{args:?}: {said}");
        said
    }
}

/// The sandboxes treat `/tmp` on their own. For all directories that this program makes from now on.
pub fn outside_of_tmp() {
    static PLACE: OnceLock<PathBuf> = OnceLock::new();
    PLACE.get_or_init(|| {
        let cache = std::env::home_dir().unwrap().join(".cache");
        std::fs::create_dir_all(&cache).unwrap();
        tempfile::env::override_temp_dir(&cache).unwrap();
        cache
    });
}

pub fn said(mut command: Command) -> (bool, String) {
    let output = said_by(&mut command);
    let said = super::home::text(&output.stdout) + &super::home::text(&output.stderr);
    (output.status.success(), said)
}

pub fn git(directory: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=a", "-c", "user.email=a@example.invalid"];
    let mut git = Command::new("git");
    let git = git.args(who).args(args).current_dir(directory);
    let done = git.env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
    super::home::text(&done.stdout)
}
