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

## `OUTSIDE_SANDBOX_COMMANDS`

One list, `OUTSIDE_SANDBOX_COMMANDS`, supplies every harness's grants: `meridian spawn`,
`message`, `inbox`, `notify`, and `meridian work start`, `switch`, `done`, `rename`, `task-dir`,
`update`, `delete`, `reopen`, `clear` and `path`. Root harness launches and `mars sync`/`check`
are not on it. Work lifecycle commands change Meridian's work store, not project files;
notification hooks, like other command hooks, load only from user config. A project can still
redirect the work store outside Meridian's state directory (known gap, issue #1168).

Claude and Codex register the shared stdio server per launch; agy gets it from Mars.
The server uses the CLI dispatch grammar, also allows help and reads, and runs calls
outside shell confinement. Claude keeps per-command Bash allows for reads, waits and
completion signals, so waits can run in the background. Codex uses the tool for those
too because a read-only shell cannot write wait observations or completion signals.
The CLI still checks spawn capability and the caller's floor.

## Spawn capability in the command

The MCP tool and a harness's command grants are not tied to an individual profile, so the command decides.
A Meridian-launched session whose record says it may not spawn is refused `meridian spawn`
(create, `--continue`, `--fork`, `--dry-run`), `spawn cancel`, `spawn cancel-all`,
`spawn message`, `work path` and, unless it is a primary, `message` and `inbox`. The profile
decides, for a primary too; a primary started with no profile is the person's own session and
may. `spawn done`, `rearm` and the read commands are not checked, nor are `spawn collect` and
`spawn ack`, which act only on the caller's own children (Claude's spawn-watch hook runs them in
every interactive session). A session with no record is not refused.

Records written by older builds: one without `primary` is refused only where it has a floor and
`spawn: false`, and then only for `spawn` and `work path`; it keeps `message` and `inbox`, since
older builds did not record whether it was a primary. Older builds refused only spawn creation,
and their launch rules also withheld `work path`. A record without `spawn` is not refused at all.

A non-empty `subagents:` list supplies spawn capability but does not restrict which agent name
the caller selects. Declared-child enforcement is tracked in issue #742.

## Child-spawn guardrail

Every Meridian-launched harness receives its resolved sandbox, spawn capability and
Meridian-projected network in a launcher-owned boundary record. Only `read-only` and
`workspace-write` callers have a floor, and both sides are compared by what their harness
enforces.

- A Codex spawn with `sandbox` unset has a `read-only`, offline floor, the narrowest Codex may
  choose, which is fail-safe (every shipped profile sets a sandbox). A primary with `sandbox`
  unset has none, because it is the person's session.
- As a child, a Codex launch with `sandbox` unset counts as weaker than every floor, since Codex
  may choose up to full access.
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
