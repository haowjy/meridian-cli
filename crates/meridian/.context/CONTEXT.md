# The step-1 daemon

The owner of `daemon.lock` alone creates thread journals, reports, inputs and run
logs. Once a holder inherits a run log's lock, the daemon closes (never unlocks)
its copy on admission or child exit; the holder owns every subsequent log write.
Claude owns the native transcript and can resume it without either executable.

The daemon uses its own home (`MERIDIAN_NEXT_HOME`, default `~/.meridian-next`)
and the owner-checked 0700 socket directory `/tmp/meridian-next-<uid>`. No
discovery depends on Python state. Project identity uses the committed
`[project].id` in the nearest project marker when available; otherwise it
uses the canonical path and Python's ad-hoc slug/hash form. No IDs are claimed
in Python's store. Restrict the workspace by real path before choosing that root.

## Recovery fences

| Rule | Check |
|---|---|
| Never send a prompt twice: authorize on one journaled UUID, then use only logged evidence after a crash; never call the adapter's send path on a retry. | [intent model](../../../specs/intent.qnt), [daemon restart test](../tests/restart.rs) |
| Curtail a surviving harness only after proving the holder's lock is free. On Linux pin the target with pidfd before checking the recorded birth and signal through that same fd. On macOS report incomplete cleanup; do not signal. | [holder model](../../../specs/holder.qnt), [holder tests](../../meridian-hold/tests/kill.rs) |
| One writer per file, one journal append for all effects of one source log line. A torn journal tail is truncated by the next writer. | [replay model](../../../specs/replay.qnt), [holder writer fence](../../meridian-hold/.context/CONTEXT.md), [daemon restart test](../tests/restart.rs) |
| No environment in a journal, input file, report mechanism, or command arguments. Filter the request's environment, not the daemon's. The launch token is passed only through the child environment; the POSIX local client forwards it in the socket hello. | [environment projection](../src/launch.rs), [token and recipe](../src/daemon.rs) |
| The native session is Claude's: launch with a preassigned native UUID without disabling session persistence. | [adapter launch tests](../../meridian-harness/tests/claude/launch.rs); live bare-Claude resume is a separate acceptance check. |

Pass 1 folds the journals into memory. Its append-sized replay callback carries
the journal byte offset for a future index transaction. Pass 2 admits a new log
writer or proves the log lock is free. The Claude adapter must replay the entire
open log to reconstruct transient correlation state; suppress journal effects
through the recorded cursor. Never classify a missing input before handoff.
Publish the final result file before journaling its successful outcome, so replay
can safely republish the same content after any interrupted write.

## Limits of the proof

- Daemon requests are protocol-v1 JSON lines on a local socket: hello first, then
  one `{id, op, input}` per connection, one matching reply. A mutation's UUID key
  scopes deduplication to its caller; spawn input excludes the environment
  envelope from its identity. The internal `spawn.cancel` operation (not a CLI
  command) accepts `{key, handle}` for exercising cancellation during admission.
  The internal `spawn.answer` accepts `{key, handle, ask, decision: "deny"}`.
  Use an ID from `spawn show`'s `open_asks`. Retrying a key returns the same
  intent; another key may answer only when no earlier answer was sent.
- The Python caller envelope carries a floor, not Rust authentication. A Python
  caller cannot see owner reports; it can read its own Rust subtree. A token or
  Python floor is not a security boundary against someone able to run arbitrary
  unsandboxed code as the same user. Full native sandbox projection is outside
  the proof: the Claude launch does not supply native tools or MCP access.
- Only an owed Rust parent's wait records consumption, and only on completion;
  Python floor callers and owners read. Push delivery, continued prompts,
  session hand-off and SQLite are not in this build.
- Warm idle retention is five minutes and capped at **four** as a placeholder.
  Evict the oldest idle process first. Close stdin rather than send a signal on
  normal eviction.
- Prefer the user service manager on Linux, with main-process-only stopping so
  that replacing the daemon does not stop its holders. A Linux holder is a
  subreaper; a daemon double-forked from inside such a holder without the user
  service manager can be adopted by and cleaned up with it.

## Crash fixtures

Build with `cargo build --locked -p meridian-hold -p meridian --features meridian/crash-points`.
Set `MERIDIAN_NEXT_CRASH_POINT` on daemon startup to abort once it reaches a named
seam. Clear it before starting the recovery daemon. For test launches,
`MERIDIAN_NEXT_TEST_CLAUDE` and `MERIDIAN_NEXT_TEST_MARS` override the executable paths,
`MERIDIAN_NEXT_TEST_HOLDER_DELAY_MS` delays admission, and
`MERIDIAN_NEXT_TEST_CACHE_SECS` shortens warm retention. Pass
`FAKE_CLAUDE_MODE=slow|ask|exit_before_queued|exit_mid_turn|ignore_stdin` from the
client; `FAKE_CLAUDE_DELAY_MS` controls the two pauses in `slow`. The other
test modes are inferred from the prompt when the mode variable is absent;
`ignore_stdin` must be set in the environment because it never reads the prompt.
