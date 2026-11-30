# Adding a harness to Meridian

A harness integration supplies an adapter, projection, transport, event semantics,
and native transcript reader. Keep harness-specific behavior in `lib/harness/`;
shared launch and streaming code consume those ports. Pi is the worked example
below, using the current installed-runtime integration.

## Start with runtime evidence

Probe the real binary before designing the adapter. Use a cheap model and capture:

- `--version` and `--help`, including model, prompt, session, and permission flags;
- one successful turn and one provider/model failure;
- streaming/RPC acknowledgements, tool results, usage, and terminal events;
- native session storage, resume, fork, and session-switch behavior (Meridian follows a
  native `/resume` on a best-effort basis; `meridian --continue <chat>` and
  `meridian session browse` are the reliable ways to resume, because they record which
  run owns the chat);
- ambient extension, skill, context-file, and config discovery;
- cancellation, EOF, and process-group cleanup.

Do not infer identity from cwd, timestamps, or the newest transcript. Determine how
an integration can assign an entry identity and obtain launch-correlated exit
identity. If it cannot prove an exit, return unresolved evidence.

## Adapter and registration

Read these contracts before implementing:

- [Harness intent](../src/meridian/lib/harness/AGENTS.md)
- [Harness architecture](../src/meridian/lib/harness/.context/CONTEXT.md)
- [Adapter API](../src/meridian/lib/harness/adapter.py) and the defaults adapters build on
  ([`adapter_base.py`](../src/meridian/lib/harness/adapter_base.py))
- [Launch intent](../src/meridian/lib/launch/AGENTS.md)

`HARNESS_EXTENSION_TOUCHPOINTS` in
[`harness/__init__.py`](../src/meridian/lib/harness/__init__.py) lists the registration
seams. Add the `HarnessId` member, then call `register_harness` with `LaunchPorts` (adapter,
spec class, projection ports, semantics) and `ProcessPorts` (extractor, transport map, idle,
route and event ports); import the
modules in `_run_bootstrap()` and register the adapter in
`HarnessRegistry.with_defaults()`. Beyond those, a harness declares what it can do
and the rest of the code asks the adapter or the registry:
`contract.bootstrap_mode` marks a managed primary, `contract.workspace_roots` says how
it takes workspace roots, and `read_last_model()` and `native_session_evidence()`
read its native session files. CLI help and shortcuts derive from `HarnessId`.

Two places outside `lib/harness/` still name harnesses, and a new harness edits
them when it needs the behaviour: `HarnessConfig` in `config/harness_models.py` (its
`[harness.<id>]` table is dropped until it has a field), and the optional candidate
listing in `ops/session_repair.py`. The name branches left in `launch/`, such as Pi's
session role and drain coordinator or OpenCode's version env, are behaviour only that
harness has. Everything else outside `lib/harness/` imports only the contract in
`adapter.py` and asks the registry, or `command_ports.py` for what short-lived commands
need; `meridian.dev.lints` rejects importing a
harness's own module, `adapter_base` or `legacy_native_stores` from there. `legacy_native_stores.SUPPORTED` is a closed list of the harnesses
older builds wrote chats for; a new harness never joins it. Do not add another harness-name list or
`== "claude"` branch outside `lib/harness/`; give the adapter a capability instead.

A harness the person starts themselves, like Antigravity, is the exception: Meridian never
runs it, so it gets a `HarnessId` member with `launched_by_meridian` false, an adapter with
launch ports only (including registered `PrintedLaunchPorts`), no process ports, and its name in
`PLUGIN_HOSTED` (`lib/core/types.py`), which `lib/harness/plugin_hosted.py` dispatches on. Its plugin calls `meridian` commands, and rows it
holds are told apart by `is_plugin_hosted`; see [`lib/harness/AGENTS.md`](../src/meridian/lib/harness/AGENTS.md)
and [Using Meridian from Antigravity](antigravity.md).

The adapter declares capabilities and a `HarnessContract`, resolves `SpawnParams`
into a launch spec, and projects composed content onto the harness's actual
instruction and user-turn channels. Declare every `SpawnParams` field in
`consumed_fields` or `explicitly_ignored_fields`; import-time accounting rejects
uncovered fields.

Use `env_defaults()` for launch-aware values that explicit child environment may
override, and deliver forced adapter policy through `project_launch_env()`; agent/auth
directories and native transcript stores need explicit contracts, not blanket
config isolation.

### Native identity

Native-session adapters opt into the base template with `native_identity = True`.
Implement the primitives rather than overriding `plan_native_identity()` or
`finalize_native_identity()`:

| Port | Responsibility |
|---|---|
| `native_store_for_launch()` | Resolve the absolute store from child env/cwd and operation, without writes |
| `pin_native_store()` | Pin that store in the child environment |
| `assign_session_id()` | Retain a resume ID or assign an owned create/fork ID |
| `validate_intent()` | Reject unsupported sources or identity operations before exec |
| `refused_identity_flags` | Reject passthrough selectors that would contradict the bound identity |
| `continues_in_source_store` | Declare operations that retain the source namespace |
| `resolves_untracked_source` | Declare whether raw resume references can be resolved |
| `resolve_native_session_file()` | Resolve and validate the exact ID within its recorded store |
| `classify_store_move()` | Say why a resume's store differs from the recorded one, as a `NativeStoreMove` (`project_moved` or `config_root`, with the adapter's `fix` line for the latter); the default `None` means no move, and the resume reports the transcript missing |
| `locate_native_session()` | Find other native files for a recorded ID, within the recorded config root only; used on a tracked `--continue` whose recorded file is missing. One distinct file is linked back and used, several refuse. The default finds none |
| `tui_recovers_directory` | `True` when the harness's own TUI asks for a new directory once its recorded one is gone; a `--continue` that relocate could not repair then offers "launch anyway" (Pi, OpenCode) |
| `native_cwd()` | Return the directory the harness itself records for the session, or `None` |
| `plan_native_relocate()`, `apply_native_relocations()` | Plan and apply what `session relocate` changes in the harness's own state. Relocate decides the move (`cwd_from` is `native_cwd()`, `cwd_to` its rebased form); the harness only changes its own record, using the `--native` file when given (a harness without one refuses it: the base method refuses `--native` unless `native_transcript_choice` is set, and a harness implements `_plan_native_relocate`). The plan names the `source` file apply acts on; apply gets only plans without a refusal; defaults change nothing |
| `observe_after_exit()` | Return `PostExit` evidence; do not bind or persist it |

An adapter that must create the native session itself before exec (Codex fork today)
overrides `create_session_before_exec(request)`; the default returns `None`. The request
names the operation (`create` for a fresh launch, `fork` with its source session; a resume
never calls the port) and carries the native store, the prepared launch surface (`None` for
a spawn fork a background worker launches), the working directory, and a child environment
built from the base one. `HarnessPrelaunchState.route_payload` carries in-memory launch facts to the
bundle's `primary_message_route`, which receives a `PrimaryRouteContext`. The guarantees
are in `src/meridian/lib/launch/.context/CONTEXT.md`.

Launch owns entry binding, exit allocation, and invocation attribution. Transcript
reads use the recorded `(harness, native_store, id)`; ambiguity is an error, never a
reason to choose a replacement.

## Projection, transport, and facts

Projectors translate the resolved spec into argv/env or transport payloads. Split
launch modes only when their protocols differ. Declare `_PROJECTED_FIELDS` and
`_DELEGATED_FIELDS`, and run `check_projection_drift()` at module import.

A projector either applies a profile's `tools`, `sandbox`, and `approval` or drops
them without a warning. Record which in the
[Permissions by harness](agent-profiles.md#permissions-by-harness) table when you
add a harness.

Define passthrough policy per flag: model overrides can be last-wins, but identity,
transport mode, and managed extension selectors must not silently contradict
Meridian's launch. Keep native skill, context-file, and prompt-template discovery
enabled for spawns as it is for primary sessions. Suppress an ambient code-loading
surface only when the integration owns it explicitly; Pi suppresses extensions
because Meridian selects its RPC bundles. Keep interactive starting prompts in the
harness's supported prompt channel and apply the shared argument-size guard where
prompts use argv.

A connection implements start, stop, event streaming, cancellation, and supported
control messages. Keep RPC acknowledgements independent of event consumption;
bound writes, acknowledgements, and shutdown waits. Treat uncertain prompt delivery
as uncertain, not an invitation to replay it.

Register event-name descriptors through the bundle's `HarnessSemantics`. Payload
resolvers classify outcomes that depend on content. Shared normalization dispatches
by harness first; never add harness event names to shared `semantics.py`. If a
stream multiplexes child sessions, expose `primary_event_scope` so child terminal
events cannot finish or fail the parent.

Extractors fold live attempt facts: report text, native reply IDs, and usage.
Count each usage increment once; absent or malformed operands stay unknown. A
native-turn fallback may read only replies named by this attempt's events from
its recorded store. Stderr is diagnostic, not identity or completion authority.

Bootstrap order is load-bearing: adapter bundle registration, projection drift
guards, extractor wiring, then cross-adapter field accounting.

## Claude: prompt caching

Meridian sets `CLAUDE_CODE_PROMPT_CACHE_TTL=5m` for a non-interactive Claude spawn
whose agent profile says `mode: subagent`, or that runs no agent profile,
including resumes via `meridian spawn --continue`. This is a process-environment
override: it replaces inherited values and Meridian `--env` / `[env]` values. A
primary-mode spawn resumed with `--continue` is no different: the snapshot records
the agent name, and the mode is re-read from that profile at each launch, so the
exemption follows the profile's current `mode`.

A spawn of a `mode: primary` agent gets no TTL variable from Meridian. Its effective
TTL is whatever the child resolves on its own: the launching environment plus any
`--env` / `[env]` value, or, when no variable is set, Claude's own default (one hour
within subscription usage, five minutes otherwise). Claude's `settings.json` `env`
block is reapplied after launch and can override this too, as described below.
The rationale for leaving the choice to the session is that primary-mode roles
orchestrate for hours and can wait on children longer than five minutes; a wake
inside the TTL does not rebuild the cache, but one past it does.
Interactive primary sessions keep their existing environment and Claude cache
settings.

Claude reapplies its own `settings.json` `env` block after launch. An entry there
setting `CLAUDE_CODE_PROMPT_CACHE_TTL=1h` overrides Meridian's injected value.
Remove that entry to use Meridian's spawn policy; use Claude's `promptCacheTtl`
setting for a primary-session preference instead.

Claude treats `claude -p` as a main conversation, which can otherwise use the
more expensive one-hour cache on a subscription. For subagent-mode and unprofiled
spawns, five-minute caching avoids that write premium, but such an agent that
waits longer than five minutes may need to rebuild its cache. This does not change
Claude's built-in subagent TTL (`CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL`) or enable
caching when it is disabled. The main-conversation TTL variable requires
Claude Code 2.1.242 or later. See
[Claude Code's cache controls](https://code.claude.com/docs/en/prompt-caching#choose-the-ttl-yourself).

Claude also records the system prompt itself. `--system-prompt-snapshot` defaults
to `on`: Claude renders the prompt on the conversation's first request and reuses
that record on every later request and resume, even when a later launch passes
different text, until the conversation is compacted. Meridian still writes its
recomposed prompt file and passes it, but Claude keeps its own copy. An
agent-profile, skill, or launch-config edit therefore does not reach a continued
Claude conversation until compaction; start fresh or use `--fork-fresh` to apply it.

## Claude: bundled mods

Interactive Claude primaries load Meridian's Claude Code mods from
`src/meridian/claude_runtime/` with `--plugin-dir`; spawned (`claude -p`)
sessions load only session-boundary.

- **meridian-session-boundary**, always: records the native session and
  messaging socket at SessionStart.
- **meridian-idle**, interactive primaries: idle push and cache warning; core
  (`meridian idle`) makes every decision.
- **meridian-first-turn**, interactive primaries: submits the starting prompt
  (`starting-prompt.md`, named by `_MERIDIAN_CLAUDE_FIRST_TURN_PATH`) as the first
  user turn, so it is not on the `claude` command line, where `ps` shows it and a
  `pkill -f <word>` elsewhere can kill the session. A launch keeps the positional
  argument when the mod will not run: it was not found, the passthrough args hold
  `--bare` or `--safe-mode`, `CLAUDE_CODE_SIMPLE` or `CLAUDE_CODE_SAFE_MODE` is set,
  or Claude is older than 2.1.314.
- **meridian-spawn-watch**, interactive primaries when
  `harness.claude.spawn_watch.enabled` is true (default): when the lead goes
  idle it runs `meridian spawn collect`, submits the owed background-child
  results as a new turn, and runs `meridian spawn ack` once that turn starts.
  Core decides what is owed (`lib/ops/spawn/owed.py`); the mod's README covers
  its delivery rules.

### Primary message delivery and Claude's inbound gate

`meridian message <primary chat ID> [-C <root>]` connects to the control socket the
primary's launcher serves. The launcher binds it once Claude has published its messaging
socket, which meridian-session-boundary records at SessionStart and which is Claude Code's
cross-session peer lane, and forwards each message there. Claude decides delivery, not
Meridian, and the command can only report that the message was posted. Address a primary by its chat ID or its spawn ID; both survive a
`--continue`. `-C <root>` reaches a primary in another project.

A Codex or OpenCode primary's launcher binds the same socket over the observer connection
it already holds, once the TUI process is running, and unbinds when the TUI exits. A message
starts a turn when the session is idle and joins the running turn otherwise; while the TUI is
on that session it renders the message, and the sender is told it was delivered once the server
acknowledged it. Meridian never answers an approval an injected turn raises: the TUI shows it
for the person, as long as it is on that session.

The route serves only the session the launcher started, and refuses once the TUI leaves it, so
a message does not run where nobody sees it. On Codex the observer is subscribed to every
thread's lifecycle events but not to their turns, so it sees a move only from those: a
`thread/started` for a thread that is neither ephemeral nor parented (`/new`, `/fork`), or a
status or goal event naming a thread that was not announced as a helper (`/resume`; title helpers were seen ephemeral and other helpers are judged by the same
rule, subagents are parented, `thread/closed` and `notLoaded` are unloads). OpenCode's stream
is global, so there a move is a `session.created` with no parent and another id, and on V2
also a `session.forked` for another id (Fork session, at the moment of the fork) or a
`session.inbox.enqueued` for an id that is neither the first session nor a session announced
with a parent (the human typing in a session they switched to). A subagent's session is
created with a parent and never forks. A child whose `session.created` fell in a stream
reconnect gap reads as a move; the refusal stays honest. The refusal is sticky and
changes nothing else: the socket stays bound, and `harness_session_id`, the idle sensor and
`--continue` stay on the first session. Two gaps: OpenCode sends no event for the new-session
(`ctrl+x n`) or switch-session (`ctrl+x l`) command itself, so a message sent before the
human types anything there goes to the first session and reports delivered; and a TUI that
returns to the first session stays refused until relaunch. Following the TUI instead needs a signal that Codex `/resume` of a
loaded thread and OpenCode session switching do not give.
 On OpenCode
V2 a message carries text only, so the server runs it with the session's last model, which is
the one the person picked in the TUI. V1 copies the agent and model of the session's last
committed turn, so an agent switched in the TUI since then is not followed. If the OpenCode attach failed and the launch fell back to a
black-box session, no socket is bound and the sender gets the no-route error.

Claude's `crossSessionInbound` setting picks the policy:

| Value | Behavior |
|---|---|
| `accept` | Deliver straight to the session's queue. |
| `hold` | Park messages for review. |
| `refuse` | Turn peer messages away; a reply that needs a route fails. |

With the setting absent, Claude runs a permission-mode parity check. A message
that does not attest the sender's mode — Meridian never attests one, because an
agent could then use `meridian message` to steer a bypassed session past review —
is held for approval when the receiving session bypasses prompts. That includes
`permissions.defaultMode: "auto"`. The hold appears as "Held peer message …
not delivered to Claude (1 held)" and releases only when the person approves or
the message expires; a headless host has no approval surface, so it expires.

To stop the approval prompt, set `"crossSessionInbound": "accept"` in
`~/.claude/settings.json` (or `/config` → "Messages from your other sessions").
It applies to every peer message that session receives, not only Meridian's, so
a session that bypasses prompts will act on another session's message without
review. `"refuse"` is the opposite: no peer message is delivered, including
`meridian message`. A repository or managed settings file can tighten the value
but cannot loosen it.

Messages to spawned sessions are unaffected: they use Meridian's own control
socket, with no Claude gate in the path.

## Pi: installed runtime and four extensions

Meridian resolves `MERIDIAN_PI_BINARY`, otherwise `pi` on `PATH`, and probes
`--version`/`--help` before launch. It does not bundle Pi or provide a wrapper
runtime. Both roles require stable Pi >=1.1.0 and <2, matching the managed
extensions' peer contract. Older, prerelease, unrecognized and newer-major
versions fail before model work. The compatibility probe additionally checks
different flag surfaces for native primary and spawned RPC roles; requirements live in
[`pi_runtime_resolver.py`](../src/meridian/lib/harness/pi_runtime_resolver.py).

Spawned completion requires Pi's 1.1 lifecycle contract: `agent_settled` with a
Boolean `aborted`, plus compaction start/end events. It is runtime-qualified on
Pi 1.1.0, which is also the pinned extension-development SDK. The version and
flag gates reject known unsupported runtimes early; actual settlement frames
remain validated fail-closed.

| Launch | Transport and discovery |
|---|---|
| Primary | Native Pi TUI, no `--mode rpc`; native ambient discovery remains enabled |
| Spawned | `pi --mode rpc`; native skills, context files, and prompt templates remain enabled; suppress ambient extensions unless `load_all_pi_extensions = true` |

Both roles load the stable bundles listed below where enabled; `meridian-idle` and `meridian-message` load only for interactive primaries:

- **managed-bash**, when `harness.pi.background_tasks.enabled` is true and
  `disable_managed_bash` is false: `bash`/`bash_manage`, `/ps*`, task records,
  process-group ownership, and reload/recovery.
- **meridian-spawn-watch**, when `harness.pi.spawn_watch.enabled` is true:
  canonical direct-child observation, `/spawn*`, and tool-boundary or idle result
  delivery. Idle delivery opens only after the lead's own turn ends, so a
  resumed or reloaded lead is never handed an automatic turn before the user acts.
- **session-boundary**, always: bounded native lifecycle evidence, correlated by
  launch nonce and Pi PID. Only a final readable `session_shutdown(reason=quit)`
  verifies exit identity; a switch, reload, stale context, or corrupt record does
  not authorize a last-seen-session fallback.
- **meridian-idle**, interactive primaries only: translates Pi idle/input events
  into core idle push and warning decisions. It never loads in spawned RPC
  sessions.
- **meridian-message**, interactive primaries only, and loaded first: serves the primary's
  control socket (`meridian message`) from inside Pi, at the path the launcher passes in
  `_MERIDIAN_PI_CONTROL_SOCKET`, and only in TUI mode. It binds at `session_start`,
  except at the first startup of a launch that passes a prompt
  (`_MERIDIAN_PI_LAUNCH_PROMPT`): it binds at the first `agent_start`, so a message
  cannot start a run before the launch prompt does. A message becomes a user turn
  through `pi.sendUserMessage` with `deliverAs: "steer"`, which Pi reads only while a run
  is streaming, so an idle message starts a turn. Pi's call returns nothing, so the reply
  is `posted`, never `acknowledged`. During a manual `/compact` the extension refuses,
  because Pi rejects the prompt and shows the rejection only as an extension error;
  auto-compaction runs inside the active run and queues the steer. Load order matters:
  Pi awaits `session_shutdown` handlers in load order, and loading first closes the
  socket before `managed-bash` waits on its tasks. A listen failure shows as a
  "Meridian messaging is off" notice. The launcher serves no socket for a Pi primary,
  so `control_actions.jsonl` does not record its messages.

Primary child notifications do not auto-stop the TUI. Spawned completion uses
quiescence: parent idle, reconciled transitive descendants finished, private work
resolved, and owed results consumed or causally delivered. Extensions write
durable files; RPC stdout stays reserved for the native transport.

Pi agent/auth state defaults to `~/.pi/agent`, honoring `PI_CODING_AGENT_DIR`.
Sessions go where Pi keeps them: `PI_CODING_AGENT_SESSION_DIR` when set, otherwise
`<agent dir>/sessions/--<cwd>--/`, for primaries and spawns alike, so plain `pi -r`
lists them. Pi's `sessionDir` setting is not followed, because Meridian passes the
store as `--session-dir`. Resumes retain their recorded store, which is how sessions
older builds wrote under `~/.meridian/meridian-pi/sessions/` keep resuming. Identity
projection passes `--session-dir` plus an assigned `--session-id` for create/fork,
or the exact `--session <file>` for resume. Fork also passes `--fork <source-file>`.

Interactive primaries also default `PI_CACHE_RETENTION=long` when the variable is
absent; spawned RPC sessions are untouched and an inherited or configured value
always wins. Set `PI_CACHE_RETENTION=short` to retain Pi's short-cache default.
This launch default is independent of `[idle]`: the idle extension reads the
effective variable and Pi's reported provider to schedule the cache warning
for `anthropic` and `openai`. `openai` is scheduled against 30
minutes, because OpenAI's `24h` retention typically lasts about that long.
Unknown provider IDs remain push-only.

### Build and package

TypeScript sources live under `src/meridian/pi_runtime/extensions/`. Build all
four bundles before launch:

```bash
cd src/meridian/pi_runtime
pnpm install --frozen-lockfile
pnpm run verify:extensions
```

Output is `dist/extensions/<name>/index.js`. Projection prefers the package's
built bundles and falls back to `~/.meridian/pi/extensions/`; it does not copy
extensions into per-launch agent directories. A missing required bundle fails
with build guidance. The Python distribution includes the compiled JS as package
data, so end users do not build extensions during a launch.

See the [extension contributor guide](../src/meridian/pi_runtime/README.md),
[Pi integration contract](../src/meridian/lib/harness/.context/pi-integration.md),
and [delivery contract](../src/meridian/pi_runtime/.context/delivery-contract.md)
for ownership and crash semantics.

## Native transcripts and Mars

Implement transcript resolution, parsing, capture qualification, and witnesses for
the harness's native format. `session log`, export, search, and archives read native
transcripts, not a Meridian runner-history copy. Schema changes must update the
exact readers and their focused checks together.

Mars owns model aliases, listing evidence, and launch routing. Provide a harness
model namespace and launch route; do not route by model-name patterns or display
curation. For Pi, compare:

```bash
meridian mars models list --harness pi --all --live
pi --list-models
```

A listed model still needs a successful real launch to prove runtime eligibility.

## Verification

Verify the smallest useful seam first, then the full project gate:

1. Import/bootstrap, field accounting, argv/env projection, event semantics,
   usage folding, and exact native-identity validation.
2. Real cheap-model success and failure, cancellation, control injection,
   resume/fork, and readable `session log`.
3. Primary and spawned launch shapes separately. For Pi use the
   [manual gate](../tests/smoke/pi-manual.md) and relevant
   [quiescence scenarios](../tests/smoke/pi-rpc-quiescence.md).
4. Built wheel/sdist contents and an installed-package launch. Pi artifact
   checks live in `scripts/verify-pi-extension-artifacts.py`.
5. Before shipping harness/lifecycle changes, run the explicit
   `scripts/preflight.sh full`: Ruff, Pyright, locked Pi dependency install and
   bundle build, every Python test, and `uv build --no-sources`. Routine branch
   pushes run the 60-second fast gate instead; full/compatibility CI runs on
   dispatch/nightly. See [development setup](../DEVELOPMENT.md).

Automated fault fixtures protect destructive or hard-to-reproduce boundaries;
real-runtime smoke proves the CLI workflow. Report those evidence types separately.
