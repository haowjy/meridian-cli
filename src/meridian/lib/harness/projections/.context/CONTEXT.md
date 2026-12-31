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
Pi and OpenCode decide Meridian shell grants before any rule; on Claude a matching deny
or ask still wins. Claude's shell grants cover reads, waits and completion signals only.
Claude and Codex run other Meridian commands through the MCP tool. A shell rule does not
apply to a tool call; the CLI still enforces spawn capability and the child policy floor.

## User settings

Claude appends the MCP tool allow and per-command shell allows to `settings.json`.
Standalone help grants are launch-local; a command prefix already covers its own help.
OpenCode V2 adds allows for the catalog-derived shell grants (`launch/permissions.py`), except where
the person's list already has a rule for the same resource. `OPENCODE_CONFIG` names
a file read in addition to the user config, so it is not edited. Pi has no permission file.

agy adds the watcher and `mcp(meridian/meridian)` grants to `settings.json` and the user-wide
MCP server to `mcp_config.json`, and a launch with denied commands the tool-rule hook to
`hooks.json` (`agy/user_settings.py`). Unlike Claude
and OpenCode's grants, agy needs these files at process start. The project hook also adds
the entries for hand-started sessions, where they apply at the next start.

The adapter names the files and entries. Bind warns about each file that can't take an
entry. Real launches (including plugin-held primaries, which have no runner) use
`lib/harness/user_settings.py` to add missing list items and object keys without changing
other bytes. The writer follows symlinks, leaves conflicts alone, and tries each file
independently. Explicit statusline setup uses the same settings-file lock but may replace
`statusLine`: it saves the prior JSON value before touching the file and restores the value
on uninstall only if Meridian's command is still installed. The backup is keyed by the
resolved settings path, so separate config directories don't share a backup. Meridian
writers cannot coordinate with harnesses that do not share the lock.
Meridian never cleans up older grants or writes `~/.claude.json` or
`$CODEX_HOME/config.toml`: `meridian doctor` prints one-time setup instructions for
hand-started sessions.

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

Claude checks its rules after every `PreToolUse` hook, so a person's hook that rewrites a command
decides what they see. The scoped Bash denies and asks therefore also go into a hook of ours in the
same `--settings` file, which Claude runs beside the person's with the original command; the
strictest answer wins. It is built from the emitted rule names, so the two can't disagree. Claude skips
it under `disableAllHooks` or `--bare`, which skip the person's rewriting hook as well.

Claude before 2.1.352 ignores an MCP parameter rule (`mcp__github__create_issue(repo:acme*)`) in
`--settings` without a word, so the report depends on the version: too old is `unsupported`, unknown is
`partial`. `bind_claude_spec` reads it once per launch, in the child's directory, because a version
manager's shim picks the version by directory. The rule is sent either way and the launch goes on. It
is not widened to the whole tool on an old Claude: that would take away calls the author allowed.

Passthrough permission modes can override the profile and are reported. Claude merges
user, project and local settings; their allows are reported when a gate or allowlist is
present. `autoAllowBashIfSandboxed` must be explicitly false for gates, allowlists and
ask: otherwise sandbox auto-approval can bypass them.

Each launch uses inline `--mcp-config` to start Meridian's stdio server with the
current interpreter, sets `alwaysLoad: true`, and allows `mcp__meridian__meridian`
in `--settings`. Do not put the server in `--settings`: Claude ignores it there.
Claude's sandbox and network projections apply to Bash, not to the MCP process.
A spawn attempted in a different PID namespace refuses before creating state.

Claude's finite network rules (an explicit allowlist, rather than unrestricted
network access) use domain allow and deny lists. Local binding and Unix
sockets are explicitly disabled unless localhost is allowed, so wider user settings do
not survive. Enabling either is partial because the switches are coarse; Linux host
localhost also requires the sandbox proxy.

## Codex

Unscoped web and image rules use process switches; the strictest unscoped rule that
concerns a switch decides it (`web: deny` beside `web_search: allow` turns search off). Shell rules (every `bash` deny or ask,
and scoped rules beside them) use a Meridian `PreToolUse` hook; the shell stays on for
file reads. A `bash` allow needs nothing. Scoped ask and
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

Codex network restrictions are for shell calls. Proxy-based restrictions are partial
because local services remain reachable. `read-only` stays offline. The MCP server
runs outside the shell sandbox and uses the same caller boundary as Claude.

All Codex launch surfaces pass one `-c mcp_servers.meridian=…` override. Bind captures
the final child environment's variable names (not values), because Codex drops all
but a small default set unless named in `env_vars`. Projection refuses an unbound
spec or one missing the caller boundary variable, rather than launching an
unattributed MCP server. Bare `harness-mcp stdio` uses Codex's 300-second default;
the Claude registration names its client so the server uses Claude's timeout
environment instead. A tool wait checkpoints before that client's deadline.
`tools.meridian.approval_mode="approve"` is required even under
`approval_policy="never"`: otherwise Codex refuses this unannotated tool.
The server is enabled per launch even if the user disabled their separate copy.

A Codex spawn with no sandbox set still has a floor. Codex then picks the sandbox
from its `config.toml` and the project's trust, which Meridian doesn't read, so
`effective_codex_policy` gives two bounds: `widest` counts the launch as `default` (weaker
than every floor) when it is a child; `floor` is `read-only` and offline, the narrowest
Codex may pick. A spawn records `floor`, which is fail-safe, and every shipped profile sets
a sandbox anyway. A primary records `widest`, so one with no sandbox set has no floor: it is
the person's session, and a hand-started `codex` can spawn if the user registered the tool. The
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
