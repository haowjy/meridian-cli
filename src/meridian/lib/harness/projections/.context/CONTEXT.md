# Harness projection contracts

A permission compile maps the transport-neutral policy to a native value and an
enforcement report. Platform agent and task denies are ordinary deny rules whose native names
come from Mars, not a second table. A project-wide rule (`[settings.tools]`) is a rule with
`origin == "project"`: every compile spells it like any other rule, and a rule Mars attached a
`note` to is at best `partial`, the note appended to whatever the compile already said.
Every harness applies one precedence: of the rules that match a call, the strictest decides.
A compile never decides that itself: it asks the helpers in `lib/core/tools.py` (`unscoped_action`,
`could_refuse`, `callable_tools`, `removed_tools`), described in `lib/core/.context/permission-policy.md`. Coverage
is the rule's `covered_by`, not a missing `native`.
Meridian's command grants (`meridian spawn done` and the rest) are decided before any rule on
Pi, Codex and OpenCode; on Claude a deny or ask that matches one still wins, and the report
says so. Harness limitations can make a grant partial or unsupported.

## User settings

Every real launch of Claude or OpenCode V2 adds allows for `USER_WIDE_COMMANDS`
(`launch/permissions.py`: every command any launch may be granted) to the harness's user
settings, so a session Meridian didn't start runs them without asking. The adapter names the
file and entries (`user_settings`); `launch/context.py` warns at bind when the file can't take
them, and `materialize_launch_context` writes them through `lib/harness/user_settings.py`.
The splice appends what is missing and keeps every other byte (line endings, a BOM, comments),
since these are the person's own files; a file it can't parse is left alone. Nothing removes
the entries. A launch keeps its own per-launch grants as the floor, so it never depends on that
file; user settings matter for sessions Meridian didn't start. Claude merges user
`permissions.allow` and `sandbox.excludedCommands` into `--settings` (probed on 2.1.332), so
the user entries also reach Meridian's launches: a launch whose profile was not given
`meridian spawn` gets past Claude's check, so the CLI refuses it and every other command the
launch rules grant only to a session that may spawn (`needs_spawn_capability` in
`launch/permissions.py`, from the boundary record's `spawn`). OpenCode's entries are skipped where the person's list
already has a rule for the same resource, so their rule stands; its launch's own grants come
after a profile's denies in the reserved agent. `OPENCODE_CONFIG` names a file read in
addition to the user config, so it is not edited. Pi has no permission file and asks
for nothing, so it gets none; its extension still grants the commands where a profile
restricts the shell.

| Report status | Meaning |
|---|---|
| `native` | Enforced as stated |
| `partial` | Only part of the rule reaches the harness; the note says which part |
| `unsupported` | No part reaches the harness |
| `platform` | A Meridian platform rule decided it |

Report what was actually emitted. The effective policy used by the child-spawn guardrail
uses the same Claude and Codex network projection functions as native emission; user and project config may widen actual
access and is warned about separately. OpenCode and Pi have no effective-policy port and
are treated as unrestricted. Shell network policy is separate from built-in web tools.

## Claude

Claude evaluates deny, then ask, then allow, which is Meridian's precedence, so rules go
out as written. The one exception: a plain `Bash` deny or ask would also block Meridian's
completion grants, so under `approval: default` and `confirm` it becomes a gate: the compile
drops the rule, sets a mode in which unmatched calls need approval, and emits no allow for
the gated tool except the grants. Under `auto`, `never` and `yolo` the rule stays and
blocks the grants (reported partial). Headless spawns refuse calls requiring approval.
`auto` cannot serve as the gate because its classifier approves unmatched calls;
`acceptEdits` can also run file commands, so the gate needs `manual`. `dontAsk` is
reserved for a whole policy allowlist because it refuses every other tool. Ask rules hold
even in bypass mode; plain deny and ask also hold under `auto` on Claude Haiku 5.5. An
unscoped `'*': ask` under `approval: auto` runs as `acceptEdits`, so edits do not ask.

Passthrough permission modes can override the profile and are reported. Claude merges
user, project and local settings; their allows are reported when a gate or allowlist is
present. `autoAllowBashIfSandboxed` must be explicitly false for gates, allowlists and
ask: otherwise sandbox auto-approval can bypass them.

`OUTSIDE_SANDBOX_COMMANDS` in `core/permission_policy.py` is the single list of
escaping grants: spawn, message, inbox, notify and the named work-store mutations.
Launch policy selects grants by spawn capability; work lifecycle and notify are
available to every launch. Claude excludes each selected command with a trailing
` *`; user settings exclude the full list for every session. That space keeps
`meridian work startx` from matching `meridian work start *`. No `meridian work *`
exclusion is emitted. Matching standalone commands run outside the sandbox;
compound commands stay inside, and spawn refuses a different PID namespace when
procfs is readable. Root launches and Mars sync/check are not escaping grants.

Claude's finite network rules (an explicit allowlist, rather than unrestricted
network access) use domain allow and deny lists. Local binding and Unix
sockets are explicitly disabled unless localhost is allowed, so wider user settings do
not survive. Enabling either is partial because the switches are coarse; Linux host
localhost also requires the sandbox proxy. Spawn's sandbox escape has host network access
and remains visible in the report.

## Codex

Unscoped web and image rules use process switches; the strictest unscoped rule that
concerns a switch decides it (`web: deny` beside `web_search: allow` turns search off). Shell rules (every `bash` deny or ask,
and scoped rules beside them) use a Meridian `PreToolUse` hook, not `shell_tool=false`, which
would also disable Meridian's own commands; a `bash` allow needs nothing. Scoped ask and
other scoped capabilities have no carrier.
The hook cannot ask, so unscoped ask becomes deny. Codex silently skips untrusted hooks
and fails open on hook failures: the launcher verifies the enabled, trusted hook and its
hash through `hooks/list` before starting the thread, and the hook converts execution
failures to denial. No shared Codex config file is written for the hook.

The hook is the tool-policy evaluator (`tool_policy_runtime/evaluate.py`), the same one
Pi's permission extension asks per call; its decision table is
`tests/fixtures/tool_policy_cases.json`. It is an
accident guard, not a sandbox: wrappers, substitutions, scripts, interpreters and
`apply_patch` or MCP calls can bypass it. `bash_fail_closed` adds a simple-command check;
do not add a shell parser to close individual gaps. Hook enforcement is reported partial.

Codex native config passes through as process overrides except keys Meridian owns, such
as model, sandbox and approval. The removed `sandbox_workspace_write.network_access`
key is rejected on fresh launches and ignored in replayed snapshots so their stored
network policy remains authoritative.

Codex network restrictions apply only under `workspace-write`; proxy-based restrictions
are partial because local services remain reachable. `read-only` stays offline. Unset
network denies access in constrained Claude and Codex sandboxes. Pi and OpenCode
report restrictions unenforced. Every Codex launch, whatever its policy, writes the
Meridian-owned user rules files (`RULES_FILES`), derived from `OUTSIDE_SANDBOX_COMMANDS`.
The original `meridian.rules` (`meridian spawn`, including `spawn done` and `rearm`),
`meridian-message.rules` and `meridian-inbox.rules` stay byte-identical. Each later
command gets its own `meridian-<command>.rules` file. A released file's bytes never
change. Codex matches token prefixes, so `work startx` cannot match `work start`. Codex
has no per-launch rule, so each file reaches every session using that Codex home whichever
launch wrote it; choosing per launch would narrow nothing. A write failure is reported
without blocking launch, and Meridian removes no rules file, including the
`meridian-spawn-done.rules` and `meridian-spawn-rearm.rules` that 0.29.3 wrote. The runner
declares completion signals only when `meridian.rules` is in place. What bounds the grant is
the CLI: the caller boundary (spawn capability and the floor) and the caller scope of
`done` and `rearm`, not the sandbox.

That is why a Codex spawn with no sandbox set has a floor. Codex then picks the sandbox
from its `config.toml` and the project's trust, which Meridian doesn't read, so
`effective_codex_policy` gives two bounds: `widest` counts the launch as `default` (weaker
than every floor) when it is a child; `floor` is `read-only` and offline, the narrowest
Codex may pick. A spawn records `floor`, which is fail-safe, and every shipped profile sets
a sandbox anyway. A primary records `widest`, so one with no sandbox set has no floor: it is
the person's session, and a plain `codex` can already spawn through `meridian.rules`. The
choice is made once, in `launch/context.py`, for every harness. Reading Codex's own inputs
instead would mean following its config layering, profiles and worktree trust across
releases, and a misread would widen one side.

## OpenCode

OpenCode applies the last matching rule. Meridian orders the list: the wildcard default,
then every allow, ask and deny (platform denies included), then Meridian's command grants,
so the strictest rule wins and a grant is final. A repeated key keeps its strictest effect,
because V1 renders a map. With headless `approval: default` and no wildcard rule, Meridian
emits `*: allow` only when the profile names no OpenCode tool; otherwise native defaults
and user config remain in charge.

## Effort

Claude cannot turn thinking off on current models: even `MAX_THINKING_TOKENS=0` was
observed to think. Pi maps `none` to `off` and clamps effort to the model. OpenCode V1
uses variants; V2 has no working effort channel.
