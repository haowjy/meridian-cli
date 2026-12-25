# meridian-engine

Starts one coding CLI, records it, and after its program dies makes sure it is gone before the same
conversation opens again. It depends on nothing of Meridian's, because Meridian Flow's runner will
use it too. Nothing uses it yet. Design: "Starting and cleaning up a CLI" in the Rust rewrite's
`engine.md`.

- **An attempt's file is permanent.** `record.rs` links one file into place, a CLI's record or a
  cleanup's claim. Never replace, delete or write to it: a child held up for an hour still has to
  find it.
- **Between fork and exec** (`become_cli` in `platform/unix.rs`, and what `linux.rs` and `macos.rs`
  mark async-signal-safe) nothing may allocate, lock or panic. Build it before the fork, in `Child`.
- **The child closes every descriptor itself**, right after the fork. Close-on-exec is too late: a
  child held before its exec would keep its dead worker's lock.
- **A PID is only used with its start time**, and is checked again just before each signal.
- **Tools aren't in the CLI's process group.** Claude and Codex give each a session of its own, so
  they are found by parentage while the CLI lives, and by `MERIDIAN_ATTEMPT_ID` after. The second
  kind is listed and never killed.
- **A tree is frozen, then killed with the CLI last**, so a cleanup killed halfway can be run again.
- On Windows the job does all of this, and only its last handle must stay in the program that owns it.

`tests/gate.rs` is the gate, run on all three systems by `rust-engine-step1.yml`. Its processes are
modes of `tests/support/fake_cli.rs`, and each ends by itself within 30 seconds. The
`MERIDIAN_ENGINE_PAUSE_*` variables, which hold a launch still, work in debug builds only.
