# meridian-engine

Starts one coding CLI, records it, and after its program dies makes sure it is gone before the same
conversation opens again. It depends on nothing of Meridian's, because Meridian Flow's runner will
use it too. Only `crates/meridian` uses it yet, to create a daemon on Windows. Design: "Starting and cleaning up a CLI" in the Rust rewrite's
`engine.md`.

- **An attempt's file is permanent.** `record.rs` links one file into place, a CLI's record or a
  cleanup's claim. Never replace, delete or write to it: a child held up for an hour still has to
  find it.
- **The program that starts a CLI writes its record**, on every system, while the new process is held:
  suspended on Windows, waiting for one byte on a pipe on Unix. Only that byte lets the child exec.
  The pipe closing without it, which a claim or the program's death does, ends the child.
- **Between fork and exec** (`become_cli` in `platform/unix.rs`, and what else is marked
  async-signal-safe) nothing may allocate, lock or panic. Build it before the fork, in `Child`.
- **The child closes every descriptor itself**, right after the fork. Close-on-exec is too late: a
  held child would keep its dead worker's lock, and the writing end of its own go pipe or of another
  launch's, whose child would then wait forever.
  Even 0 to 2 may hold one of those, where the program that starts the CLI has closed its own.
- **A PID is only used with its start time**, and is checked again just before each signal.
- **Tools aren't in the CLI's process group.** Claude and Codex give each a session of its own, so
  they are found by parentage while the CLI lives, and by `MERIDIAN_ATTEMPT_ID` after. The second
  kind is listed and never killed.
- **Looking for tools reads every process on the machine**, 20 to 50 ms for a thousand in a debug
  build. So a grace wait looks every 300 ms, and cleanup only while it kills.
- **A tree is frozen, then killed with the CLI last**, so a cleanup killed halfway can be run again.
- **On Linux a process whose first thread has exited reads as a zombie** while its other threads
  run. It is dead only when no other thread is left.
- **On Windows every process is created by `windows_process.rs`**, which names the handles it
  inherits. `std::process::Command` would also pass on another launch's pipes.
- On Windows the job does all of this, and only its last handle must stay in the program that owns it.

`tests/gate.rs` is the gate, run on all three systems by `rust-engine-step1.yml`. Its processes are
modes of `tests/support/fake_cli.rs`, and each ends by itself within 30 seconds. The
`MERIDIAN_ENGINE_PAUSE_*` variables, which hold a launch still, work in debug builds only.
