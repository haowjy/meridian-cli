//! The environment that a user's login shell sets up. Something that nobody at this machine starts gets it, such as a
//! spawn that another machine asks for. It may hold secrets, so it goes nowhere but to what is started.

use std::ffi::{CStr, CString, OsString};
use std::io::{self, Read};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// More is no environment: no program could be started with it.
const LONGEST: u64 = 8 << 20;

/// Of the user this program runs as, from the system's own list of them. What `$SHELL` says is of whoever started this
/// program.
pub struct LoginShell {
    shell: PathBuf,
    home: OsString,
    name: OsString,
}

impl LoginShell {
    /// Not on two threads at once.
    pub fn of_user() -> io::Result<Self> {
        let unknown = || {
            io::Error::new(
                io::ErrorKind::NotFound,
                "the system doesn't know this user's login shell",
            )
        };
        // SAFETY: `getpwuid` gives nothing or an entry that is good until the next such call.
        let text = |field: *const libc::c_char| match field.is_null() {
            true => CString::default(),
            false => unsafe { CStr::from_ptr(field) }.to_owned(),
        };
        // SAFETY: as above.
        let entry = unsafe { libc::getpwuid(libc::geteuid()).as_ref() }.ok_or_else(unknown)?;
        let [shell, home, name] = [entry.pw_shell, entry.pw_dir, entry.pw_name]
            .map(|it| OsString::from_vec(text(it).into_bytes()));
        if home.is_empty() {
            return Err(unknown());
        }
        Ok(Self {
            shell: match shell.is_empty() {
                true => "/bin/sh".into(),
                false => shell.into(),
            },
            home,
            name,
        })
    }

    /// For whoever misses a program on the `PATH` that it gives.
    pub fn about_path(&self) -> String {
        let shell = self.shell.display();
        let name = std::path::Path::new(&self.shell).file_name();
        let how = match name.and_then(|it| it.to_str()) {
            Some("zsh") => {
                "It reads .zshenv, .zprofile and .zlogin, and not .zshrc: the line that adds its directory belongs in \
                 ~/.zprofile"
            }
            Some("bash") => {
                "It reads .bash_profile, or .profile where there is none, and nothing in .bashrc that is only for an \
                 interactive shell: the line that adds its directory belongs in the first of these two that is there"
            }
            _ => {
                "It is asked as a login shell that isn't interactive: the line that adds its directory belongs in what \
                 that reads"
            }
        };
        format!("this user's login shell, {shell}. {how}")
    }

    /// Run it for this long at most, and end it with whatever it started that is still there.
    pub fn environment(&self, limit: Duration) -> io::Result<Vec<(String, String)>> {
        let shell = self.shell.display();
        let failed = |why: String| {
            io::Error::other(format!(
                "the environment for it can't be had from this machine's login shell, {shell}: {why}"
            ))
        };
        // Its start-up files may print anything before and after.
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |it| it.as_nanos());
        let mark = format!("meridian-{}-{now}", std::process::id());
        let script = format!("printf %s {mark}; /usr/bin/env -0; printf %s {mark}");
        let mut command = Command::new(&self.shell);
        command
            .args(["-l", "-c", &script])
            .env_clear()
            .env("HOME", &self.home)
            .env("USER", &self.name)
            .env("LOGNAME", &self.name)
            .env("SHELL", &self.shell)
            .env("TERM", "dumb")
            .env("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = command.spawn().map_err(|it| failed(it.to_string()))?;
        let mut output = child.stdout.take().expect("it is piped");
        let (sender, receiver) = mpsc::channel();
        let end = mark.clone().into_bytes();
        // On a thread of its own, as what the shell left behind can hold the pipe open for ever.
        let reader = move || {
            let mut said = Vec::new();
            let mut piece = [0; 8192];
            while said.len() as u64 <= LONGEST {
                match output.read(&mut piece) {
                    Ok(0) | Err(_) => break,
                    Ok(length) => said.extend_from_slice(&piece[..length]),
                }
                if between(&said, &end).is_some() {
                    break;
                }
            }
            let _ = sender.send(said);
        };
        let started = std::thread::Builder::new().spawn(reader);
        let said = started.map(|_| receiver.recv_timeout(limit));
        // It hasn't been waited for, so its number is still its own, and so is the group's.
        if let Ok(group) = libc::pid_t::try_from(child.id()) {
            // SAFETY: a system call that takes no pointer.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        let _ = child.wait();
        let said = said?.map_err(|_| {
            failed(format!(
                "it wasn't done after {} seconds. Look what its start-up files wait for",
                limit.as_secs()
            ))
        })?;
        let said = between(&said, mark.as_bytes());
        let said = said.ok_or_else(|| failed("it ended without giving one".to_owned()))?;
        Ok(parse(said))
    }
}

/// What is between the first two marks.
fn between<'a>(said: &'a [u8], mark: &[u8]) -> Option<&'a [u8]> {
    let find = |text: &[u8]| text.windows(mark.len()).position(|it| it == mark);
    let rest = &said[find(said)? + mark.len()..];
    Some(&rest[..find(rest)?])
}

/// Without what is only the shell's own. What isn't UTF-8 is left out, as for a caller here.
fn parse(said: &[u8]) -> Vec<(String, String)> {
    let each = said
        .split(|it| *it == 0)
        .filter_map(|it| std::str::from_utf8(it).ok());
    let each = each.filter_map(|it| it.split_once('='));
    let own = ["_", "SHLVL", "PWD", "OLDPWD"];
    let each = each.filter(|(name, _)| !name.is_empty() && !own.contains(name));
    each.map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::LoginShell;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// A shell whose start-up files do this, for whoever has this home.
    fn shell(home: &Path, startup: &str) -> LoginShell {
        let path = home.join("shell");
        let script = format!(
            "#!/bin/sh\n{startup}\n[ \"$1\" = -l ] || exit 9\nshift\nexec /bin/sh \"$@\"\n"
        );
        // Written by another process: what a test beside this one starts would inherit the open file, and a file that
        // is open for writing can't be run.
        let write = r#"printf %s "$1" > "$0" && chmod 755 "$0""#;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", write]).arg(&path).arg(script);
        assert!(command.status().unwrap().success());
        LoginShell {
            shell: path,
            home: home.into(),
            name: "someone".into(),
        }
    }

    fn environment(startup: &str, limit: Duration) -> Result<Vec<(String, String)>, String> {
        let home = tempfile::tempdir().unwrap();
        shell(home.path(), startup)
            .environment(limit)
            .map_err(|it| it.to_string())
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn it_is_what_the_start_up_files_set_whatever_they_print() {
        let startup = "export A='1\n2=3'\nexport PATH=\"/own:$PATH\"\necho welcome; echo A=9\ntrap 'echo bye' EXIT";
        let env = environment(startup, LONG).unwrap();
        let value = |name: &str| {
            env.iter()
                .find(|(it, _)| it == name)
                .map(|(_, it)| it.as_str())
        };
        assert_eq!(value("A"), Some("1\n2=3"));
        assert_eq!(value("USER"), Some("someone"));
        assert!(value("PATH").unwrap().starts_with("/own:/usr/local/bin"));
        // Nothing of whoever runs this test.
        for name in ["CARGO_MANIFEST_DIR", "PWD", "SHLVL", "_"] {
            assert_eq!(value(name), None, "{name}");
        }
    }

    #[test]
    fn one_that_hangs_is_ended_with_what_it_started() {
        let home = tempfile::tempdir().unwrap();
        let left = home.path().join("left");
        let startup = format!("(sleep 3; touch {}) &\nsleep 60", left.display());
        let begun = Instant::now();
        let why = shell(home.path(), &startup).environment(Duration::from_millis(500));
        let why = why.unwrap_err().to_string();
        assert!(
            begun.elapsed() < Duration::from_secs(3) && why.contains("wasn't done"),
            "{why}"
        );
        std::thread::sleep(Duration::from_secs(4));
        assert!(!left.exists());
    }

    /// `ssh-agent` and the like, which keep the shell's output open.
    #[test]
    fn what_a_start_up_file_leaves_running_holds_up_nobody() {
        let begun = Instant::now();
        environment("sleep 30 &", LONG).unwrap();
        assert!(begun.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn one_that_gives_nothing_is_said_to() {
        for (startup, words) in [
            ("exit 0", "without giving one"),
            ("echo no; kill $$", "without giving one"),
        ] {
            let why = environment(startup, LONG).unwrap_err();
            assert!(why.contains(words), "{why}");
        }
        let gone = LoginShell {
            shell: "/no/such/shell".into(),
            home: "/".into(),
            name: "x".into(),
        };
        let why = gone.environment(LONG).unwrap_err().to_string();
        assert!(why.contains("/no/such/shell"), "{why}");
    }
}
