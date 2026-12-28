# A spawn, start to end

- View: a request's path

What happens when an agent runs `meridian spawn -a coder -p "..." --bg`, until its parent reads
the report. A primary launch (`meridian` with no command) takes the same path from step 2, with
a terminal instead of a parent and `lib/launch/process/` running the harness in the
foreground.

```mermaid
flowchart LR
  parent["parent session<br/><small>its agent runs meridian spawn</small>"]:::client
  cmd["spawn command<br/><small>parses flags, prints the spawn ID</small>"]:::module
  prepare["prepare<br/><small>resolves agent, model, harness, prompt, permissions</small>"]:::module
  bundle["mars build launch-bundle<br/><small>routing, policy, skills for this agent</small>"]:::external
  ids["ID claim<br/><small>~/.meridian/machine/ids/, one link per ID</small>"]:::store
  row["spawn row<br/><small>spawns/ID/state.json, status running</small>"]:::store
  worker["runner<br/><small>a detached worker under --bg</small>"]:::service
  conn["harness connection<br/><small>one adapter per harness and protocol</small>"]:::module
  harness["child harness<br/><small>the agent doing the work</small>"]:::client
  finish["complete_spawn<br/><small>writes report and terminal status</small>"]:::module
  wait["spawn wait<br/><small>or a spawn-watch notice in the parent</small>"]:::module
  parent -->|"1. meridian spawn"| cmd
  cmd -->|"2. validates, guards depth and sandbox"| prepare
  prepare -->|"3. asks for the bundle"| bundle
  prepare -->|"4. issues the next ID"| ids
  prepare -->|"5. publishes the row and launch lock"| row
  prepare -->|"6. re-execs execute_bg, hands the lock"| worker
  worker -->|"7. opens"| conn
  conn -->|"8. starts and streams"| harness
  harness -->|"9. turns end; the hold decides it's done"| worker
  worker -->|"10. outcome"| finish
  finish -->|"11. report.md, terminal status"| row
  parent -->|"12. waits for the result"| wait
  wait -->|"reads"| row
  %% at parent 0 0
  %% at cmd 330 0
  %% at prepare 660 0
  %% at bundle 990 0
  %% at wait 0 170
  %% at ids 660 170
  %% at row 330 340
  %% at worker 660 340
  %% at conn 990 340
  %% at finish 660 510
  %% at harness 990 510
```

## parent

The session whose agent asked for the child: a primary, or another spawn. The child's row
records it as `parent_id`, and the chat that owes the result as `owner_chat_id`.

- Kind: client

## cmd

`meridian spawn` in `cli/spawn.py`, which calls `spawn_create_sync` in
`lib/ops/spawn/create.py`. It returns once the child is started (`--bg`) or finished
(foreground), and prints the ID.

- Kind: module
- Paths: `src/meridian/cli/spawn.py`, `src/meridian/lib/ops/spawn/create.py`

## prepare

Builds the whole launch before anything is persisted: the agent profile, model and harness, the
composed prompt with its skills and references, permissions and the sandbox, the working
directory. The depth guard runs first and stops a spawn that would go too deep, with no row.
The resolved sandbox must pass the caller's guardrail before any runtime file is written.

- Kind: module
- Paths: `src/meridian/lib/ops/spawn/prepare.py`, `src/meridian/lib/launch/composition_spawn.py`, `src/meridian/lib/launch/plan.py`, `src/meridian/lib/core/permission_policy.py`

Meridian ignores Mars's precomposed prompt surfaces and composes its own prompt. It treats
the bundle's `tools.rules` as the permission contract.

## bundle

`mars build launch-bundle --json`, run by `lib/launch/bundle_adapter.py`. The answer names the
agent and its source, the routed model and harness, the effort, approval, sandbox and network
policy, the tool rules, the loaded and missing skills, and the agents it is offered to start.
Meridian requires Mars 0.55.12 or newer, with bundle schema 5, and refuses a bundle without its routing fields.

- Kind: external
- Paths: `src/meridian/lib/launch/bundle_adapter.py`
- See: [Mars](mars.md)

## ids

The machine-wide ID list. Creating the link `~/.meridian/machine/ids/p/21/p21048` issues
`p21048`: the link is unique by construction, and its target names the runtime root, so a later
command in any project can find the spawn.

- Kind: store
- Paths: `src/meridian/lib/state/machine_ids.py`
- See: [Issuing an ID](ids.md)

## row

`~/.meridian/projects/<project>/spawns/<id>/state.json`, the authoritative record of the spawn,
with one subdirectory per launch holding its prompt, output, stderr and report. `launch.lock`
beside it is held by the runner for its whole life. A free lock means the runner is gone.

- Kind: store
- Paths: `src/meridian/lib/state/spawn_store.py`, `src/meridian/lib/state/spawn`
- Machines: [a spawn's status](../../src/meridian/lib/state/spawn/.context/state-machines.md)

## worker

Under `--bg`, `execute_spawn_background` re-executes Python as `meridian.lib.ops.spawn.execute_bg`
in a detached process that inherits the launch lock's file descriptor. A foreground spawn runs
the same runner in the calling process. Foreground and background meet at
`launch_prepared_spawn` (`execute_runner.py`), which owns what a failure before the harness ran writes.

- Kind: service
- Paths: `src/meridian/lib/ops/spawn/execute.py`, `src/meridian/lib/ops/spawn/execute_bg.py`, `src/meridian/lib/ops/spawn/execute_runner.py`, `src/meridian/lib/launch/streaming_runner.py`, `src/meridian/lib/streaming`
- Machines: [the completion hold](../../src/meridian/lib/streaming/.context/state-machines.md)

It serves the spawn's control socket, so `meridian message p21048` reaches the child, and
drains the harness's events into `output.jsonl`.

## conn

The adapter that speaks the harness's protocol: Claude and agy over stdin/stdout
stream-json (`claude_ws.py`, `agy_stdio.py`), Codex app-server (`codex_ws.py`), OpenCode over
HTTP (`opencode_http.py`, `opencode_v2_http.py`), Pi over RPC (`pi_rpc.py`). Each reports startup phases as telemetry (`launching_subprocess` up to
`harness.ready` or `harness.failed`). They are not stored state.

- Kind: module
- Paths: `src/meridian/lib/harness/connections`

## harness

The child's harness process, with the composed prompt and Meridian's environment
(`MERIDIAN_SPAWN_ID`, `MERIDIAN_CHAT_ID`, the work directory). Its native session stays in the
harness's own store and can be resumed without Meridian.

Claude and Codex register Meridian's stdio MCP server per launch. agy loads the same tool
from its user-wide MCP config, with no row adoption in runner-owned spawns. Tool calls reach the
same CLI dispatch as a shell call, outside the harness's shell sandbox. The command
catalog provides its route and caller tier. A child launch still passes the caller's
sandbox floor before creating state. A tool-routed wait can checkpoint early to
return before its client's deadline.

- Kind: client

## finish

The runner finishes its own launch. `report.md` is the harness's own, or the runner writes it
from the last assistant message or the failure (`enrich_finalize` in `lib/launch/extract.py`).
Then `SpawnApplicationService.complete_execution` in `lib/spawn/service.py` writes the terminal
status under the spawn's row lock and dispatches the `spawn.finished` lifecycle event to hooks
(`lib/spawn/lifecycle.py`). If the runner died, readers see the launch lock free; the reaper or a
cancel claims it and `finalize_dead_launch` writes `failed` (`crashed`) or `cancelled` instead,
and a continue ends the dead launch with `finish_last_launch`.

- Kind: module
- Paths: `src/meridian/lib/spawn/service.py`, `src/meridian/lib/spawn/lifecycle.py`, `src/meridian/lib/launch/extract.py`, `src/meridian/lib/state/spawn_status.py`

## wait

`meridian spawn wait` (`spawn_wait_sync` in `lib/ops/spawn/wait.py`) blocks until each named or owed child is terminal, and prints its report.
Claude Code's `meridian-spawn-watch` plugin tells the parent when a child it owes finishes.
An interactive agy parent can also stay idle: its sandboxed watcher wakes it and the hook
delivers the finished results with bounded reports.

- Kind: module
- Paths: `src/meridian/lib/ops/spawn/wait.py`, `src/meridian/lib/ops/spawn/owed.py`, `src/meridian/claude_runtime/meridian-spawn-watch`, `src/meridian/lib/harness/agy/child_results.py`
