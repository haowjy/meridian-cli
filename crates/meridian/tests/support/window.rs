//! A real CLI's TUI in a tmux of the test's own, and what a person types into it.

use super::home;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// A person's window, in a tmux server that ends with it.
pub struct Window(PathBuf);

#[allow(dead_code, reason = "not every test needs all of it")]
impl Window {
    pub fn open(socket: PathBuf, command: &Command) -> Self {
        let window = Self(socket);
        let mut tmux = window.tmux(&["-f", "/dev/null", "new-session", "-d"]);
        tmux.args(["-x", "140", "-y", "45", "-c"])
            .arg(command.get_current_dir().unwrap())
            .args(["env", "-i", "TERM=xterm-256color"]);
        for (name, value) in command.get_envs() {
            if let Some(value) = value {
                let both = [name.as_encoded_bytes(), b"=", value.as_encoded_bytes()].concat();
                tmux.arg(OsStr::from_bytes(&both));
            }
        }
        tmux.arg(command.get_program()).args(command.get_args());
        assert!(tmux.status().unwrap().success());
        window
    }

    pub fn tmux(&self, args: &[&str]) -> Command {
        let mut command = Command::new("tmux");
        command
            .env_remove("TMUX")
            .args(["-S".as_ref(), self.0.as_os_str()])
            .args(args);
        command.stderr(Stdio::null());
        command
    }

    pub fn screen(&self) -> String {
        let shown = self.tmux(&["capture-pane", "-p"]).output().unwrap();
        home::text(&shown.stdout)
    }

    #[track_caller]
    pub fn sees(&self, text: &str) {
        let start = Instant::now();
        while !self.screen().contains(text) {
            let screen = self.screen();
            assert!(start.elapsed() < home::LIMIT, "no {text:?} on:\n{screen}");
            sleep(Duration::from_millis(50));
        }
    }

    pub fn write(&self, text: &str) {
        self.tmux(&["send-keys", "-l", text]).status().unwrap();
        self.sees(text);
        // Right behind the text a key would be taken for a part of a paste.
        sleep(Duration::from_millis(500));
    }

    pub fn press(&self, key: &str) {
        self.tmux(&["send-keys", key]).status().unwrap();
    }

    pub fn enter(&self, text: &str) {
        self.write(text);
        self.press("Enter");
    }

    pub fn close(&self) {
        self.tmux(&["kill-server"]).status().unwrap();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]).status();
    }
}
