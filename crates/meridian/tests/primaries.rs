//! Chats through the command line: a fake TUI that has a terminal to itself, with `meridian-next` and the
//! daemon killed beside it.

#[path = "support/home.rs"]
mod home;

use home::{Home, kill, text};
use meridian::wire::Status;
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;

const TUI: [&str; 7] = [
    "chat",
    "--harness",
    "fake",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
    "--arg",
    "--tui",
];

/// Its streams are pipes here, which it inherits as it does a terminal, so this runs on every system.
#[test]
fn a_chat_outlives_what_runs_beside_it_and_can_be_continued() {
    let home = Home::new();
    let chat = |args: &[&str]| {
        let mut command = home.command(args);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut chat = command.spawn().unwrap();
        let mut lines = BufReader::new(chat.stdout.take().unwrap()).lines();
        let first = lines.next().unwrap().unwrap();
        (chat, lines, first)
    };
    let (mut next, mut lines, _) = chat(&TUI);
    let begun = home.show("c1");
    assert_eq!(begun.status, Status::Running);
    assert!(begun.assignment.is_empty() && begun.native_id.is_some() && !begun.ended);
    for args in [
        &["--continue", "c1"][..],
        &["message", "c1", "hello"],
        &["spawn", "cancel", "c1"],
        &["spawn", "wait", "c1"],
    ] {
        let refusal = home.refusal(args);
        let expected = ["is still running", "is a person's chat"];
        assert!(expected.iter().any(|it| refusal.contains(it)), "{refusal}");
    }
    home.kill_daemon();
    writeln!(next.stdin.as_mut().unwrap(), "exit 7").unwrap();
    assert!(lines.next().is_none());
    assert_eq!(next.wait().unwrap().code(), Some(7));
    // Without a wait: the command ends only once the chat has.
    let ended = home.show("c1");
    assert!(ended.ended);
    assert_eq!((ended.status, ended.exit_code), (Status::Failed, Some(7)));

    let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
    assert!(!journal.contains("c1.1."), "a token is on disk: {journal}");

    let (mut next, mut lines, _) = chat(&["--continue", "c1"]);
    let continued = home.show("c1");
    assert_eq!(continued.status, Status::Running);
    assert_eq!(continued.native_id, begun.native_id);
    let mut stdin = next.stdin.take().unwrap();
    kill(next.id());
    next.wait().unwrap();
    writeln!(stdin, "still here").unwrap();
    assert_eq!(lines.next().unwrap().unwrap(), "got: still here");
    assert!(!home.show("c1").ended);
    drop(stdin);
    let ended = home.end("c1");
    assert_eq!((ended.exit_code, ended.exit_signal), (None, None));
    assert_eq!(ended.status, Status::Failed, "nobody knows how it went");
}

#[test]
fn a_tui_that_cannot_start_ends_its_chat_at_once() {
    let home = Home::new();
    let refused = home.refusal(&["--harness", "fake", "--program", "no-such-program"]);
    assert!(refused.contains("no-such-program"), "{refused}");
    let state = home.show("c1");
    assert!(state.ended, "{state:?}");
    assert_eq!(state.reason.as_deref(), Some("the TUI couldn't be started"));
    let refused = home.refusal(&["--harness", "codex"]);
    assert!(refused.contains("not wired yet"), "{refused}");
    let output = home.output(&["spawn", "show", "c2"]);
    assert!(text(&output.stderr).contains("no thread c2"));
}

/// In a real terminal.
#[cfg(unix)]
mod unix {
    use super::*;
    use crate::home::LIMIT;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::mpsc::{Receiver, channel};

    /// A terminal and the shell that leads it.
    struct Terminal {
        shell: Child,
        keyboard: Option<File>,
        screen: Receiver<String>,
        /// What came after the last thing that was waited for.
        seen: String,
    }

    impl Terminal {
        /// As a person has it: the shell gives the terminal to one job at a time.
        fn new(home: &Home) -> Self {
            Self::open(home, &["-i"])
        }

        fn open(home: &Home, shell: &[&str]) -> Self {
            let (mut master, mut slave) = (-1, -1);
            // SAFETY: both numbers are written to, and each descriptor is owned here alone.
            let (master, slave) = unsafe {
                let (name, settings, size) = (
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                let opened = libc::openpty(&mut master, &mut slave, name, settings, size);
                assert_eq!(opened, 0);
                libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
                (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
            };
            let mut command = Command::new("sh");
            for (name, value) in home.command(&[]).get_envs() {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
            command
                .args(shell)
                .env("PS1", "$ ")
                .env_remove("ENV")
                .env("HC_TERMINAL_ID", "t9")
                .env_remove("TMUX_PANE")
                .current_dir(home.work.path())
                .stdin(slave.try_clone().unwrap())
                .stdout(slave.try_clone().unwrap())
                .stderr(slave);
            // SAFETY: both calls are async-signal-safe.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let shell = command.spawn().unwrap();
            // It holds the terminal's other end, which has to close with the shell.
            drop(command);
            let mut output = master.try_clone().unwrap();
            let (sender, screen) = channel();
            std::thread::spawn(move || {
                let mut bytes = [0; 4096];
                while let Ok(read @ 1..) = std::io::Read::read(&mut output, &mut bytes) {
                    let _ = sender.send(String::from_utf8_lossy(&bytes[..read]).into_owned());
                }
            });
            Self {
                shell,
                keyboard: Some(master),
                screen,
                seen: String::new(),
            }
        }

        fn press(&mut self, keys: &str) {
            let keyboard = self.keyboard.as_mut().unwrap();
            keyboard.write_all(keys.as_bytes()).unwrap();
        }

        fn enter(&mut self, line: &str) {
            self.press(&format!("{line}\n"));
        }

        /// Returns the rest of its line.
        fn wait_for(&mut self, wanted: &str) -> String {
            loop {
                if let Some((_, after)) = self.seen.split_once(wanted)
                    && let Some((line, rest)) = after.split_once('\n')
                {
                    let line = line.trim_end().to_owned();
                    self.seen = rest.to_owned();
                    return line;
                }
                let more = self.screen.recv_timeout(LIMIT);
                self.seen += &more.unwrap_or_else(|_| panic!("no {wanted:?} in {:?}", self.seen));
            }
        }

        /// Returns the TUI's PID.
        fn start(&mut self, home: &Home, args: &[&str]) -> u32 {
            let program = home.program.display();
            self.enter(&format!("{program} {}", args.join(" ")));
            pid(&format!("READY{}", self.wait_for("READY")))
        }

        /// Type at the TUI, and see that it answers.
        fn talk(&mut self, words: &str) {
            self.enter(words);
            self.wait_for(&format!("got: {words}"));
        }

        /// End the TUI with this code, which `meridian-next` passes on to the shell.
        fn finish(&mut self, handle: &str, code: i32) {
            self.enter(&format!("exit {code}"));
            self.wait_for(&format!("To continue: meridian-next --continue {handle}"));
            self.enter("echo code-$?");
            self.wait_for(&format!("code-{code}"));
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            drop(self.keyboard.take());
            let _ = self.shell.kill();
            let _ = self.shell.wait();
        }
    }

    /// The PID in the TUI's first line.
    fn pid(line: &str) -> u32 {
        let mut words = line.split_whitespace();
        let pid = words.nth(1).and_then(|pid| pid.parse().ok());
        pid.unwrap_or_else(|| panic!("no PID in {line:?}"))
    }

    fn parent(pid: u32) -> u32 {
        let mut ps = Command::new("ps");
        ps.args(["-o", "ppid=", "-p", &pid.to_string()]);
        text(&ps.output().unwrap().stdout).parse().unwrap()
    }

    #[test]
    fn a_tui_has_the_terminal_to_itself() {
        let home = Home::new();
        let mut terminal = Terminal::new(&home);
        terminal.enter("export MERIDIAN_SECRET_KEY=hush CLAUDECODE=1");
        let tui = terminal.start(&home, &TUI);
        let next = parent(tui);
        terminal.talk("hello");
        let token = "MERIDIAN_NEXT_TOKEN";
        terminal.enter(&format!("env {token}"));
        assert!(terminal.wait_for(&format!("{token} is")).contains("c1.1."));
        for name in ["MERIDIAN_SECRET_KEY", "CLAUDECODE"] {
            terminal.enter(&format!("env {name}"));
            assert_eq!(terminal.wait_for(&format!("{name} is")), " None");
        }

        terminal.press("\x03");
        terminal.wait_for("interrupted");
        terminal.talk("after Ctrl-C");
        assert_eq!(parent(tui), next, "Ctrl-C ended meridian-next");

        let size = libc::winsize {
            ws_row: 33,
            ws_col: 101,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let keyboard = terminal.keyboard.as_ref().unwrap().as_raw_fd();
        // SAFETY: `size` outlives the call.
        assert_eq!(unsafe { libc::ioctl(keyboard, libc::TIOCSWINSZ, &size) }, 0);
        terminal.wait_for("window: 101x33");

        terminal.press("\x1a");
        // The shell has the terminal again only once both are stopped.
        terminal.wait_for("Stopped");
        terminal.enter("echo shell-$((40 + 2))");
        terminal.wait_for("shell-42");
        assert!(!home.show("c1").ended);
        terminal.enter("fg");
        terminal.talk("after fg");
        terminal.finish("c1", 3);
        let ended = home.show("c1");
        assert!(ended.ended);
        assert_eq!((ended.exit_code, ended.exit_signal), (Some(3), None));
        let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
        assert!(journal.contains(r#""terminal":{"kind":"herdr","id":"t9""#));
    }

    #[test]
    fn closing_the_terminal_ends_the_chat() {
        let home = Home::new();
        let mut terminal = Terminal::new(&home);
        terminal.start(&home, &TUI);
        terminal.talk("hello");
        drop(terminal);
        assert!(home.end("c1").ended);
    }

    #[test]
    fn a_tui_keeps_its_terminal_when_meridian_next_is_killed() {
        let home = Home::new();
        let program = home.program.display();
        // This shell has no jobs, so it doesn't take the terminal back for itself.
        let script = format!("{program} {}; echo it died; sleep 30", TUI.join(" "));
        let mut terminal = Terminal::open(&home, &["-c", &script]);
        let tui = pid(&format!("READY{}", terminal.wait_for("READY")));
        kill(parent(tui));
        terminal.wait_for("it died");
        terminal.talk("alone");
        assert!(!home.show("c1").ended);
        terminal.enter("exit 0");
        let ended = home.end("c1");
        assert_eq!((ended.exit_code, ended.exit_signal), (None, None));
    }

    #[test]
    fn a_chat_goes_on_while_the_daemon_is_killed_and_replaced() {
        let mut home = Home::new();
        let installed = home.work.path().join("installed");
        let next = home.work.path().join("next");
        std::fs::copy(&home.program, &installed).unwrap();
        std::fs::copy(&home.program, &next).unwrap();
        home.program = installed.clone();
        let mut terminal = Terminal::new(&home);
        terminal.start(&home, &TUI);
        let first = home.daemon();
        home.kill_daemon();
        terminal.talk("without a daemon");
        assert_eq!(home.show("c1").status, Status::Running);
        let second = home.daemon();
        assert_ne!(second, first);

        std::fs::rename(&next, &installed).unwrap();
        terminal.talk("with a new build there");
        assert_eq!(home.show("c1").status, Status::Running);
        assert_ne!(home.daemon(), second, "the old build's daemon stayed");
        terminal.finish("c1", 0);
        let ended = home.show("c1");
        assert_eq!((ended.status, ended.exit_code), (Status::Ok, Some(0)));
        terminal.start(&home, &["--continue", "c1"]);
        terminal.talk("again");
        terminal.finish("c1", 0);
    }
}
