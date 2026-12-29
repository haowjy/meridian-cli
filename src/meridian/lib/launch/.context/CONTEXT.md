# Launch contracts and rationale

## Composition and identity

Preparation resolves policy and composes content; binding supplies per-run values
and may run for preview. Spawn preparation keeps composed content unprojected; bind
projects it after the adapter resolves native profile delivery. Projection runs even
without a capabilities block. Adapter content channels are refreshed without replacing
bound runtime facts or paths. Materialization writes only for real launches. Overlapping
finalizers cover partial setup and pre-run failure, relying on idempotent completion.

`env_registry.env_for_child` is the common inheritance boundary for harnesses and detached
workers. A worker keeps its caller boundary and limits; harness binding uses
`inherit_child_env` to apply harness-specific blocks before replacing that boundary.
It keeps configuration inputs, but drops session and transport handles the environment
registry marks `child=False`. Bind supplies the new session's handles; a harness started
by a machine call is a local session, not another forwarded command.

Bind replaces the inherited caller boundary with the new process's sandbox,
the [resolved spawn capability](permissions-platform.md#command-routing-and-spawn-capability),
and network policy in
the child environment. Before that, a spawn's bind (not a primary's) refuses a child
whose sandbox or network is weaker than the boundary it inherited: every spawn launch
binds (`spawn`, its background worker, `streaming serve`), so this is the one place
the floor is enforced. The CLI checks the catalog's spawn-capability tier after it
parses the arguments. A dry run keeps the floor check but does not need spawn capability. User-config detection contributes warnings,
not the child guardrail or permission report. Projected roots are not part of that
guardrail. Mars owns model and harness selection and policy precedence (including ranking `--fork` /
`--fork-fresh` / `--from` inherited defaults once via `--inherited-*` and `--inherited-rank`,
computed once before agent resolution: `below-profile` only when a typed `-a` names an agent
other than the source's chosen agent, and `above-profile` otherwise, skipping unrunnable
inherited models or harnesses with a warning while forks pin their transcript's harness at
command-line rank); its route trace is diagnostic, not a retry queue. `source_launch_settings`
filters every inherited field (including `agent` via `agent_source`) through `field_provenance`,
where missing provenance means nothing was chosen explicitly; `--fork` additionally pins the
source's agent and model whatever chose them. Both primary and spawn surfaces resolve `--fork`
and `--from` through `inherit.py` (`resolve_fork_launch`, `resolve_from_launch`), and
`resolution.py` owns the `--from` task-dir rule beside the `--from` work rule. The network
default is resolved after final sandbox precedence, retaining denies; old durable snapshots may
use scalar policy.

`ops/default_agent.py` holds the order for a primary's default agent (a setting, else what
`mars list` reports as `primary`) for the launch, `config` and `init`. The launch passes it to the
policy as a callable: it is asked only when no typed flag and no source names an agent, and
after `try_mars_agent_inventory`, because that may run the sync that records Mars's answer. A
spawn's callable (`spawn_default_agent`) knows `MERIDIAN_AGENT` alone. That variable is a setting
on both surfaces, never a typed `-a`: a child inherits it from the session above it, so treating
it as typed would switch the agent of every fork a session makes. So the policy reads only the
command line for a typed agent, and `source_launch_settings` doesn't count an `agent_source` of
`env` as the source's own choice.

Identity is assigned before exec and validated after teardown, before attribution.
An initial owned observation conflicting with the assignment or fork source fails the
attempt; later IDs are diagnostic. Only a verified exit chat replaces the entry chat
for spawn references and resume hints.

## Plugin-held primaries

After routing, `launch_primary` refuses the options a plugin-hosted primary cannot
honour, requires a terminal, and enters `run_harness_process`, which creates and holds
the row with `runner_pid=None` and runs the TUI through `run_plugin_primary` instead of
a runner. A fresh interpreter in the shell's foreground job waits on a start pipe
before it execs the harness. Closing the pipe before release cancels startup; its read
end does not reach the harness. The harness gets the prepared directory, stdio and
`inherit_child_env`. The parent drains telemetry after the launch.

After release, the terminal, shell and remote bridge signal the job directly. The
launcher does not relay those signals when the terminal is still open: it cannot
distinguish an individual signal from the parent's copy of a group signal. To stop a
running TUI, target the job or the TUI, not just Meridian's PID. On Linux, a PTY close
sends HUP only to its session leader. If Meridian is that leader rather than a shell
or bridge, it forwards that one hangup to its unreaped TUI. The start helper installs a
parent-death SIGHUP so a hard crash still lets agy clean up. A fresh interpreter avoids
running Python in a fork of Meridian's threaded process. macOS has no equivalent
parent-death signal; there, if only Meridian is forcibly killed, the TUI can outlive it.

The launcher reads the plugin's candidate chats before reaping the child, since the
notice sweep can remove its process directory as soon as the PID/birth disappears.
The CLI uses a single candidate for the normal resume line and returns the harness's
status. Primary output is skipped if its original stdout terminal hung up. Startup and
row creation are shared with runner-owned primaries (`run_harness_process` with
`runner_pid=None`): `--work`, `--from`, `--task-dir`, prompt, lineage, and policy snapshot
are recorded once on the launcher-held row, and `_MERIDIAN_AGY_ADOPT` hands that spawn ID
with the launcher's PID and birth token (`<spawn_id>:<pid>:<birth>`) to the plugin so only
the `agy` process whose parent is that launcher binds its first conversation to the existing
row and serves its control socket, idle sidecar and child-result watcher. A nested `agy`
inherits the variable but its parent is the outer `agy`, so it gets its own row. The plugin
binds under the launcher's session generation and startup attempt, so the model selection the launcher recorded belongs to the
conversation. A conversation another chat already owns is not adopted: the plugin reopens
that chat's row as for plain `agy`, the launcher's unadopted row is removed on exit, and the
resume line names the reopened chat.

For plain `agy` (no launcher), the plugin creates and holds its own row, and its reopen calls
`resolve_continue_target` before `begin_continue`, just like a launcher, so a hand-started
`agy --conversation` cannot silently move a spawn.

## Pre-exec session

`launch/pre_exec_session.py:create_session_before_exec` is the one place a native session
is created before the harness execs. The runner decides the operation from `session_mode`
and passes the adapter one `PreExecSessionRequest`: a fresh primary launch is `create`, a
`FORK` is `fork` with its source ID, and a `RESUME` (including `--continue` and a reopened
hold) never calls the port. A spawn calls it only for a fork, because a spawn's connection
creates its own fresh session. The adapter's port returns the native ID, or `None` to
leave creation to the harness (every adapter but Codex fork). The request also holds the
prepared surface (projected content with the composed system instruction, model
selection, request with its MCP servers; `None` for a background worker's spawn fork,
which composes it after the fork), the execution cwd, and the base child environment
through `inherit_child_env`. That is not the bound launch environment: the port runs
before `bind_launch_context`, because binding needs the created ID.

The created ID travels as `RuntimeBindings.precreated` (`PrecreatedSession`: ID plus
operation) into `plan_native_identity`, so a created session plans as `create` and a
forked one as `fork`. Either launches by continuing the existing session
(`continue_fork` is false in the spec). None of these names is persisted.

Guarantees, which a new implementation keeps:

- The spawn row is written first. The ID is recorded on the row with one atomic
  `update_spawn` as soon as the session exists, so a launch killed before exec leaves a
  row that names it. Meridian does not hunt the session; startup recovery marks the spawn
  crashed as for any killed launch.
- A cancel already recorded for the launch (`cancel.json`) stops it before the port runs.
  For spawns, the row owner captures signals throughout preparation, including the port,
  and the runner checks both that signal and cancel intent at its pre-attempt gate before
  starting the harness. The cancelled row records 128+N.
  Primaries retain their own process-level signal handling.
- A failure propagates inside the launch's own try block and fails the launch, so the
  spawn finalizes as failed with the exception's message as its error. Nothing is
  retried, and the port cleans up its own partial writes (Codex removes an unregistered
  rollout).
- A SIGINT between create and exec is the launch's ordinary cancel path; the session
  stays in the native store, recorded on the row.

`HarnessPrelaunchState.route_payload` is where an adapter hands the primary's message
route in-memory facts (a per-launch secret). `prepare_prelaunch` owns it, not the port,
because the secret must also enter the child env in `env_overrides`, and prelaunch already
holds the created ID as `resolved_harness_session_id`. The route factory runs in a thread
of the launching process, so the payload never touches disk. Only the blackbox primary
path serves a route this way; a managed-attach primary binds its connection's route.

## Exact continue

Primary and spawn continue retain the spawn ID and replay the source task directory,
work attachment, session identity and policy snapshot, including an absent work
attachment. Both surfaces raise `RelocateStop` through
`relocate_gate.refuse_if_session_directory_gone` when the harness directory or recorded
checkout is gone (offering to relocate to the project root in an interactive terminal,
or failing with a working relocate command otherwise), rather than falling back to the
project root. Ambient caller work or task state must not fill an absent work attachment.
The launch lock covers ending the previous launch, checking the next launch, reopening
and execution. Dry-run does not write a new launch.

Mars revalidates the recorded model and pinned harness against current restrictions.
An explicit model override is allowed with a cache/cost warning; agent, skills,
execution policy, passthrough, environment, work and task-dir changes are rejected.
The snapshot supplies loaded skills and the available-skills listing; it is not
re-resolved against the filesystem. Selection records mean accepted selection, not
model execution; a recording failure must not replay the turn. An unsupported named
model resume fails before startup instead of silently using the harness default.

The system prompt is recomposed from the snapshot. Identical inputs within one
Meridian version yield identical bytes for prompt caching; a changed goal or surface
can change them. Foreground and background spawns share a preamble. Claude's
`--system-prompt-snapshot` defaults on: Claude records the first request's system
prompt and reuses it on resume until compaction, even if Meridian passes different
text. Profile or launch-config edits therefore cannot reach that conversation until
compaction.

Two cases are the exception, and pass `--system-prompt-snapshot off` (`_bind_claude_runtime`):

- **A fork.** `--fork-session` copies the source's record, so a fork left on the default runs its
  source's agent, and a forked primary is told its source's chat and links. A chat born from
  Claude's own `/fork` counts too.
- **A continue on another model whose `append_instructions` block differs.** The model change has
  lost the cache already. Models are compared by resolved ID, so an alias of the same model isn't
  a change, and with no per-model text on either side the record is still right.

Every later continue passes it too: `off` ignores the record without replacing it, and the next
launch without it goes back to the old prompt. `LaunchPolicySnapshot.ignore_recorded_prompt`
carries the fact; an older build drops it, and its continue reverts. `off` is
passed on every fork, not only when the text changed: Claude renders the same bytes from the same
text (checked on 2.1.358, across git changes, with and without an agent), so a fork that changes
nothing keeps its cache. Ordinary sessions stay on the default, so a Meridian or Claude upgrade
that rewords the prompt does not cost each of them its cache. Claude records a passed prompt from
2.1.265, or 2.1.268 in a session that fetches no feature flags; the option itself is older.

## Prompt and skills

Put `--from` prior output and reference files in the user turn, ahead of the current
request. Prior output can contain user-generated text and must not acquire the
system prompt's implicit authority. Keep spawn-specific IDs, launching chat and
session links there too: changing those bytes in the system prompt would invalidate
sibling prompt caches. A primary's own chat and links remain in its capability block
because continue replays no user turn. A primary goal is guidance, not a user turn:
otherwise a bare launch would submit it as the first message. A work item's goal is
looked up with `meridian standing` so the prompt cannot retain stale text or an ID; the
same command prints the caller's standing orders, which never enter a prompt either.
Primaries and spawns get one wording for that line, so sibling prompts keep one cache
prefix. A profile with `standing-context: false` gets no such line: the agent must judge
with only its brief, and that line is the one pointer to the goal and the orders. The
work and task links stay, since a link path carries no name or goal. A caller's
`--from` block still names the source's work item and goal; that is context the caller
chose to pass, not ambient.

A fresh primary launch adds the inbox line ("3 messages are waiting in this machine's
inbox") when messages wait for its project. It is a block of its own under `# Inbox`,
after the capabilities: as an unheaded last line of the spawn rules, a model with the
line in its prompt reported that nothing was waiting. A continue or fork leaves the block
out, so every continue recomposes the same bytes. The cost is one changed prompt between a fresh
launch that had the line and its first continue, on harnesses that don't replay a prompt
snapshot. Storing the line in the launch snapshot would avoid that, at the price of a new
field an older build reading the launch snapshot row would have to accept.

Mars supplies skill bodies through the launch bundle. Do not filter loaded skills by
`model-invocable`: the harness-native skill list may omit them, and composition is
their delivery channel. Loaded skill headers say they are already loaded so agents
do not look for them in that list. Bundle `tools.mcp` contains permission names,
not MCP server configuration. Named skill delivery points at the base skill file,
including when Mars selected a harness variant; inline delivery includes the selected
body. The snapshot preserves the delivery mode on continue.

Inherited skills come only from `--fork` / `--fork-fresh` when the agent that runs matches the
source's (carrying the source's full resolved skill list from its launch snapshot, never onto a
different or fallback agent); `--from` and `--fork-fresh` with a different `-a` do not carry
skills. `--fork` pins the source's agent identity whatever chose it, including no agent (so a
fork of an agentless session stays agentless even when there is a default agent). A
source's explicit `-a ""` (`agent_opt_out` with explicit `agent_source`) also carries on
`--fork-fresh` and same-project `--from` unless a typed `-a` overrides it, and is persisted on
the new session's `LaunchPolicySnapshot`. Typed `--skills` add on top of any inherited skills. An
explicit `--skills` on a plugin-held primary is an error; such a primary never gets inherited
skills because it refuses forks, so a plugin harness that learns to fork must drop or refuse
them.

The Meridian skills block is a trigger index, not loaded content. It omits a skill
already loaded with nonblank content so the trigger cannot point to a different copy.
The block appears in both primary and subagent modes; each listed skill must have
no mode or match the profile's declared mode (default `subagent`). The agent catalog is also looked
up live through `meridian spawn subagents`, so a long session can see newly installed
agents without embedding the catalog in every prompt.

The `# Available Skills` block lists names only, grouped by type. Every launched harness
already lists installed skills with their descriptions, so repeating them cost tokens for
nothing. Mars still sends `description` in `skills.available`; Meridian leaves it unread
(`bundle_adapter.py`). A skill both available and `model-invocable: false` stays in the
harness's list and loadable there: Mars keeps it so while a project or package agent lists it.

## Directories and references

A session's work and task paths are literal symlinks that follow work switches and
moves. The task path resolves from an execution pin, then its work item, then the
project root. Pin only a checkout the store cannot recompute: explicit task-dir, an
outside-project launch, or an inherited pin read from the launcher's spawn scope.
Do not inherit `MERIDIAN_TASK_DIR` itself: in a managed run it names the launcher's
link. A checkout derived from an item follows later work switches. Pass literal paths to the
Meridian MCP tool; it does not expand shell variables or follow a shell's working directory.

The harness still starts in the control root, where Mars output loads (#282). A spawn whose
checkout is elsewhere reads the control root through every relative path, so its
`# Meridian spawn` block says so beside the task link, the one place it is per-launch.
Showing the resolved directory instead would give it a second path to write, one that goes
stale on the next switch.

An item's task directory that is not a folder here (deleted, or recorded on another
machine; `work_store.task_dir_here`) resolves exactly as if none were set, plus the reader's
note, without changing stored work state; `cwd.py` looks items up through `_ItemTaskDirs` so
every resolution path carries the note, and callers must carry it into the request. `kb:` references
cannot escape the authority KB root.

Workspace projection grants access to relevant roots, including an external task
cwd, runtime, temporary and control socket directories. Claude reads roots from
`permissions.additionalDirectories` in the launch's `claude-settings.json`, Codex uses
`--add-dir`; OpenCode adds external-directory grants to its config. When projection
is inactive, an external task cwd yields a warning but the launch continues; the
harness may need separate access configuration. Do not use passthrough arguments as
a workspace projection channel.

## Environment and lifetime

`MERIDIAN_SECRET_*` values are stripped from every harness child, primaries included, so
in-session notification can't read them; ordinary inherited values can reach
transcripts. Each launch sets its own `_MERIDIAN_HARNESS` instead of inheriting an
ancestor's, so `spawn wait` uses the caller's yield interval, not its child's.


Ignoring direnv reverses its recorded diff before deriving overlays and propagates
the decision to descendants. The reversal can run a bounded subprocess during bind;
never expose its captured environment or stderr in errors or artifacts. It does not
stop tools from reloading `.env`.

The child PATH may be pinned to a shim for the launching Meridian build so hooks,
extensions and agents invoke the same build. The shim must not be placed in a
child-writable root: an agent could replace a command that later runs unsandboxed.
Bind plans the pin; materialization writes it. A dead interpreter fails rather than
falling back to another `meridian` on PATH and silently changing builds.

A session holds its entry chat lifetime lock until exit, even if `/clear` changes
its chat. Session teardown stops the session and reclaims session-owned scopes even
if stopping fails. Reclamation skips busy launch locks, then rechecks the row and
chat under the lock; a runner passes its own lock handle because acquiring the same
lock again would skip its own scopes. Do not add separate cleanup after the scope.

Use structlog in this layer: the spawn preparation diagnostic capture wraps stdlib
logging, while structlog follows a different output path.

## Execution

The spawn row owner holds one signal scope from before reservation through completion:
foreground execution, background submission until worker handoff, the background worker's
handoff adoption, or streaming serve.
The scope retains the first signal across synchronous preparation, the async runner and
session teardown. Runners subscribe for wakeups; lifecycle logging is queued on the event
loop, since writing from a signal handler can deadlock on a file lock it interrupted.
Worker-thread calls have no scope or receiver, so an MCP server's signals cannot cancel
its spawns. Inherited ignored signals stay ignored, including through finalization masks.

The startup watchdog bounds backend boot, connection and session handshake for
both streaming spawn surfaces. A harness turn executes once; a terminal error,
transport failure, timeout, guardrail or identity failure does not trigger launch-level
replay. Adapter readiness polling may retry an operation that is demonstrably
idempotent. Streaming budget checks consume normalized cumulative usage immediately
after event folding, before subscribers can backlog.

[Primary process contracts](../process/.context/CONTEXT.md) cover terminal ownership
and signals. [Harness context](../../harness/.context/CONTEXT.md) covers adapter
projection and prompt delivery.
