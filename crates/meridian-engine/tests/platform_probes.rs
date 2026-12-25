//! What each operating system really does with the primitives the engine rests on.
//!
//! Run with `--nocapture`: the `[PROBE <os>]` lines are the result, the assertions only what the
//! engine's design can't do without. Probes signal only processes they started.

use std::io::{BufRead, BufReader, Read};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

macro_rules! probe {
    ($($line:tt)*) => {
        println!("[PROBE {}] {}", std::env::consts::OS, format_args!($($line)*))
    };
}

#[cfg(target_os = "linux")]
#[path = "probes/linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "probes/macos.rs"]
mod os;
#[cfg(windows)]
#[path = "probes/windows.rs"]
mod os;
#[cfg(unix)]
#[path = "probes/unix.rs"]
mod unix;

const HELPER: &str = env!("CARGO_BIN_EXE_probe_helper");

/// A helper's stdout, read on a thread so a silent helper fails a probe instead of hanging it.
struct Lines(Receiver<String>);

impl Lines {
    fn new(stdout: impl Read + Send + 'static) -> Self {
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self(receiver)
    }

    /// The numbers on the next line, which must start with `word`.
    fn numbers(&self, word: &str) -> Vec<u32> {
        let line = self
            .0
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|error| panic!("no {word} line: {error}"));
        line.strip_prefix(word)
            .unwrap_or_else(|| panic!("expected {word}, got {line:?}"))
            .split_whitespace()
            .map(|number| number.parse().expect("a number"))
            .collect()
    }
}

/// How long `done` took to become true, or `None` if it didn't within `limit`.
fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> Option<Duration> {
    let started = Instant::now();
    loop {
        if done() {
            return Some(started.elapsed());
        }
        if started.elapsed() > limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
