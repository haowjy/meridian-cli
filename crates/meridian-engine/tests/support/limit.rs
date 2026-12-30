//! A limit for what can't be asked to give up: a read from a pipe, or the wait for a CLI.

use std::io::Write;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// Only what hangs takes so long.
const LIMIT: Duration = Duration::from_secs(120);

/// Does it. When that takes too long, the whole program ends with a message: the thread that waits can't be woken.
pub fn in_time<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let (done, is_done) = channel::<()>();
    let message = format!("timed out waiting for {what}");
    std::thread::spawn(move || {
        if is_done.recv_timeout(LIMIT) == Err(RecvTimeoutError::Timeout) {
            // Not `eprintln!`: the test's output is kept back, and lost with the program.
            let _ = writeln!(std::io::stderr(), "{message}");
            std::process::abort();
        }
    });
    let result = work();
    drop(done);
    result
}
