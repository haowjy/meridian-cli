# Code

- View: code

Meridian's Python packages, as layers: commands on top, files at the bottom. An arrow means
"uses". The import graph isn't a strict tree: launch, harness and streaming call into each other
around a running spawn. The arrows show the direction each layer is meant to depend in. The
rules that are enforced are listed under each box, and `src/meridian/dev/lints.py` checks them.
Paths are under `src/meridian/`.

```mermaid
flowchart TD
  cli["cli<br/><small>one module per command; parsing, output, JSON</small>"]:::package
  ops["ops<br/><small>what each command does</small>"]:::package
  launch["launch<br/><small>composes a launch, runs a primary</small>"]:::package
  harness["harness<br/><small>one adapter per harness, its store, its protocol</small>"]:::package
  streaming["streaming and idle<br/><small>drains events, completion hold, control socket</small>"]:::package
  reach["machines, message, inbox, hooks, notify<br/><small>reaching sessions, people and other machines</small>"]:::package
  config["config, catalog, context, bootstrap<br/><small>settings, Mars, agents, models, paths</small>"]:::package
  spawn["spawn<br/><small>a spawn's record transitions, cancel, cleanup, reaper</small>"]:::package
  state["state<br/><small>every file Meridian owns, and its locks</small>"]:::package
  core["core<br/><small>domain types, refs, policy types; imports nothing above</small>"]:::package
  platform["platform, safety, telemetry<br/><small>atomic writes, processes, signals, guardrails, logs</small>"]:::package
  surfaces["extensions, plugin_api, server, dashboard<br/><small>MCP, plugin and web surfaces</small>"]:::package
  runtime["harness runtimes<br/><small>code that runs inside each harness</small>"]:::package
  tools["project tools<br/><small>artifacts, autosync, kg, mermaid, dev lints</small>"]:::package
  cli -->|"calls"| ops
  cli -->|"primary launch"| launch
  ops -->|"spawn create, continue"| launch
  ops -->|"locates and messages"| reach
  launch -->|"binds a spec for"| harness
  launch -->|"runs a spawn through"| streaming
  streaming -->|"drives the connection of"| harness
  launch -->|"bundle, profiles"| config
  ops -->|"rows, chats, work"| state
  ops -->|"cancel, doctor repair"| spawn
  launch -->|"starts and finishes spawns through"| spawn
  spawn -->|"rows, launch locks"| state
  launch -->|"publishes rows in"| state
  reach -->|"inbox, saved machines"| state
  state -->|"types from"| core
  state -->|"atomic writes, locks"| platform
  surfaces -->|"calls"| ops
  runtime -.->|"runs meridian commands"| cli
  tools -->|"uses"| state
  %% at surfaces 0 0
  %% at cli 330 0
  %% at runtime 660 0
  %% at ops 330 150
  %% at launch 165 300
  %% at reach 660 300
  %% at harness 0 450
  %% at streaming 330 450
  %% at config 660 450
  %% at spawn 0 600
  %% at state 330 600
  %% at tools 660 600
  %% at core 165 750
  %% at platform 495 750
```

## cli

`cli/`: the command surface, one module per command group, on Cyclopts. `main.py` sets up the
invocation: the project, `-C`, and the caller's identity, which `-C` into another project drops
from the environment. Output is text or `--json`, which scripts and other programs parse.

- Kind: package
- Paths: `src/meridian/cli`

## ops

`lib/ops/`: what each command does once it has its arguments: spawns (`ops/spawn/`), sessions,
work items, Mars, config, locating a reference (`locate.py`). `lib/statusline/` runs
the statusline installer, saves the user's segment list, and provides a stdlib-only
renderer used by both the CLI fast path and the terminal preview.

- Kind: package
- Paths: `src/meridian/lib/ops`, `src/meridian/lib/statusline`

Under `ops/spawn/`, the depth guard and the sandbox check run before any row exists, and
foreground and background spawns meet at one function (`AGENTS.md` there). `tree.py` and
`trace.py` share `links.py`, which walks `parent_id` over the history index's link columns
(`spawn_links`) with `state/spawn_tree.py`'s cycle-safe walks; that costs a fraction of reading
every record, and records are loaded only for the spawns they show.

`live.py` (`meridian live`) is `spawn list --primary --view active` with its own table, for the
current project, or every project with `--global` or outside one: `read.py`
fills each primary's chat, reachability, running-children count and mux terminal, reading
session records from the history index rather than replaying `sessions.jsonl`.
`session_triage.py` builds the block `session export` puts above a transcript: state, the
re-entry commands `session_reentry.py` decides, the terminal, and the first ask and last answer.
`session_transcript.py` groups a transcript into numbered turns with numbered items and pairs
tool calls with their results for `session log`, `session search`, and `cli/browse/transcript.py`.
`session_view.py` projects a transcript into flat items (reusing the shared tool pairing) for
`session export` and the dashboard, and still gives the triage block of a session with no
transcript. `spawn/display.py`'s `primary_status` decides a live primary's state and the words
for it, for `meridian live`, `spawn list` and every dashboard view alike. `work_views.py` holds what
`meridian dashboard` shows that no command prints: the work-item overview across projects
(bounded to 25 projects or 1.5 s), one item's live and recent primaries, its work files (never
outside the work directory) and its spawns' reports. It decides a work item's attention and the
order that puts what needs the person first, so the page holds no state rules. `graph_view.py`
builds the dashboard's network graph (work hubs, primary/lead/spawn nodes, and per-parent `+N`
pills) from `HistoryIndex.spawn_links` and `live_primaries`.

## launch

`lib/launch/`: turns a request into a launch. Prepare it once, then bind it for each preview or
run. A harness adapter takes the bound argv, environment and permissions and composes nothing
itself. `launch/process/` runs a primary in the foreground, under a terminal it owns.

- Kind: package
- Paths: `src/meridian/lib/launch`

## harness

`lib/harness/`: everything harness-specific. Each harness has one adapter, its native store
reader, its projections (how Meridian's policy becomes the harness's flags and config) and
its connection (`connections/`). Everything outside reaches a harness through the contract in
`adapter.py` and the registry, or, for what short-lived commands ask, `command_ports.py`.
A new harness is one adapter plus registration. Pi's own
completion engine (`pi_drain.py` and its `pi_*` parts) lives here too; streaming reaches it
through the connection's `drain_plan`. Claude and Codex's projections also carry the
`meridian` MCP registration, scoped to this launch, not written into the user's MCP
config.

- Kind: package
- Paths: `src/meridian/lib/harness`
- Machines: [an agy watcher](../../src/meridian/lib/harness/agy/.context/state-machines.md)

Enforced: harness code doesn't import `lib/idle` (the launcher owns idle policy), and doesn't
start bootstrap at import time; code outside `lib/harness/` doesn't import a harness's own
module, `adapter_base` or `legacy_native_stores` (explicit session-repair exceptions are listed).

## streaming

`lib/streaming/` drains a running harness's events, decides when a child is done (the
completion hold) and serves the control socket. `lib/idle/` decides the idle push and warning,
for every harness.

- Kind: package
- Paths: `src/meridian/lib/streaming`, `src/meridian/lib/idle`
- Machines: [the completion hold](../../src/meridian/lib/streaming/.context/state-machines.md), [an idle stretch](../../src/meridian/lib/idle/.context/state-machines.md)

## reach

How a session reaches anything outside itself. `lib/machines/` makes the SSH call to a saved
machine, `lib/message/` handles addresses and the people route, `lib/inbox/` is the machine
inbox, `lib/hooks/` runs user hook rows, and `lib/notify/` sends notifications.

- Kind: package
- Paths: `src/meridian/lib/machines`, `src/meridian/lib/message`, `src/meridian/lib/inbox`, `src/meridian/lib/hooks`, `src/meridian/lib/notify`
- See: [Saved machines](saved-machines.md), [Inbox and router](inbox.md)
- Machines: [an inbox message](../../src/meridian/lib/inbox/.context/state-machines.md)

## config

Settings and catalogs. `lib/config/` reads layered config (user, project, local) and edits
it with its comments kept. `lib/catalog/` holds agents, models and the Mars roots.
`lib/context/` resolves the KB and work directories, and a session's runtime context from its
environment (`resolved.py`: project and runtime root, work item, named context dirs). `lib/bootstrap/` prepares a runtime for a
read or a write.

- Kind: package
- Paths: `src/meridian/lib/config`, `src/meridian/lib/catalog`, `src/meridian/lib/context`, `src/meridian/lib/bootstrap`
- See: [Mars](mars.md)

## state

`lib/state/`: every file Meridian owns. Spawn rows, the chat journal, work items, machine IDs,
saved machines, idle state and the history index. It is the authority. SQLite
indexes are projections that can be rebuilt.

- Kind: package
- Paths: `src/meridian/lib/state`
- See: [Data](data.md)
- Machines: [a spawn's status](../../src/meridian/lib/state/spawn/.context/state-machines.md), [chats, primaries and work items](../../src/meridian/lib/state/.context/state-machines.md)

Enforced: an authoritative write goes through `lib/state`'s wrappers or the atomic-write helpers.
The lints flag a raw write. `lib/state` doesn't import `lib/spawn`, even lazily.

## spawn

`lib/spawn/`: one owner for a spawn's lifecycle. `service.py` is the spawn application service,
the single writer of every terminal status (cancel, completion, dead-launch finalization).
`lifecycle.py` records the transitions and emits their events to hooks and telemetry,
`cleanup.py` and `managed_primary.py` tear down process scopes, `reaper.py` recovers crashed
launches and runs doctor repair.

- Kind: package
- Paths: `src/meridian/lib/spawn`
- See: [A spawn](spawn.md)

## core

`lib/core/`: what every layer shares. Domain types and the spawn status vocabulary, reference
parsing (`refs.py`), the permission policy and tool-rule types a launch records
(`permission_policy.py`, `tools.py`) and the launch policy snapshot. `lib/utils/` has the shared
JSON shapes.

- Kind: package
- Paths: `src/meridian/lib/core`, `src/meridian/lib/utils`

Enforced: `lib/core` imports only `core`, `platform` and `utils`, at any scope.

## platform

Below everything. `lib/platform/` holds atomic writes, file locks, process launch, process
scopes, the signal coordinator, and `mux.py`, the one reader of the tmux and herdr
variables that say which terminal a process runs in. `lib/safety/` holds the budget and guardrail checks. `lib/telemetry/` and
`lib/observability/` hold local JSONL telemetry and debug traces.

- Kind: package
- Paths: `src/meridian/lib/platform`, `src/meridian/lib/safety`, `src/meridian/lib/telemetry`, `src/meridian/lib/observability`

## surfaces

The ways other programs call Meridian besides the CLI. `server/` serves the public MCP API.
`lib/mcp/` is the `meridian` tool agents call. A small Rust program (`meridian-mcp`) stays
beside the agent and starts Python once per call; interactive agy is served from Python. The CLI
catalog resolves the call and decides what the tool can run; the harness supplies its client's deadline and the
call's working directory and environment. The call runs outside the shell sandbox. `lib/extensions/` is the extension registry and
`plugin_api/` is the stable surface for outside plugins, kept free of state internals.
`dashboard/` is `meridian dashboard`: a FastAPI server on 127.0.0.1 whose routes each call one
`lib/ops/` function and return its model as JSON, and a static page (plain HTML, CSS and JS) that
renders it. Its one transformation is rendering the models' Markdown fields (`MarkdownText`) to
HTML with raw HTML off, because transcripts and reports are untrusted text.

- Kind: package
- Paths: `src/meridian/server`, `src/meridian/lib/mcp`, `crates/meridian-sync/src/bin/meridian-mcp.rs`, `src/meridian/lib/extensions`, `src/meridian/plugin_api`, `src/meridian/dashboard`

## runtime

Code that runs inside a harness, not inside Meridian: Claude Code plugins (`claude_runtime/`), Pi
extensions in TypeScript (`pi_runtime/`), the tool-rule evaluator that Pi's extension and the hooks
of Codex, Claude and agy run (`tool_policy_runtime/`), and Meridian's own Mars package (`mars/`: skills, agents, the agy hook). It reaches Meridian by running `meridian` commands.

- Kind: package
- Paths: `src/meridian/claude_runtime`, `src/meridian/pi_runtime`, `src/meridian/tool_policy_runtime`, `src/meridian/mars`

## tools

Features beside the main path. `lib/artifact/` publishes artifacts through Tailscale serve.
`lib/autosync/` is Python's half of context autosync, whose daemon is the Rust crate
`crates/meridian-sync`. `lib/kg/`, `lib/markdown/` and `lib/mermaid/` check a docs tree's links
and diagrams. `dev/` holds the source-tree lints and the version files.
`crates/meridian-engine` is the Rust engine that runs one coding CLI: it starts one, records it,
speaks its protocol (Claude, Codex, Pi, Antigravity, OpenCode, or any agent of the Agent Client
Protocol), and cleans up after it. `crates/meridian` is the start of the
Rust Meridian around it, `meridian-next`: a daemon, a shim for each spawn's CLI, and a command
line, which also starts a person's chat in their terminal, or opens a spawn's conversation there in its CLI's own screen. Claude runs it as a hook and as an MCP
server there, so that each call counts for the conversation it came from. The TUIs of Codex and
OpenCode connect to a server that a shim holds, through a proxy in that shim which sees the same. A chat is given the
reports of its spawns by itself: by a plugin of Meridian's inside Claude and Pi, by that shim in Codex and OpenCode, and in Antigravity by
`meridian-next chat` itself, whose hook puts them into the conversation. There
`meridian-next` itself watches which conversation is on the screen, and gives each launch a directory of links in the place of `~/.gemini`. `meridian-next hub
serve` is where a person's machines find each other: the daemon of each one that joined keeps a
connection to it, which says who is there and whom this machine trusts. The hub also carries connections between
two machines, encrypted from one to the other. Over them a daemon asks the machines it trusts what they run, and
has them run spawns of its own, whose reports come back. Joining also makes that daemon a service of its user. `meridian-next mars` becomes the `mars` command, without the daemon. `meridian-next import` brings the past sessions of this Meridian into it, so that they can be listed and read there, and `meridian-next session search` finds what was said in them by an index of its own. `meridian-next` has a home of its own and isn't released.

- Kind: package
- Paths: `src/meridian/lib/artifact`, `src/meridian/lib/autosync`, `crates/meridian-sync`, `crates/meridian-engine`, `crates/meridian`, `src/meridian/lib/kg`, `src/meridian/lib/markdown`, `src/meridian/lib/mermaid`, `src/meridian/dev`
