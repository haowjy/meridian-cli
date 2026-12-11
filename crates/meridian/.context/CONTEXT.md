# The step-1 daemon

The owner of `daemon.lock` alone creates thread journals, reports, inputs and run
logs. Once a holder inherits a run log's lock, the daemon closes (never unlocks)
its copy on admission or child exit; the holder owns every subsequent log write.
Claude owns the native transcript and can resume it without either executable.

The daemon uses its own home (`MERIDIAN_NEXT_HOME`, default `~/.meridian-next`)
and the owner-checked 0700 socket directory `/tmp/meridian-next-<uid>`. A
running daemon recreates and checks the directory before rebinding a lost
socket. No discovery depends on Python state. Project identity uses the committed
`[project].id` in the nearest project marker when available; otherwise it
uses the canonical path and Python's ad-hoc slug/hash form. No IDs are claimed
in Python's store. Restrict the workspace by real path before choosing that root.

## Recovery fences

| Rule | Check |
|---|---|
| Never send a prompt twice: authorize on one journaled UUID, then use only logged evidence after a crash; never call the adapter's send path on a retry. | [intent model](../../../specs/intent.qnt), matrix: `test_before_send`, `test_holder_accepted`, `test_queued`, `test_mid_turn`, `test_answer_written`, `test_answer_journaled`, `test_late_answer_on_replay` |
| Curtail a surviving harness only after proving the holder's lock is free. On Linux pin the target with pidfd before checking the recorded birth and signal through that same fd. A committed exit records leader status separately from cleanup. On holder loss certify cleanup only if the group is verified empty (never signal it); on macOS leave the leader unsignalled and report incomplete. | [holder model](../../../specs/holder.qnt), [holder tests](../../meridian-hold/tests/kill.rs); matrix: `test_holder_death`, `test_group_survives_holder_loss`, `test_delayed_start`, `test_cancel_during_start` |
| One writer per file, one journal append for all effects of one source log line. A torn journal tail is truncated by the next writer. | [replay model](../../../specs/replay.qnt), [holder writer fence](../../meridian-hold/.context/CONTEXT.md), matrix: `test_log_enospc`, `test_journal_enospc`, `test_successful_exit_while_down`, `test_failed_exit_while_down`, `test_image_replacement`, `test_replace_while_sent` |
| A durable cancel on an ancestor stops all open descendant processes, even when their prompts already succeeded. Published successful reports remain readable. | matrix: `test_cancel_during_start`, `test_cancel_cascade_after_crash` |
| No environment in a journal, input file, report mechanism, or command arguments. Filter the request's environment, not the daemon's. The launch token is passed only through the child environment; the POSIX local client forwards it in the socket hello. | [environment projection](../src/launch.rs), [token and recipe](../src/daemon.rs); `test_mid_turn` checks the client marker reaches only the harness, not the persisted thread |
| The native session is Claude's: launch with a preassigned native UUID without disabling session persistence. | [adapter launch tests](../../meridian-harness/tests/claude/launch.rs); matrix: `test_live_queued`, `test_live_mid_turn` require a result bound to the reserved ID. Bare-Claude resume is a separate acceptance check. |

Pass 1 folds the journals into memory. Its append-sized replay callback carries
the journal byte offset for a future index transaction. Before listening, the daemon reconciles durable cancellations and registers
every open run for recovery. A journal that cannot be replayed is preserved
in place and excluded from service; `spawn show` reports the reason to the
owner without reusing its handle. Admission and fenced replay, or proof that
the log lock is free, then proceed independently for each open run. A lost
writer or admission timeout retries admission with capped backoff. A run
that already completed fenced admission is settling, not restarting recovery.
A defect such as an invalid log is recorded as `thread.faulted` in its own
journal. Faulted
runs with open processes still recover for cleanup, including on restart: stop
through the lock and peer-verified holder socket, then record the exit or sweep
behind the free lock without treating damaged records as proof of exit or
missing input. The exit settles in-flight intents as unknown, and recurring
cleanup errors are logged at most once every five seconds per run.
The Claude adapter must replay the entire
open log to reconstruct transient correlation state; suppress journal effects
through the recorded cursor. Never classify a missing input before handoff.
Publish the final result file before journaling its successful outcome, so replay
can safely republish the same content after any interrupted write. The actor owns
journal commits; launch resolution, holder admission, bounded log reads, report
publication, frame writes and holder-loss cleanup run as separate jobs.

### Requests during recovery

A stalled holder must not block the whole daemon. A valid Rust token for a
recovering caller gets the retryable `recovering` error until its own run is
admitted. Show, wait, answers and create retries that would expose a recovering
run's state also return that error at request time. The client's retry budget
starts on the first such reply. An accepted wait remains open until its
selected runs settle or its own timeout expires. New creates from an admitted
or external caller can proceed
without waiting on unrelated runs; the initial create reply is the receipt
for the journaled launch, not proof of admission. Cancellation by an
authorized caller can target a recovering run because it records desired state, not a claim that
the process stopped. A fault stays visible through show and wait even while
its cleanup is pending.

### Upgrade handoff

An image change closes the listener and stops new launch preparation. The daemon
gives existing launch, report and frame writes up to three seconds to settle,
not acknowledgements from Claude. The drain waits on workers without making
new journal writes. The daemon holds `daemon.lock` until process exit so
unfinished workers cannot outlive their ownership. A client that cannot connect
takes `start.lock`, retries the connection, waits for `daemon.lock` to be free,
then starts the new image. It holds `start.lock` through startup to avoid
duplicate launches. An overlapping protocol works across builds; the CLI warns
once per invocation if their build strings differ.

The deadline is safe at the same boundaries as a crash:

- Launch: the recipe is journaled before work starts. With no holder or committed
  identity, recovery fails the unsent prompt; a holder that inherited the log
  lock is admitted instead. Recovery never spawns another holder from the recipe.
- Frame: admission fences complete inputs in the log and discards partial frames
  at EOF. Recovery follows logged input and never resends the in-flight intent.
- Report: the file is published atomically before the journal cursor advances.
  Replay publishes it again from the result log if the cursor did not advance.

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
  Python floor callers and owners read. Wait replies carry local report paths
  instead of report bodies; the daemon checks readability and the wire size
  before consuming, and the CLI reads the bodies for text and JSON output. With
  no handles, wait selects only unfinished direct children. Push delivery, continued prompts,
  session hand-off and SQLite are not in this build.
- Warm idle retention is five minutes and capped at **four** as a placeholder.
  Evict the oldest idle process first. Before publishing a successful result,
  give a v2 holder the cache deadline so it closes stdin even if the daemon
  stays down. A v1 holder still relies on the daemon. Normal eviction closes
  stdin rather than sending a signal.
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

## Run the kill matrix

From the workspace root, build both profiles so [the matrix](../tests/kill/matrix.py)
can replace a running debug installation with a different release build. To
test with release as the original, explicitly set `MATRIX_REPLACEMENT_BIN` to
the debug build (or another different build). Use a
private target directory when other processes might build without crash points.

```sh
export CARGO_TARGET_DIR="$(mktemp -d)"
export MATRIX_BIN="$CARGO_TARGET_DIR/debug"
cargo build --locked -p meridian-hold -p meridian --features meridian/crash-points
cargo build --release --locked -p meridian-hold -p meridian --features meridian/crash-points
ulimit -c 0
uv run --no-project python crates/meridian/tests/kill/matrix.py
sh crates/meridian/tests/kill/full-disk.sh
```

The disk runner mounts a private 6 MiB tmpfs in a user/mount namespace on Linux
or attaches a disposable 16 MiB HFS+ image on macOS. The fake records what it
actually reads independently of the holder log. Gates between input, queued,
tool result and exit keep recovery from racing an already-finished fake.

Run only from a caller permitted to spawn on that host; never clear its boundary
or switch hosts to evade it. The CLI keeps the caller envelope; only the
launched Claude gets a clean environment. With permission to use the account, run: three paid Haiku
spawns, no retries of the prompt. The holder-death case also prints daemon and
holder RSS (and PSS on Linux). Select the release binaries to measure their
footprint. The live Claude gets no Meridian or herdr session environment.

```sh
MATRIX_BIN="$CARGO_TARGET_DIR/release" MATRIX_LIVE=1 uv run --no-project python \
  crates/meridian/tests/kill/matrix.py Matrix.test_live_queued Matrix.test_live_mid_turn \
  Matrix.test_live_holder_death
```
