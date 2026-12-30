//! A terminal with somebody at it: a pseudo-terminal of the system's own, and what they type into it.

use super::home::{LIMIT, text};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Terminal {
    keyboard: File,
    shown: Arc<Mutex<Vec<u8>>>,
    program: Child,
}

impl Terminal {
    pub fn run(mut command: Command) -> Self {
        let (mut screen, mut inner) = (-1, -1);
        // SAFETY: both are valid places for a descriptor, and nothing else is asked for.
        let opened = unsafe {
            let nothing = std::ptr::null_mut();
            libc::openpty(
                &mut screen,
                &mut inner,
                nothing,
                nothing.cast(),
                nothing.cast(),
            )
        };
        assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
        // SAFETY: they were just opened, and nobody else has them.
        let (screen, inner) = unsafe { (File::from_raw_fd(screen), OwnedFd::from_raw_fd(inner)) };
        for it in [screen.as_raw_fd(), inner.as_raw_fd()] {
            // SAFETY: it is open.
            assert_eq!(
                unsafe { libc::fcntl(it, libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        command.stdin(inner.try_clone().unwrap());
        command.stdout(inner.try_clone().unwrap()).stderr(inner);
        let program = command.spawn().unwrap();
        // It has the terminal's other side open until then.
        drop(command);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (mut from, to) = (screen.try_clone().unwrap(), shown.clone());
        std::thread::spawn(move || {
            let mut piece = [0; 4096];
            while let Ok(length @ 1..) = from.read(&mut piece) {
                to.lock().unwrap().extend(&piece[..length]);
            }
        });
        Self {
            keyboard: screen,
            shown,
            program,
        }
    }

    pub fn shown(&self) -> String {
        text(&self.shown.lock().unwrap()).replace("\r\n", "\n")
    }

    /// What it has shown by the time that these words are there, from the end of `before` on.
    #[track_caller]
    pub fn sees(&self, before: &str, words: &str) -> String {
        let begun = Instant::now();
        loop {
            let shown = self.shown();
            let new = shown.strip_prefix(before).unwrap_or(&shown);
            if new.contains(words) {
                return shown;
            }
            assert!(begun.elapsed() < LIMIT, "no {words:?} in:\n{shown}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn enter(&mut self, line: &str) {
        self.keyboard.write_all(line.as_bytes()).unwrap();
        self.keyboard.write_all(b"\n").unwrap();
    }

    /// The end of the input, as Ctrl-D gives it.
    pub fn end_input(&mut self) {
        self.keyboard.write_all(&[4]).unwrap();
    }

    /// Whether it succeeded, and all that was shown.
    #[track_caller]
    pub fn end(mut self) -> (bool, String) {
        let begun = Instant::now();
        let status = loop {
            if let Some(status) = self.program.try_wait().unwrap() {
                break status;
            }
            if begun.elapsed() > LIMIT {
                self.program.kill().unwrap();
                panic!("it doesn't end:\n{}", self.shown());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // What it wrote last may still be on its way to the thread that reads it.
        std::thread::sleep(Duration::from_millis(200));
        (status.success(), self.shown())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}
