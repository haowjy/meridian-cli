# Permissions, platform grants and the launch bundle

How the launch layer turns a profile's `tools`, `sandbox`, `network` and `approval` into what a
harness enforces, and what Meridian adds on top. The user-facing summary is
[Agent profile fields and permissions](../../../../../docs/reference/agent-profile.md#platform-rules).

## Package skills come from the launch bundle

Package skill content comes from Mars's launch-bundle JSON, not from Meridian reading
`.mars/skills/` on disk. Mars owns the `.mars/` schema, skill variant selection and compilation:

```
Mars launch-bundle -> skills.loaded[{name, skill_type, source_path, body}]
                   -> skills.available[{name, skill_type, source_path}]
                   -> skills.missing[name]
```

Meridian receives resolved content and renders the type-group headers (`## Principle`,
`## Guardrail`, ...) for loaded skills, lists available skills by name grouped by
`metadata.type` with a load nudge, and turns an unknown skill name into a warning, not a failed
launch. Variant selection happens inside Mars: `variants/<harness>/SKILL.md` replaces the base
body for that harness and the base frontmatter still supplies metadata. Model-level variants
(`variants/<harness>/<model>/`) are not supported.

Mars supplies each harness's native agent and task tool names in the bundle; Meridian keeps no
second name table. A launch snapshot written before that metadata existed takes the names from a
fresh bundle for the same harness when it replays. Only if Mars cannot build one are the platform
denies reported as unsupported.

OpenCode receives every Meridian-owned launch setting in `OPENCODE_CONFIG_CONTENT`, including
the reserved config agent. Meridian does not set `OPENCODE_PERMISSION`.

## Command routing and spawn capability

`cli/startup/catalog.py` gives each command an agent route and tier. Reads get the
shell route by default. Shell-routed commands also run through the MCP tool unless they
require a live terminal, such as `telemetry tail`. Waits and report reads that record
an observation are shell-routed, but still count as effects for lost machine answers.
A read parent with write subcommands gets an exact shell grant, not a prefix grant.
The Mars passthrough admits only the named tool-routed subcommands; unknown or
mutating Mars commands remain outside the tool. The doctor grant excludes
`--prune`, `--kill-orphans` and `--global` using the CLI's parsed options
(`tool_excluded_options`), and the `session browse` grant requires `--plain`
(`tool_required_options`): the picker resumes or forks, the plain form only prints. A
command whose read and write forms differ by subcommand instead gets one descriptor per
subcommand, as `session index status` and `rebuild` do.

Claude keeps Bash allows for the shell route so it can wait in the background.
Codex and agy use the tool for waits and completion signals because their shell cannot
write the runtime state those calls need. Their permission reports list tool admission,
not shell grants. Pi and OpenCode run both routes in the shell.
Each harness declares its tool name, shell wait support and shell environment in
`RunPromptPolicy`; guidance uses those facts and the catalog.

A tier grants a command to every launch, primaries and spawners, or spawners only.
The MCP tool does not decide who a caller is. When the CLI resolves the invocation,
it checks the same descriptor's tier against the launch's recorded spawn capability.
The child launch boundary refuses real launches by non-spawners, even though the
catalog grants the `spawn` route to everyone so they can request a preview.
Messaging, inbox list/read/offer, work-path preparation, cancellation, and spawn
dry runs do not require spawn capability. Inbox take/release still use the primary
or spawner tier. Own-child collection and acknowledgment are not gated by spawn
capability. An older record without `primary` keeps the primary tier; an older record without
known spawn capability is not refused.

`prepare_launch_surface` calls `resolve_spawn_access` after profile opt-out. It uses the
profile's mode if set, else primary for a root launch and subagent for a child. It uses
the explicit spawn override if set, else grants spawning to effective primaries and
launches with a non-empty `subagents` list. Mars computes that list (the profile's, edited by the
user's `[agents.NAME] subagents`, plus subagents declared by loaded skills) and sends it in the
launch bundle; nothing here reads it from the profile file, which doesn't have the user's edits.
An explicit `capabilities.spawn: false` on the profile always wins over skill-declared subagents.
The result carries the mode and the offer:
no offer if denied, `declared` if the list names any (the prompt sends the agent to
`meridian spawn subagents`), else `builtin` when `spawn.builtin_agents` is on (the prompt names
Meridian's built-ins) or `all` when it is off (the prompt sends the agent to
`meridian spawn subagents --all`, since a bare one would list nothing).
Guidance, shell grants and the caller boundary use that result. A root still gets
lead-only skills even if its profile sets `mode: subagent`.

The launch snapshot stores the list both with the profile (`recorded_agent_profile`) and in
`snapshot.subagents` (so profile-less `--skills` launches retain skill-declared subagents).
`--continue` replays both, so a session keeps the capability it started with, and its prompt stays
the same bytes. `meridian spawn subagents` offers the caller its recorded list (falling back to
`snapshot.subagents` when no profile was recorded), and takes only the agents' details from the
current catalog. A fork or `--from` builds a new bundle and gets the current list. For skills, the
snapshot records both the expanded `skills` and the caller's unexpanded `requested_skills`
(including carried skills on a fork); `--fork` forwards `requested_skills` (falling back to
`skills` for older snapshots) so it re-expands against the current skill graph instead of pinning
dropped transitive companions. A session that recorded no profile (an agy conversation an older build
adopted), or no policy at all, keeps its recorded agent's name and gets Mars's current profile: at
its next continue or adoption, which records it, and in `spawn subagents` until then.

A session that runs as a named agent whose profile is neither recorded nor resolved may not spawn:
its limits are unknown. `resolve_spawn_access` takes the name beside the profile to tell it from a
session with no agent. A fresh launch never gets there: an agent that was asked for and is missing
fails the launch, and a missing configured or `--from` agent is dropped with a warning, name and
all.

A `subagents:` list limits recommendations, not which name the caller can select (issue #742).
Spawn-capable sessions without a list get recommendations from `DEFAULT_BUILTIN_SUBAGENTS`,
filtered through the same Mars catalog as declared names.

The shared agy MCP server and agy's guidance use the same resolver, with the profile from
`harness/agy/profile.py`. An existing conversation's recorded agent decides, or its having none,
never the process that reopens it.
It carries only the spawn denial into that conversation's calls, not a sandbox floor.

## Child-spawn guardrail

Every Meridian-launched harness receives its resolved sandbox, spawn capability and
Meridian-projected network in a launcher-owned boundary record. Only `read-only` and
`workspace-write` callers have a floor, and both sides are compared by what their harness
enforces.

- A Codex spawn with `sandbox` unset has a `read-only`, offline floor, the narrowest Codex may
  choose, which is fail-safe (every shipped profile sets a sandbox). A primary with `sandbox`
  unset has none, because it is the person's session.
- Fresh children inherit unset sandbox and network settings from the caller's recorded
  floor before harness projection. They do not replace explicit settings or replayed
  snapshot policy. Codex's `default` sandbox can still choose up to full access and is weaker
  than either constrained floor.
- OpenCode and Pi enforce neither sandbox nor network, so they count as `danger-full-access` and
  online. A caller that counts as `danger-full-access` has no floor.
- `spawn`, `spawn --continue` and `spawn --fork` (including `--dry-run`) refuse a child whose
  resolved sandbox is weaker, or whose projected network the caller's does not contain. An
  offline child is contained by every caller; otherwise child allows must stay within caller
  allows and child denies must preserve caller denies. Each harness owns that pure projection,
  which also drives its `network:` report line. User harness config can widen actual access and
  is reported as a warning; it does not alter the floor.
- A missing network key in the record creates no floor, for compatibility with an older running
  caller.
- `danger-full-access` callers, `default` callers other than a Codex spawn, top-level commands
  and shells Meridian did not launch have no floor. Read commands, `spawn done` and
  `spawn rearm` do not consult it.
- A child emits its own resolved floor to its descendants.

The floor guards against CLI escalation, not against an agent that writes files. On Claude a
sandbox alone does not confine an adversarial agent. On Codex a sandbox plus spawn capability
does not either: the escaped process reads runtime requests, session state, project hooks,
workspace and context configuration, shell startup files and executables that some sandboxed
callers can modify. A hand-started session has no floor even if the user registered the MCP
tool or kept a legacy shell grant. Real
confinement work is tracked in issue #747.

## Spawns attempted from sandboxed Bash

Meridian records the harness launcher's sandbox identity: its PID namespace on Linux, whether
Seatbelt confines it on macOS. A child launch attempted from a different identity stops with an
error rather than starting a child that dies with the sandboxed shell. The check is skipped where
neither can be read.
