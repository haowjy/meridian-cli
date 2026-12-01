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

- **Claude.** The per-launch `sandbox.excludedCommands` excludes each granted command with a
  trailing ` *`; the user settings exclude the whole list for every session. The space separates
  the subcommand from its arguments: `work startx` does not match `work start *`. In a sandbox
  Meridian enables, `allowUnsandboxedCommands: false` keeps other calls inside. With a
  user-enabled sandbox Claude defaults that setting to true, so allowed calls may be retried
  outside it.
- **Codex.** One user rules file per command under `$CODEX_HOME/rules/`. `prefix_rule` matches
  argv tokens, not character prefixes: `work startx` does not match `["meridian", "work",
  "start"]`. No broad `meridian work` grant is made. The first three files remain
  `meridian.rules`, `meridian-message.rules` and `meridian-inbox.rules`; each later grant has a
  new `meridian-<command>.rules` file. Released files' bytes never change and files are never
  removed, so old and new builds can share a home. These rules reach every session that uses
  that home.
- **agy.** The MCP tool matches resolved catalog command paths on token boundaries and also
  permits catalog read-only commands and help. Matching calls run wholly outside the sandbox,
  with host filesystem and network access.

The CLI still checks spawn capability and the caller's floor; completion takes only the caller's
own spawns. An escaping command has to run on its own, not behind `cd`, pipes or an environment
assignment.

## Spawn capability in the command

Grants in a harness's user settings reach every session of that harness, so the command decides.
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
callers can modify. Codex's rule is user-wide, so a Codex session Meridian did not launch has no
floor even though the rule may let its standalone `meridian spawn ...` command escape. Real
confinement work is tracked in issue #747.

## Compound shell calls

Meridian records the harness launcher's sandbox identity: its PID namespace on Linux, whether
Seatbelt confines it on macOS. A child launch attempted from a different identity stops with an
error rather than starting a child that dies with the sandboxed shell. The check is skipped where
neither can be read.
