//! An agent of the user's own launchd, in the session of whoever is logged in at the screen: only there can a
//! CLI reach the login keychain.

use super::rename;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn session() -> String {
    // SAFETY: it only reads this process's user.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn target(name: &str) -> String {
    format!("{}/{name}", session())
}

fn launchctl(args: &[&OsStr]) -> io::Result<String> {
    let output = Command::new("/bin/launchctl").args(args).output()?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let problem = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(io::Error::other(problem))
}

/// What launchd says about it, if it is loaded.
fn loaded(name: &str) -> Option<String> {
    launchctl(&["print".as_ref(), target(name).as_ref()]).ok()
}

pub fn check() -> io::Result<()> {
    if launchctl(&["print".as_ref(), session().as_ref()]).is_ok() {
        return Ok(());
    }
    let problem = "a service needs you to be logged in at this Mac's screen, not only over ssh";
    Err(io::Error::new(io::ErrorKind::Unsupported, problem))
}

/// Only what is in this directory is loaded at the next login.
fn agent(name: &str) -> io::Result<PathBuf> {
    let home = std::env::home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
    Ok(home.join(format!("Library/LaunchAgents/{name}.plist")))
}

fn string(text: &OsStr) -> io::Result<String> {
    let plain = text.to_str().filter(|it| !it.contains(char::is_control));
    let plain = plain.ok_or_else(|| {
        let problem = format!("launchd can't be given the path {}", text.display());
        io::Error::new(io::ErrorKind::InvalidInput, problem)
    })?;
    let escaped = plain.replace('&', "&amp;").replace('<', "&lt;");
    Ok(format!("<string>{escaped}</string>"))
}

pub fn install(name: &str, _files: &Path, program: &Path, args: &[&OsStr]) -> io::Result<()> {
    let mut words = string(program.as_os_str())?;
    for arg in args {
        words += &string(arg)?;
    }
    // launchd leaves 10 seconds between two starts by itself. It slows down what isn't `Interactive`, and
    // every CLI with it.
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{name}</string>
  <key>ProgramArguments</key><array>{words}</array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>AbandonProcessGroup</key><true/>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#
    );
    let path = agent(name)?;
    fs::create_dir_all(path.parent().expect("it is in a directory"))?;
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)?;
    rename(&temporary, &path)
}

pub fn start(name: &str) -> io::Result<()> {
    // `kickstart` would wait with launchd while that leaves a pause before it starts one that ended. One that is
    // loaded anew has none.
    if loaded(name).is_some_and(|it| it.contains("state = spawn scheduled")) {
        stop(name)?;
    }
    let target = target(name);
    let kickstart = || launchctl(&["kickstart".as_ref(), target.as_ref()]);
    if kickstart().is_ok() {
        return Ok(());
    }
    // Stopping it unloaded it.
    let path = agent(name)?;
    let bootstrap = launchctl(&["bootstrap".as_ref(), session().as_ref(), path.as_os_str()]);
    // Another program may have loaded it just now.
    kickstart().or(bootstrap).map(drop)
}

/// By unloading it: launchd would start one that keeps failing again.
pub fn stop(name: &str) -> io::Result<()> {
    /// launchd kills it after 20 seconds.
    const LIMIT: Duration = Duration::from_secs(30);
    let begun = Instant::now();
    while loaded(name).is_some() {
        // It fails while one that was asked before is still leaving.
        let asked = launchctl(&["bootout".as_ref(), target(name).as_ref()]);
        if begun.elapsed() > LIMIT {
            return asked.map(drop);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

pub fn remove(name: &str, _files: &Path) -> io::Result<()> {
    // Its file goes first: it is all that is there while nobody is logged in.
    match fs::remove_file(agent(name)?) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    stop(name)
}

pub fn is_known(name: &str) -> io::Result<bool> {
    agent(name)?.try_exists()
}

/// Whether the service's program runs now. Not in the pause before it is started again.
pub fn has_process(name: &str) -> io::Result<bool> {
    Ok(loaded(name).is_some_and(|it| it.contains("\n\tpid = ")))
}

pub fn starts() -> String {
    "It starts when you log in at this Mac's screen, not when the machine starts.".to_owned()
}
