# Codex managed primary

`meridian codex` runs Codex through its `app-server` instead of as a black-box TUI. What a user sees is in the Codex section of the [harness notes](../../../../../docs/harnesses.md). This page holds the reasons and the code that implements them.

## Instruction Routing

Codex managed primary uses these channels:

- `baseInstructions`: agent/profile or role instructions
- `developerInstructions`: Meridian runtime instructions, skills, per-model/per-agent `append_instructions`, and reporting guidance
- `turn/start input`: the visible user turn

That keeps Meridian's system content out of the visible TUI prompt on managed paths.

Spawns use the same `app-server` command and thread request, so Codex, like OpenCode, has no
subprocess projection (`subprocess_cli_args=None`), and its dry run calls the request builders the
connection calls. A fork is a `thread/resume`: Meridian writes the forked rollout first.

A resumed or forked thread keeps the `developerInstructions` it was started with and ignores new ones until its next compaction (observed on `codex-cli 0.179.0`). So a change of model or agent would leave the old per-model `append_instructions` in force. Meridian keeps two records in the session's `LaunchPolicySnapshot`:

- `append_instructions`: what the run should have. Written before Codex starts, never cleared.
- `held_append_instructions`: the block the thread holds. A launch about to change it writes `None`, unknown, before Codex starts (`native_run._bind`), and writes the block only after Codex accepted the start, resume, fork or injection (`NativeRun.connected`). A fork starts with its source's.

When the two differ, unknown included, `_bind_codex_runtime` words a replacement and the connection sends it with `thread/inject_items`, as one developer message holding only the per-model block. That needs `capabilities.experimentalApi` on `initialize`. If Codex refuses it, the launch goes on, the run's report carries a warning, and the next continue sends it again, because the held record stays unknown. One field for both lost the text silently when a start failed and was retried.

Unknown covers a launch that died, or was refused, partway through a change: the thread may hold the old block or the new one, so the next continue sends even when its block equals the old one. The cost is a repeated message.

A session from an older build has no held record, which reads as holding none: it is sent nothing unless it now has a block. The one gap: an older build drops the record when it continues or forks a newer build's session. A later continue on a model with no text then sends nothing, and the thread's old text stays.

Compaction needs no record of its own: it drops the earlier developer messages and re-adds the latest launch's `developerInstructions`, which contain the block the run should have.

## Fresh Session Bootstrap

Fresh Codex threads are not immediately attachable after `thread/start`. Codex needs at least one rollout materialized before `codex resume --remote ...` can attach.

Meridian handles that by sending a minimal bootstrap turn, then waiting until:

1. the Codex rollout file contains a matching `session_meta` entry for the project cwd;
2. the observer receives `turn/completed` for that bootstrap turn.

The bootstrap turn text is `Meridian started (agent: reviewer, chat: c123)`; the agent is left out when
no profile is active. Codex names an untitled thread after its first message, so the line is also what the
TUI's `thread-name` status-line item shows. Codex's status line takes only built-in items, so this is the
only way to put the chat ID there. A fork keeps its source's first line, and with it the source's chat ID.

This bootstrap is intentionally small and deterministic. Meridian does **not** temporarily override Codex model/reasoning defaults for the bootstrap turn. The session should preserve Codex's own default or last-used settings.

## Why a fresh start is slower

Fresh `meridian codex` does real managed work before the TUI appears: start `app-server`, connect the observer, create the thread, run the bootstrap turn, attach the TUI. Startup telemetry names each phase so the delay is not mistaken for a hang.

## Attachability Gate

The important condition is:

`thread is attachable by the Codex TUI`

Rollout materialization makes the thread technically resumable. Meridian also waits
for the bootstrap turn to complete before handing the websocket endpoint to the TUI.
Attaching during the bootstrap turn can strand the remote TUI in a stale `Working`
state after the observer connection is displaced, which also prevents normal idle
Ctrl+C exit behavior.

If Codex exposes an atomic "completed turn handoff" signal, Meridian should prefer it
over coordinating the rollout and completion signals separately. It should not improve
startup time by:

- changing bootstrap wording
- lowering reasoning effort temporarily
- mutating user-visible Codex defaults

## Failure Behavior

Codex and OpenCode launches stop when the managed backend or its TUI can't start.
`_execute_via_managed_attach` raises `PrimaryAttachError` with the server's error and what
to try next. There is no black-box fallback: hidden instructions, the agent's permission
rules and session tracking are the point of the command, and OpenCode's connection has
already sent the first prompt by the time the TUI starts, so a second launch would send it
again. The error therefore points at `meridian --continue` once the session exists.

A TUI that starts and then exits keeps its own exit code. When its server died under it, the
TUI shows only a refused connection, so the launch adds a warning naming the server and the
end of its log.

An explicit OpenCode provider/model selection is applied through the launch config's
top-level `model`, and Meridian's prompt rides a default config agent in the same config.
Native config files are not edited. Dry-run describes serve, inspection, bootstrap and attach
stages; it does not claim to know native-resolved defaults or an actual message model. It
uses cached model resolution without native availability probes; normal launch still validates
availability. CLI telemetry/cache setup may write local files. Invalid inherited
OpenCode JSON is rejected, never silently discarded.

Continue preserves native choice. Later injected turns use the last committed
native agent/model/variant, not the original launch model. Unsubmitted TUI-local
selection changes are not observable through HTTP, and concurrent TUI submission
is not atomic with Meridian's read-then-send.

## Cancellation and Process Cleanup

`meridian spawn cancel ID` on a managed primary uses sequenced teardown:

1. **Terminate launcher** — the Meridian launcher/wrapper process tree is terminated first.
2. **Pause** — a brief pause gives any harness-driven session shutdown time to propagate.
3. **Terminate backend and TUI** — if the `app-server` or TUI processes are still running after the pause, they are terminated too.

This sequence gives Codex a chance to exit cleanly from the launcher side before Meridian reaches in to terminate the backend directly.

### Session lease preservation

The `app-server` backend for a managed primary is associated with a **session lease**. While the lease is active — meaning a session is still live — the backend scope is skipped during passive spawn cleanup (e.g., the orphan reaper). This prevents Meridian from killing a backend that is still in use.

When the session lease expires, or when `meridian spawn cancel` is called explicitly, the backend scope is reclaimed and the process is terminated.

### Process tree termination

Cleanup terminates full process trees, not just the root PID. If the launcher or backend spawned child processes (tool subprocesses, workers), those are also terminated as part of the same cleanup operation.

## Code

- [codex_ws.py](../connections/codex_ws.py)
- [primary_attach.py](../../launch/process/primary_attach.py)
- [runner.py](../../launch/process/runner.py)
