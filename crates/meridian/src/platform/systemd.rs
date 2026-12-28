//! A service of the user's own systemd.
//!
//! **systemd may forget the unit only once the daemon has stopped** (`systemd::remove`). Without the unit's
//! `KillMode` it ends every spawn that the service's daemon started. `Home::service_turn` keeps anyone from starting
//! it meanwhile.
//!
//! **On Linux the unit's file is in the home**, and systemd has links to it. `systemctl disable` needs that file, so
//! a home deleted before its service was removed leaves dead links in `~/.config/systemd/user`.

use super::rename;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What `systemctl` exits with for a unit that isn't there.
const NOT_LOADED: i32 = 5;

struct Answer {
    code: Option<i32>,
    text: String,
    problem: String,
}

impl Answer {
    fn done(self) -> io::Result<String> {
        match self.code {
            Some(0) => Ok(self.text),
            _ => Err(io::Error::other(self.problem)),
        }
    }
}

fn systemctl(args: &[&OsStr]) -> io::Result<Answer> {
    let mut command = Command::new("systemctl");
    command.arg("--user").args(args).stdin(Stdio::null());
    // A program outside every login session, such as a cron job, isn't told where the user's systemd is.
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        // SAFETY: it only reads this process's user.
        let user = unsafe { libc::geteuid() };
        command.env("XDG_RUNTIME_DIR", format!("/run/user/{user}"));
    }
    let output = command.output()?;
    Ok(Answer {
        code: output.status.code(),
        text: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        problem: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

fn property(name: &str, property: &str) -> io::Result<String> {
    let args = ["show", "--value", "--property", property, name];
    systemctl(&args.map(OsStr::new))?.done()
}

pub fn check() -> io::Result<()> {
    let asked = systemctl(&["show", "--property=Version"].map(OsStr::new));
    let Err(error) = asked.and_then(Answer::done) else {
        return Ok(());
    };
    let problem =
        format!("a service needs systemd running for this user, and here it isn't: {error}");
    Err(io::Error::new(io::ErrorKind::Unsupported, problem))
}

/// It stays in the home, and systemd's directory has links to it: that directory is the manager's to know,
/// and a unit whose home was deleted is gone too.
fn unit(name: &str, files: &Path) -> PathBuf {
    files.join(format!("{name}.service"))
}

/// Something in double quotes that systemd reads back as it was.
fn quoted(text: &OsStr) -> io::Result<String> {
    let plain = text.to_str().filter(|it| !it.contains(char::is_control));
    let plain = plain.ok_or_else(|| {
        let problem = format!("systemd can't be given the path {}", text.display());
        io::Error::new(io::ErrorKind::InvalidInput, problem)
    })?;
    let escaped = plain.replace('\\', r"\\").replace('"', "\\\"");
    Ok(escaped.replace('%', "%%"))
}

pub fn install(name: &str, files: &Path, program: &Path, args: &[&OsStr]) -> io::Result<()> {
    // The colon keeps systemd from reading a `$` as a variable.
    let mut start = format!("\":{}\"", quoted(program.as_os_str())?);
    for arg in args {
        start += &format!(" \"{}\"", quoted(arg)?);
    }
    // KillMode and OOMPolicy as in `start_service`. A limit on starts would leave it down for good.
    let text = format!(
        "[Unit]
Description=Meridian's daemon ({name})
StartLimitIntervalSec=0

[Service]
Type=exec
ExecStart={start}
Restart=always
RestartPreventExitStatus=0
RestartSec=10
KillMode=process
OOMPolicy=continue

[Install]
WantedBy=default.target
"
    );
    let path = unit(name, files);
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)?;
    rename(&temporary, &path)?;
    // It reads the unit anew as well.
    systemctl(&["enable".as_ref(), path.as_os_str()])?.done()?;
    Ok(())
}

/// Returns before it has started: `start` would wait with systemd while that leaves a pause before it starts one
/// that ended, which only `restart` cuts short.
pub fn start(name: &str) -> io::Result<()> {
    let waits = property(name, "SubState")?.starts_with("auto-restart");
    let verb = if waits { "restart" } else { "start" };
    let args = ["--no-block", verb, name];
    systemctl(&args.map(OsStr::new))?.done().map(drop)
}

pub fn stop(name: &str) -> io::Result<()> {
    match systemctl(&["stop", name].map(OsStr::new))? {
        Answer {
            code: Some(NOT_LOADED),
            ..
        } => Ok(()),
        answer => answer.done().map(drop),
    }
}

pub fn remove(name: &str, files: &Path) -> io::Result<()> {
    let path = unit(name, files);
    if !path.exists() {
        return Ok(());
    }
    // It must have stopped before systemd forgets the unit, which `disable --now` does the other way round: without
    // its KillMode, systemd ends every spawn along with the daemon.
    stop(name)?;
    // Both need the unit's file, so that goes after them. After a failure here removing again goes on.
    systemctl(&["disable", name].map(OsStr::new))?.done()?;
    // One that failed is remembered otherwise. It is refused for one that didn't.
    systemctl(&["reset-failed", name].map(OsStr::new))?;
    fs::remove_file(&path)?;
    systemctl(&["daemon-reload".as_ref()])?.done().map(drop)
}

pub fn is_known(name: &str) -> io::Result<bool> {
    Ok(property(name, "LoadState")? == "loaded")
}

/// Whether the service's program runs now. Not in the pause before it is started again.
pub fn has_process(name: &str) -> io::Result<bool> {
    Ok(property(name, "MainPID")? != "0")
}

pub fn starts() -> String {
    let starts = match super::linux::lingers() {
        true => "It starts when this machine starts.",
        false => "It starts when you log in, and ends when you have logged out everywhere.",
    };
    starts.to_owned()
}
