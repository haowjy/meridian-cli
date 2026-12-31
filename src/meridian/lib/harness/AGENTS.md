# Harness adapters

A restriction is lost when a harness can't express part of a profile. A lost
restriction that changes what an agent can do is shown by default, in Mars's output and
in `--dry-run`, not at launch; every other lost field shows under `--verbose`. Nothing is
dropped without a record.

OpenCode 1.x is legacy and frozen; new OpenCode work targets V2. Transcript and storage
reads pick their dialect by DB schema, never by the installed binary or an env var.

## Working rules

> **STOP: check these when a harness version changes.** They stand in for text in the
> harnesses' own prompts, and nothing fails when a harness changes that text.

An agent's prompt replaces the harness's own, and useful rules go with it. Meridian gives every
launch with an agent a short `# Working rules` block instead; a launch without one gets none.
The rules for all harnesses are `_WORKING_RULES` in `launch/spawn_guidance.py`. A harness's own
lines are `RunPromptPolicy.working_rules`, set in its adapter. Jimmy approved the wording: bring
him a change to it, don't make one.

| Line | What it replaces | Checked against (2026-12-28) |
|---|---|---|
| Files you didn't make | "NEVER revert existing changes you did not make", "treat unfamiliar files … as potential user work" | Codex 0.180.0 (gpt-5.5), Claude 2.1.358, OpenCode 2.6.7 |
| Delete or overwrite | "Do not use `$HOME`, `~`, `/`, a workspace root …" as a target | Codex 0.180.0 (gpt-5.6-luna) |
| A new message | "The user may send messages while you are working" | Codex 0.180.0 (gpt-5.5) |
| After a summary | "Do not restart from scratch" | Codex 0.180.0 (gpt-5.5, gpt-6.x) |
| Tool calls at the same time | "make all independent tool calls in parallel" | Claude 2.1.358, Codex 0.180.0, OpenCode 2.6.7 |
| Codex: `apply_patch` | "Use `apply_patch` for manual code edits" | Codex 0.180.0 (gpt-5.5, gpt-5.6-luna; gpt-6.x prompts don't say it) |
| Codex: hidden updates | earlier commentary updates "are collapsed" once the final answer shows | Codex 0.180.0 (gpt-6.x, gpt-5.6-luna) |
| Pi: `read`, `edit`, `write` | "Use read to examine files instead of cat or sed" | Pi 1.12.0 |
| OpenCode: both lines | the `<system-update>` and `<background-result>` lines under "# Harness" | OpenCode 2.6.7 |

agy 1.6.4 has no line of its own, and its prompt wasn't compared with the general rules.

To check again, read the prompt the harness sends with no agent and look for each quote:

1. Point the harness's API base URL at a local server that logs request bodies and returns a
   canned reply, in a scratch `HOME` with a fake key. Run the harness itself: under Meridian,
   OpenCode loses its prompt even without an agent. Codex has one prompt per model, all in
   `~/.codex/models_cache.json`. agy takes no fake server, so ask what changed upstream.
2. If a quote is gone or says something else, or the harness now sends the rule beside an agent
   too, tell Jimmy which line it affects. Look for new rules worth adding.
3. Update the versions and date above, and the entry in [.context/TODO](.context/TODO).

## Bootstrap

Importing a submodule must not load the adapters (a lint bars module-level bootstrap
calls): a thread importing `adapter` while another loads `claude` can see a
half-initialized module. A `SpawnParams` field an adapter ignores must be listed in
`explicitly_ignored_fields`; bootstrap fails startup otherwise.

## Rules

- **Outside `lib/harness/`, a harness is reached through `adapter.py`, the registry and
  `command_ports.py`.**
  `adapter.py` is the contract (protocols and the types an adapter returns);
  `adapter_base.py` holds the defaults adapters build on. Code elsewhere asks the adapter
  for what it needs (transcript reads, search freshness, which harness a transcript file
  passed by path belongs to, launch paths) and gets the neutral value from a harness that
  has none. What short-lived commands (`spawn wait`,
  `spawn collect`, `idle mod-path`) need, the consumption record, the blocking-command
  hold and the idle mod, comes from `command_ports.py` instead: a harness declares it in a
  light module listed there, so those commands load no adapter (building the registry
  imports every harness, about 100 ms). Either way the caller never imports a harness's
  own module, `adapter_base` or `legacy_native_stores` (`harness_specific_import_violations`
  in `dev/lints.py`; its allowlist names who retires each exception). Nor does it branch on
  a harness name (`== "pi"`, a `.claude` path part, a harness's file header): the lint sees
  only imports, so review holds this. The branches left are config tables
  (`config/harness_models.py`), launch policy in `launch/` and old-row readers
  (`ops/session_repair.py`, `ops/session_repair_facts.py`,  `ops/reference.py`'s cwd for
  legacy Claude child rows), each going with its owner's change.

- **Terminal events are harness-aware.** `event_type` is not globally unique, so qualify
  it by `event.harness_id`. Child Codex threads and OpenCode task sessions reach
  subscribers but never complete or fail the parent (`connection.primary_event_scope`).
  Shared `semantics.py` holds no harness event names, and a new harness adds no cases to it.
- **Native identity is planned, not discovered.** A chat binds one immutable
  `(harness, native_store, id)`. The source store comes from the recorded chat, never
  config hints. Cwd, timestamps, logs and newest-file or prefix scans never establish
  chat identity. `observe_after_exit()` never binds or persists; `launch/native_run.py`
  owns ordering and attribution. `legacy_native_stores.py` serves only the explicit `session repair`, not
  a runtime fallback.
- **Transcript resolution is exact**: recorded store plus full native ID, and several
  matches fail. A recorded Claude project store is never a config root. A missing file is searched for by exact ID, within the recorded config
  root, only on a tracked `--continue`. Recorded paths change only through
  `meridian session relocate`.
- **OpenCode's prompt, permissions, model and workspace grants ride
  `OPENCODE_CONFIG_CONTENT`**, built once at bind; connections never rewrite it. Every
  surface that opens or resumes a session must select the reserved policy agent, or the
  session runs without Meridian's permissions.
- **A harness's user settings file belongs to the person.** Never remove or rewrite an
  entry during launch, and write nothing project-specific there. Adapters name the files and
  entries in `user_settings()`; the shared writer adds only what is missing and leaves
  malformed files and conflicts alone. Explicit statusline setup may replace its own target
  entry after backing it up ([projections CONTEXT](projections/.context/CONTEXT.md#user-settings)).
- **`env_defaults()` fills missing or blank child values** from the launch context and
  effective child env, never ambient env. Forced adapter policy rides
  `project_launch_env()`.
- **Spawn-owned journals** write through the published-spawn artifact seam, so a late write
  can't recreate a deleted spawn directory.
- **Pi's completion engine lives here** (`pi_drain.py`, `pi_completion_profile.py`,
  `pi_quiescence.py`, `pi_work_ledger.py`, `pi_lifecycle_tracker.py`, `pi_disk_watcher.py`,
  `pi_drain_teardown.py`), built on `lib/streaming/`'s completion contracts; production code reaches it only
  through `PiRpcConnection.drain_plan`. Rules: [Pi drain](.context/pi-drain.md).
- **Pi usage is per assistant message**: fold each `message_end` once, because
  `agent_end.messages` repeats history.
- **Launch finalization owns `report.md` and `stderr.log`.** Harnesses expose evidence and
  attempt facts, not a second per-spawn file store.
- **`model_observation.observe_session_model` is the one writer of model observations.**
- Native idle parsing stays in `*_idle.py`; `lib/idle/` owns policy.

## agy ownership

Meridian launches interactive Antigravity; its MCP server owns the row, not a Meridian runner.
`core/types.PLUGIN_HOSTED` lists harnesses with this interactive ownership. Headless
agy spawns have ordinary runner-owned rows and process ports. Row readers ask
`plugin_hosted.holds_row` for cancel and busy wording; a harness name alone cannot
identify a plugin-held row. Repair skips plugin-held rows; legacy import still skips agy.

Every primary follows the same startup preparation, including autosync, repairs and
telemetry. Execution checks the resolved harness after routing. For a live `meridian agy`
launch, `launch_primary` validates unreachable options and terminal availability, then enters
the same `run_harness_process` row-creation and `primary_hold` path as runner-owned primaries
(with `runner_pid=None`), so work attachment, task-dir pins, chat links, prompt, `--from`
lineage, and policy snapshot are recorded once by the launcher. The launcher runs the TUI in
its directory with the adapter's environment overlay and
`_MERIDIAN_AGY_ADOPT=<spawn_id>:<pid>:<birth>` as a child in the shell's foreground job, waits
for it to exit (`launch/plugin_primary.py`), and completes the row on exit (or removes a freshly
created row under its launch lock if nothing ever bound a conversation to it).
The plugin's hook copies the spawn ID onto the process's initial primary conversation
request only when `agy`'s parent process matches the launcher's PID and birth token (so a
nested `agy` that inherits the variable cannot claim the parent's row), and
`holds._attach_launched_row` binds agy's conversation ID to that live row and serves its
control socket, idle sidecar and child-result watcher. Plain `agy` runs without a
Meridian launcher, and later conversations from `/clear`, carry no adopt handle and still
create and hold their own rows in `holds.py`.

`meridian agy` requires a terminal; `--dry-run` previews the command without creating a row.
`PluginPrimaryPorts` owns unsupported options, exit chat attribution and the adopt-row
environment handle (`_MERIDIAN_AGY_ADOPT`).
`project_launch_env` carries the project, agent, profile-delivery and approval handles.
When plain `agy` reopens an existing conversation, `holds._reopen` checks
`resolve_continue_target` before acquiring a hold so a chat may not change kind or caller.

A root is not added when its pointer resolves to an existing plugin or `.agents/`
holds skills, agents or loose plugin files. A dangling pointer alone loads nothing. The hook copies the overlay into the request
file and `holds.py` writes it, with the model, into the row's `LaunchPolicySnapshot` and
model selection, which is what a continue replays; a row without them still continues with `-m`.
`profile.py` decides which agent a conversation runs as, for the hook's guidance, the server's spawn
access and the row it writes. What was recorded for the conversation's chat decides, even when that
is no agent; the request file's `agent` counts only while the conversation has no record, since any
process can reopen a conversation. The profile is the recorded one, else Mars's current one, which
adoption records. A named agent with neither may not spawn.

Fresh launches run the profile as an agy custom agent (`--agent`) by default.
`agy/billing_fallback.py` owns explicit `custom_agent = false` delivery: the plugin's
profile block, launch marker, and composed-profile spawn path. Normal callers import
only its `billing_fallback` branch point. A missing native agent file is a normal
first-message case, not that fallback. Persisted fallback blocks keep their delivery
mode when resumed or compacted. The custom-agent setting (`AgyHarnessProfileBase`)
can turn native agents off if billing changes. It reaches
bind through the launch env (`launch_env_from_config`, as OpenCode's version does, under the
field's declared env var) and Mars through
`plugin_hosted.delivered_agents`, which asks `agy/state.py` `delivers_agents`
(`MERIDIAN_DELIVERS_AGENTS=agy` while it is off, so a sync writes no `.agy/agents/`).
`lib/mars_launch.mars_env(delivers_agents=...)` sets or clears the variable; only
`cli/mars_passthrough.py` passes it, for the subcommands that sync (`MARS_SYNCING_COMMANDS`),
since `mars_launch` loads no config. The hook injects the profile Mars resolves by name
(`billing_fallback.py` through `ops/mars.py` `mars_agent_view`, as a launch does; keep
no lookup of its own). Its body comes from the resolved file and its skills from the row's
`skills_structured`, which carries `[package.agents]` and `[agents.NAME.skills]` edits the file
lacks; body and skill paragraphs repeat
what Mars writes into `.agy/agents/<name>.md` (`compiler/agents/lower.rs`), pinned by
`tests/integration/harness/test_agy_profile_parity.py` against the pinned Mars. It
decides from the conversation's own transcript: a transcript holding a profile block gets it again when the context lacks it (after a compaction, even on a
plain `agy --conversation`); otherwise only a conversation the model has not answered, in a
process whose command set the flag (a `/clear` included). Never inject on the flag alone: it is
process-wide, and an older conversation opened in that process, a custom-agent one included,
must not gain a profile. Profile blocks are kept out of `Segment.texts`, so a profile that
quotes a guidance heading cannot suppress the guidance.

`agy/permissions.py` is the single owner of `agy`'s permission CLI flags (`--dangerously-skip-permissions`,
`--mode auto`, `--sandbox`, `--settings`) and `agy_permission_report`, compiled once per launch in
`bind_agy_spec` (argv and the report read the same `AgyPermissions` result) on launch and `--continue`.
It normalizes `approval` `"never"` and `"yolo"` identically, and turns the bundle's uncovered `deny`/`ask`
rules that carry `native_permission` (Mars's `agy` permission strings; read as given, no shape filter) into
one inline `--settings '{"permissions":...}'`. Under `approval: default` or headless `approval: auto`,
`sandbox: danger-full-access` or a constrained sandbox wanting outbound network (`network: allow` or a
non-empty `Hosts` allowlist `allow - deny`) sets `toolPermission: "always-proceed"` in `--settings` (and
omits `--mode auto` and `--sandbox`). Under headless `approval: default` with a constrained sandbox and no
outbound network, it sets `toolPermission: "proceed-in-sandbox"` (keeps the terminal sandbox on and enforces
`permissions.deny`, while auto-proceeding inside the sandbox without prompts). A person's own `toolPermission`
in `--settings` always wins (and an explicit `"always-proceed"` there marks the launch unsandboxed and omits
`--sandbox` and `--mode auto`); `settings.json` is not read and `"permissions"` is not emitted when no rules are carried.
`always-proceed` and `--dangerously-skip-permissions` each turn agy's terminal sandbox off even when `--sandbox`
or `--mode auto` is passed (agy 1.6.2), so never emit either, or report a sandbox or `approval: auto`, under
them. With the sandbox on, `write_file` and approved `BypassSandbox` commands still write to `$HOME`. `agy` uses the last `--settings` and
`--settings` replaces a list, so ours are added to the list agy would have used: the person's
`--settings` (inline JSON or file path; its other keys stay) if it has that list, else their
`settings.json`. Lists we add nothing to (`allow` always) are left as agy reads them; don't union
them, or a person's own `--settings` stops overriding their `settings.json`. The person's
`--settings` leaves `extra_args`. An unreadable source adds a report warning and the launch goes on
(an unreadable `--settings` is passed as given, without ours). It never writes `allow`, and leaves `ask`
out of interactive launches under `approval: never`/`yolo` or `always-proceed`. Headless ask rules become denies. A continue has the rules because the plugin's snapshot has
`tool_rules_recorded=False` (nothing recorded, as against recorded-none): replay asks Mars with `--agent` and no
`--agent-tool-rules`, so the agent's current profile rules apply.

agy checks those rules after its hooks have run, so a person's hook that rewrites a command hides a denied
one from them (1.6.7). The denied shell patterns therefore also go to a `PreToolUse` hook. agy takes no
hook for one launch: `--settings` refuses `hooks`, and a hook in an `--add-dir` folder loads but widens the
workspace, can be rewritten from inside the terminal sandbox, and stays with the conversation when it is
resumed without Meridian. So `agy/user_settings.py` keeps one entry in `~/.gemini/config/hooks.json`, added
by the first launch that needs it, which does nothing unless `_MERIDIAN_AGY_TOOL_HOOK` is in agy's environment.
agy runs hooks in the order of their names across all files, each seeing the last one's rewrite: the entry's
name starts with a control character so that it sorts first. Its text must stay the same in every build, since
an entry that differs is left alone; what changes goes in the variable. A session attached to agy's shared server
(1.6.0 on, off by default) runs hooks in the server's environment, where ours does nothing. An interactive
launch with denied commands therefore sets `AGY_CLI_EMBEDDED=1`, which overrides a `sharedServer` setting. agy
refuses that together with `--server`, so when the person passes `--server` the launch leaves the hook out, warns,
and reports the rules as held by agy's own check only. agy never uses the server for a spawn.
agy reads `hooks.json` and `settings.json` as plain JSON and ignores a whole file with comments or trailing
commas (`mcp_config.json` may have them); `UserSettings.strict_json` makes the launch warn instead of adding
an entry nothing would read. agy also loads no hook from a `hooks.json` that is plain JSON but has a hook of the
wrong shape (`"mine": []`). That isn't checked: the person's rewriting hooks in it don't load either.

agy registers launch and process ports. Its stream connection uses managed stdio;
`agy/events.py` owns outcome, report and cumulative usage extraction. `init.permission_mode`
reports agy's approval policy (`request-review`, or `always-proceed` under
`--dangerously-skip-permissions`), never `"auto"`; `AgyFold.fold_stderr` detects `--mode auto`
fallback from agy's stderr warning instead. The native task source holds the shared drain until
every stdin line has a result, including messages posted mid-turn. Meridian children use the
shared descendant hold and wake-up path. `_MERIDIAN_AGY_RUNNER` disables hook injection, row
adoption and notices in runner-owned processes; it must not reach a nested Meridian launch. An
agy started directly from that model's shell inherits the handle and remains untracked.

Keep the `meridian` MCP server in agy's user-wide `~/.gemini/config/mcp_config.json`,
not in the Mars plugin: agy 1.5.22 adds plugin tools only on turn two, which
invalidates the prompt cache. Per-launch `--settings` rejects MCP config. The server
is available outside synced projects but refuses interactive calls without a
hook-registered conversation. Runner-owned spawns use the same server with the
runner's inherited identity; they never adopt or register a row. agy's default shell
sandbox makes Meridian writes read-only even without `--sandbox`.

agy's user files sit under the OS home, while the watcher grant names a path under
`MERIDIAN_HOME`. A test run with a scratch `MERIDIAN_HOME` but the real `HOME` writes a grant
for its scratch watch directory into the person's real agy settings, where it outlives the
directory. Give a live agy test its own `HOME` too.

The first stdin message carries guidance and task context. A native agent file carries
the profile and its loaded skills' text when available and enabled; otherwise they join that
first message. A skill leaves the message only when the file holds its exact text
(`without_held_skills` in `agy/content.py`), so anything that makes Mars's block differ costs a
repeat, never a missing skill. `agy` reads the file once, when the conversation starts: judge a
resumed conversation by the file it started with, not today's.
Content projection receives the bound launch spec, never raw environment or mutable
adapter state. The spawn hook is off, so nothing re-injects the first message after a
compaction. agy 1.6.4 then keeps the checkpoint's first 49,000 characters or so, the first
message leading; what must survive goes near the top, as the report instruction does.
Ask rules become denies headless; an empty result with `denied_actions` fails rather
than silently succeeding. Native conversations remain in agy's own store and use the
same transcript reader as interactive sessions.

`agy/transcript.py`: `transcript_full.jsonl` is the file (`transcript.jsonl` truncates
  fields). The parser skips and flags what it doesn't recognise; Google documents no format
  and it changes with `agy` versions, so check `agy --version` against the module docstring.

`agy/` also holds what the plugin runs:

- `harness-hook agy` (`hook.py`; events `SessionStart`, `PreInvocation`, `Stop`): dispatched from `cli/entrypoint.py`, so import nothing
  heavy at module level. No blocking locks (registering a request file waits at most 0.5 s for the
  conversation's lock, the one the notice sweep decides closed-ness under), no output for
  no opinion, catch everything. It writes request files, `briefed` and `seen` markers and, at
  `Stop`, the idle-wake marks below (`backoff`, removing `busy`); it claims inbox
  entries at `PreInvocation` and confirms them at `Stop`. The per-call path never reads the
  whole transcript. Its guidance comes from the launch builders in `guidance.py` (local
  imports, about 0.4 s, so only the call that registers a conversation, the one `PreInvocation`
  after the row appears and the first one after a compaction pay it); never fork that text.
  `guidance.append_instructions` reads the row's `LaunchPolicySnapshot`, then the spawn
  `profile.py` found for the conversation, then the process's `ADOPT_ENV` launch row, stopping at
  the first that recorded `append_instructions`. The last gives `/new` conversations in the same
  `meridian agy` process the launch's text; a conversation that runs as another agent than the
  launch's gets none from it. It renders `# Instructions for <model>`
  with the shared composition builder, so interactive `meridian agy` gets the same per-model
  instructions once, re-injects them after `CHECKPOINT`, and injects the new model's block
  after `--continue -m`.
  The row file the server writes is the signal that
  the session's facts can be injected, and `guard.sh` lets the hook run for it until the
  `briefed` marker exists. Whether the model's context holds a block is read from the
  transcript (`context.py`: the steps after the last `CHECKPOINT`), never from "this
  process injected it": a resume starts a new process over a context that has the blocks,
  and a compaction empties the context of a process that injected them. `agy` has no
  compaction hook; `guard.sh` greps the transcript bytes after the `seen` offset for
  `CHECKPOINT`.
- Idle wake (`watch.py`; the `Stop` hook and `guard.sh` are its other halves). The
  watcher is a daemon command the model starts once. It wakes the session with agy's
  `agentapi send-message` and keeps running, or exits when that starts no turn (agy's sandbox
  blocks it), which agy also answers with a turn. A non-daemon watcher makes agy 1.5.19+
  resume every 30 minutes, resetting the cache-warning timer. The hook writes the Perl loop
  atomically to a content-hashed script (`watch/watcher-<hash>.pl`) when missing, prunes
  older hashes, and asks the model to run `/usr/bin/perl <script> <process>` (the conversation comes from
  `ANTIGRAVITY_CONVERSATION_ID`):
  the sandbox exposes system Perl and `watch/` but hides the installed Meridian and
  Mars's `.agy` hook files. The script derives `watch/` from `$0`, opens its lock in `watch/`
  (which `Stop` creates) read-only and holds its `flock` until it exits. It wakes the session when it is idle and
  an inbox or child-result stamp is new. See [the agy watcher state machine](agy/.context/state-machines.md)
  for how the MCP server and hook share result ownership and delivery with `spawn collect`.
  Keepwarm pings and the state reminder arrive as inbox messages.
  The watcher exits silently when its parent is gone (`getppid()` changes). It checks no
  PID of `agy`'s, so it works inside the sandbox's own process list.
  `guard.sh` creates the busy mark on every
  `PreInvocation`. At `Stop`, when no watcher holds the lock, the hook asks the model once
  per turn (`executionNum` 0) to start one; it never asks for a subagent, a cancelled turn, a `/compact` or an `agy`
  in print mode (`-p`, `--print`, `--prompt` on its command line, `state.runs_print_mode`),
  which exits instead of waiting for a wake. When it
  doesn't ask, it removes `busy`. After two asks in a row end with no watcher, it
  skips 2 turn ends before asking again, then 4, 8, up to 32 (`backoff/<conversation>`); a
  `Stop` that sees a watcher running deletes that back-off file.
  Esc leaves `busy` behind, since agy fires no `Stop` for a cancelled turn. `turn_running`
  (`agy/idle.py`) removes it, so everything that reads the mark sees an idle session. It judges by
  the newest `executor_metadata` row and step in the conversation's SQLite database
  (`agy/turn_end.py`, also how the hook knows a turn was woken after an Esc); the rule is in the
  state machine. That schema is undocumented (seen on 1.6.4); anything unreadable leaves the turn
  running. agy's terminal sandbox (Auto mode) has
  its own process list on Linux and hides `~/.meridian`, and the watcher runs inside it: the
  start command names the process directory, and asks for no bypass,
  which models refused (#1125). The sandbox sees only `state.watch_root()` (`agy_root()/watch`),
  read-only, through `read_file(<watch_root()>)` in `permissions.allow` of agy's own
  `settings.json` (`user_settings.py`). **Every sandboxed command of every agy session can
  read and list `watch/`, so only the watcher script and its inputs go there**: the
  content-hashed `watch/watcher-<hash>.pl`, per process
  `watch/<pid>-<birth>/<conversation>.lock` (created by `watcher_running` outside the sandbox)
  and `busy/<conversation>` (`guard.sh`), and per conversation `watch/stamps/<conversation>`,
  an empty file `turn_queue.py` keeps in step with the turn queue (present while it holds entries,
  replaced on every change). Never message text, a sender, a request or a secret.
  The watcher waits on stamps, never on the inbox or spawn rows. Child-result stamps are
  empty files in the process's `children/` directory; never put child IDs or reports there.
  A listing shows conversation IDs and
  process names, and a read-only lock taken on another conversation's file makes its `Stop`
  think a watcher runs (known limit). The hook adds the rule at every conversation's
  registration when it is missing: the hook runs for a hand-started `agy` too, a per-session
  `--settings` rule would not reach one, registration comes after agy's own start-up writes
  to the file, and `/config` rewrites the file. agy reads the file only at start (probed on
  1.5.20), so a rule the hook adds applies from the next start. Meridian also adds it
  before every agy launch. The adapter and the hook name the same watcher rule and
  user-wide MCP entry in `agy/user_settings.py`. Launch warns when it cannot add an entry;
  the hook records the warning in its log. A watcher that cannot see `watch/` or
  open its lock says so and exits.
  These files live in the `agy` process directory and its part of `watch/`, so the notice
  sweep's removal of both is their only cleanup. Messages and child results arrive through
  `PreInvocation`.
- `harness-mcp agy` (`mcp_server.py`, `holds.py`): a spawn's runner holds its row, so
  `commands.py` gives it the Rust helper (`lib/mcp/helper.py`). An interactive session's server
  stays Python because it holds the rows. The shared tool in `lib/mcp/server.py`
  checks the command before row lookup or subprocess creation. agy's default shell sandbox
  makes `~/.meridian` read-only or hidden, so catalog reads need this route too. The server
  alone adopts and holds rows; the hook only records delivery for an adopted row. The
  server holds one row per primary conversation through `launch/primary_hold.py`,
  with no runner PID, so the launch lock is the row's liveness. Adoption takes a
  per-conversation lock separate from the inbox until it binds and publishes the row.
  A second server in the same agy process (an old plugin copy awaiting sync) uses the
  published row only while its launch is live; it does not run another sidecar. Stdout is the MCP transport. Each command runs with piped stdio and the identity of
  the calling conversation's row, never the session environment the server inherited
  from the shell that started `agy`. On adoption (including after `--continue`), the
  server asks Mars for the named profile and resolves spawn access as a root launch.
  Without a resolvable profile, it uses the profileless default. The server publishes
  the decision with the launch number for other servers of that process. `call_env` carries a denial
  to the CLI without adding a sandbox, network or PID namespace restriction.
  A shell without Meridian IDs can recover that same spawn and chat from its own
  `ANTIGRAVITY_CONVERSATION_ID` (`agy/shell_session.py`). The published hold must match the
  shell's source project and live spawn, and a released TUI presence lock rules out a conversation
  the TUI left. Never use the root conversation as a fallback for a native subagent's shell.
  This read grants no sandbox access; if the state is hidden, the shell has no session.
  Each hold also runs the idle sidecar (`lib/launch/hold_idle.py`: closes the conversation's
  old stretch, then `sidecar.run`) with `AgyIdleSensor` (`lib/harness/agy/idle.py`). The
  sensor asks `turn_running()` (same file) whether the turn is live, as above. Each poll that sees the turn start or stop (an Esc counts as a stop) reports
  it once through the hold's `record_turn_activity(launch, ...)`, which writes the row's
  `primary_meta.json` (`activity` only: an agy row has no runner and no other field); a failed
  write is logged to stderr and retried at the next poll. On each turn end the sensor reads the
  transcript past the persisted offset in `proc_dir/sensor/<conversation>.json` (initialized from
  `requests/<conversation>.json`'s `initial_offset`, or `after_last_complete_turn` if absent).
  The hook records `segment.open_turn_offset` on both events: it keeps the turn that triggered
  registration, since `agy` writes the launch prompt's `USER_INPUT` before `SessionStart`. A
  transcript that shrank resets to `after_last_complete_turn` and fast-forwards the injection
  journal instead of replaying from byte 0. A step with `type` `USER_INPUT` and `source`
  `USER_EXPLICIT` is a typed prompt: a return, with its `created_at` as `returned_at_ms`. A
  wake's `SYSTEM_MESSAGE` (and hook-injected `SYSTEM_SDK` steps) is not. An unreadable transcript
  reports nothing and is retried next poll. `IdleState.last_turn_id` is the step index of the
  last typed step the stored stretch saw. `hold_idle.py` reads it before closing the old stretch
  on a reopen because the sidecar's first arm (an identity pin that opens a stretch with no
  return) overwrites it with none; the sensor treats a typed step equal to it as already
  reported. Reattaching inside the same running `agy` TUI (`<pid>-<birth>` with persisted
  `armed=true` in `sensor/<conversation>.json`, e.g. an MCP server restart or retried hold) skips
  `close_on_launch` and resumes the open stretch and pending prompt (`sidecar.run(...,
  reattach=True)` + `Keepwarm.recover()`); a new `agy` process has a fresh `proc_dir` (real
  reopen), closes the old stretch, and `turn_queue.claim` drops foreign-process prompts
  (`origin_process != proc_dir.name`). While idle without `_unreported`, the sensor still peeks
  the transcript tail to catch turns that finished while the MCP server was down.
  The sensor is also the sidecar's `PromptSink`: before claiming a prompt slot, the sidecar calls
  `AgyIdleSensor.prompt_facts("reminder" | "ping")`, which checks `_wake_blocker` (the watcher
  runs, no turn runs or awaits reporting, and Esc did not stop the last one), reads the latest response's context tokens and, for
  reminders, verifies the recorded terminal. When `prompt_facts` returns a `Refusal`, no slot is
  claimed, the sidecar logs `idle.prompt_skipped` in `debug.jsonl`, keeps an owed reminder owed,
  and retries with bounded backoff before `cold_at` when the blocker is retryable (not after Esc).
  Core skips a context under `min_warm_tokens`, leaving the prompt owed.
  Otherwise core claims the slot in `KeepwarmState` (`idle/keepwarm/`), compares
  context tokens against `compact_min_tokens`, renders the prompt text, and calls
  `AgyIdleSensor.send(nonce=..., text=..., expires_at=...)`, which queues the text through
  `turn_queue.enqueue` with `entry_id=nonce`, `origin_process=proc_dir.name`, no sender (so no
  notice is owed if it is never shown), and `expires_at` (`claim` and `confirm` drop an expired
  or foreign-process prompt instead of injecting or re-queueing it, and its render has no
  peer-message framing). Compaction outcomes and compaction-not-offered reasons travel to
  `debug.jsonl` (`idle.compaction`). Turn origin is recorded at injection time, never parsed from message
  bodies: `hook.py` appends compact JSONL records (`{"offset": ..., "kind": "wake"}` for peer
  messages and finished-spawn `child_results`, `{"offset": ..., "kind": "prompt", "nonce": ...}`
  for idle prompts; nothing for guidance) in one `O_APPEND` write to
  `proc_dir/injections/<conversation>.jsonl`. On turn end, the sensor consumes records up to
  the tail's end offset: any `"wake"` makes the turn a wake (even beside a prompt); otherwise a
  `"prompt"` supplies `prompt_nonce` and `prompt_replies` (non-tool `PLANNER_RESPONSE` steps at
  or after `prompt.offset`); `agy`'s own system messages are neither. Ping
  turns can use tools: `PreToolUse` carries no read-only flag. `sidecar_keepwarm.py` drives
  timers, retries, and compaction; when prompts end, the watcher stays up silently without an
  extra wake turn. The sensor clears the input box without restoring any draft and reports the
  outcome of an idle compaction attempt to core.
  See [agy's state machines](agy/.context/state-machines.md) for the terminal checks and
  compaction turn accounting.
  `/clear` writes nothing to the old conversation and starts another, so the sensor reads
  the TUI's `flock` on
  `~/.gemini/antigravity-cli/presence/<conversation>.lock` (dropped on `/clear` and on exit; a
  missing file or failed probe counts as held), reports `user_prompt` once when it is gone, and reports
  no turn end until it is held again. Without that, the old conversation's watcher keeps
  waking it for pings no one sees.
  Config reaches the sidecar through `holds._idle_env`: `call_env(row)`, which is the server's
  environment through `env_registry.session_free_env` (injected handles and hook payload
  dropped, config inputs kept) plus the row's identity (its spawn ID, chat ID, project root
  and runtime root), and `_MERIDIAN_HARNESS=agy`; the result is
  `SidecarContext.env`, which `IdleService` and notice delivery read. Without
  `[harness.agy.idle] ttl_seconds`, `agy/idle.py::detect_ttl` estimates the cache TTL from
  the latest `PLANNER_RESPONSE` model in the transcript (600 s for Gemini, the
  `HARNESS_CACHE_SECONDS` default for any other or unknown; all `estimated=True`). `holds._run_loop`
  runs each hold's coroutine on its own `new_event_loop()` and closes it without joining the
  default executor (`asyncio.run` would): a notice mid-send in a `to_thread` worker lasts up to
  10 s, and `primary.complete` must run within the ~400 ms agy gives the server. A serving
  failure completes the row as failed.
- `turn_queue.py`, `notices.py`, `steps.py`: `agy` 1.6.4 cuts each `PreInvocation`-injected step at
  48 KiB including its ~227-byte `<SYSTEM_MESSAGE>` wrapper, so `steps.py` splits injected text
  into UTF-8-safe steps of at most 40 KiB (`MAX_STEP_BYTES` on the injected text alone, leaving
  ~8 KiB of wrapper headroom), and `child_results.py` places the `spawn ack` instruction in its own
  step. A queued message (`DeliveryKind.QUEUED`) is injected at the next `PreInvocation`
  (`turn_queue.claim` moves it from `inbox/<conversation>.jsonl` to `inflight/<conversation>.jsonl`
  and records the transcript's byte size as `offset`; `render_steps` opens every step with
  `[meridian:message]` or `[meridian:prompt]` so `context.py`'s `_QUEUED` regex skips all parts
  when scanning for guidance or agent profiles, and puts `[meridian:<id>:k/N]` at the tail of each
  intermediate part k of N and `[meridian:<id>]` at the tail of a single-step or final part) and
  confirmed at the turn's `Stop` (`turn_queue.confirm` requires every part's tail marker in the
  transcript past the minimum `offset` across the unconfirmed in-flight batch; `agy` appends each
  step to the transcript when it injects, before the model call, so an Esc'd turn's markers are
  present while a truncated step is never confirmed). An entry missing any part's tail marker goes
  back to the
  inbox, which wakes an idle session; a turn with no `Stop` leaves its batch in flight for the
  next one. Confirm runs before the watcher ask, since an ask's `continue` reply must not defer
  it. A message injected three times without showing stays in flight, uninjected, and is owed
  a notice; `settle_undelivered` checks both files against the whole transcript. An in-flight
  entry an older build wrote has no size and is read against the whole file. `guard.sh` starts
  Python for `PreInvocation` only for queued messages, never for in-flight ones. The sender
  arrives as data (`MessageSender`, from `meridian message` through the route), never parsed
  from the text. Nothing is sent at exit (the server has about 400 ms before SIGKILL);
  `send_owed_notices` runs at the next server start and in primary-launch recovery, from the
  sender's project, removing each entry only after its notice was attempted. A tool call
  with no held row returns an error and never runs anonymously.

The shell guard and Mars declarations are in `src/meridian/mars/`; the guard hard-codes the
paths in `agy/state.py`.

### If the terms forbid launching agy again

Stop spawns through config: `[spawn] deny_headless_harnesses = ["agy"]`, or remove agy
from Mars's `harness_order`. Restore printed `meridian agy` launches by reverting
Meridian commit `710fb8e71`; restore Mars's unpinned-agy refusal by reverting
mars-agents commit `8c683f66` (#525). Keep no dormant launch-refusal or printing path.

## Adding a Harness

Follow [adding a harness](.context/adding-a-harness.md) and touch
every file in `HARNESS_EXTENSION_TOUCHPOINTS`.

## Depth

[.context/CONTEXT.md](.context/CONTEXT.md) holds contracts, approval routing and the
terminal event table. See also [adapter-notes.md](.context/adapter-notes.md), [pi-drain.md](.context/pi-drain.md),
[session-transcripts.md](.context/session-transcripts.md) and
[pi-integration.md](.context/pi-integration.md).
