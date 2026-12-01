# Troubleshooting

For 0.7 upgrade and unbound-chat repair steps, see
[Upgrading to 0.7](upgrading.md).

## Spawns waste tokens on cache misses

If long-running spawns feel expensive or slow to resume, the harness prompt cache may be going cold while Meridian waits.

**A common cause:** Meridian's default `spawn wait` yield interval is 50 minutes. If
the waiting agent's prompt-cache TTL is shorter than that, its next turn may
reprocess the full context. Confirm misses from the cache-read and
cache-creation token counts in `meridian spawn show --verbose` before acting; a
high creation count beside a low read count means the cache was rebuilt. The wait
checkpoint and a child's completion deadline are operational bounds, not promises
about provider cache retention.
A wait yield returns control to the waiting agent even if its children are still running.

| Harness   | Cache TTL | Fix |
|-----------|-----------|-----|
| Claude Code primary session | 1 hour within subscription usage; otherwise 5 minutes by default | Extend to 1 hour via `~/.claude/settings.json` (see [Getting Started](getting-started.md)) |
| Meridian-spawned Claude agent, `mode: subagent` or no profile | 5 minutes at launch, including continued spawns, unless Claude's `settings.json` `env` block sets a TTL | Lower the wait yield below five minutes; inherited `1h` and Meridian `--env` values are overridden (see [scope](harness-integration.md#claude-prompt-caching)). If `settings.json` forces a TTL, remove or raise that entry |
| Meridian-spawned Claude agent, `mode: primary` | Child environment or Claude's default (1h in subscription usage, otherwise 5m) | Confirm with `meridian mars agents show <agent>` (look for `mode: primary`); if the TTL is too short, set `CLAUDE_CODE_PROMPT_CACHE_TTL=1h` in Meridian's `[env]` config or `--env` (see [scope](harness-integration.md#claude-prompt-caching)) |
| Codex CLI, signed in | Retained across old-conversation resumes without a cache penalty | No cache-specific wait-yield change needed |
| Codex/API-key usage | Depends on the API model and request | Use the API's prompt-cache settings; Meridian does not select them |
| OpenCode | Harness-dependent | Check OpenCode docs for cache behavior |

If a Claude spawn still writes a one-hour cache, check Claude's `settings.json`
`env` block for `CLAUDE_CODE_PROMPT_CACHE_TTL=1h`. Claude applies that after
Meridian's launch environment; remove the entry to use the five-minute policy for
subagent-mode spawns.

**Quick workarounds:**

```bash
# Lower yield for a single wait
meridian spawn wait --yield-after-secs 240

# Global override
export MERIDIAN_DEFAULT_WAIT_YIELD_SECONDS=240
```

## `meridian` not found

Run `uv tool update-shell` and restart your shell. If using a virtual environment, activate it first.

## `which meridian` inside a harness shows `~/.meridian/bin/<hash>/meridian`

When `meridian` on the PATH a harness would inherit is not the build that launched it
(an older install first on PATH, or a pip `--user`, pyenv or wrapper layout), the launch
puts a one-line shim for the launching build at the front of the harness's PATH. Hooks,
extensions and the agent's shell then call that build. The shim runs `python -m meridian`
from the build that launched the session; for a wrapper layout it runs the same build.
Nothing is written when PATH already resolves to the launching build's own console script.
If the build is deleted while a session runs, `meridian` in that session exits 127 naming
the missing interpreter; relaunch. Login shells (Codex runs `bash -lc`) rebuild PATH from the
profile and may drop the shim. A `MERIDIAN_HOME` inside `/tmp`, the project directory or a
sandbox-writable root is refused with a warning, because sandboxes can write there. Primary
and foreground `spawn` launches show the warning; `--bg` spawns do not.

## Harness not found

`meridian machine status` shows which harnesses are on `$PATH`; `meridian doctor` does not check them.

Install the missing harness:
- Claude Code: [docs.anthropic.com](https://docs.anthropic.com/en/docs/claude-code)
- Codex CLI: [github.com/openai/codex](https://github.com/openai/codex)
- OpenCode: [opencode.ai](https://opencode.ai)

Then confirm with `meridian machine status`.

## Model routes to wrong harness

Harness routing is determined by model aliases, effective config, and runtime
harness evidence. Check what resolves:

```bash
meridian mars models resolve MODEL --json # inspect model/harness resolution
meridian mars models list --live          # inspect current harness-model eligibility
meridian config show                      # see harness defaults and overrides
```

To force a specific harness for a spawn, use `--harness`:

```bash
meridian spawn -m MODEL --harness claude -p "task"
```

`[harness.claude] model = "..."` in `meridian.toml` sets the default **model** for the Claude harness; it does not route a model family to a harness.

## `meridian codex` feels slow at startup

Fresh managed Codex startup is slower than a black-box TUI launch because Meridian must start Codex `app-server`, connect the managed observer, create the thread, materialize the first rollout, and only then attach the real Codex TUI.

This is expected for the managed path. Meridian now shows compact startup telemetry so the delay is visible instead of looking hung.

See [codex-tui-passthrough.md](codex-tui-passthrough.md) for the startup phases and bootstrap rationale.

## Codex or OpenCode terminal is garbled after `kill -9`

Codex and OpenCode managed primaries own the real terminal directly. A
`kill -9` prevents the TUI from restoring its terminal modes, so stale screen
content, a hidden cursor, or mouse handling may remain after the shell returns.
Restore the terminal with:

```bash
reset
```

Normal exit does not need this. `Ctrl+Z` stops Meridian and the TUI together;
use the invoking shell's `fg` command to resume both.

## Codex managed attach fails instead of falling back

Codex primary is intentionally managed-only. Meridian does not silently fall back to black-box Codex for `meridian codex`, because hidden instruction routing and managed session tracking are the point of that command.

If managed startup fails:

```bash
meridian spawn show ID
meridian session log ID
```

Also inspect the spawn's `stderr.log` artifact if needed. Common failure surfaces are:

- Codex `app-server` startup failure
- observer connection failure
- bootstrap turn failure before TUI attach
- local TUI attach failure after the managed thread is ready

## Spawn disconnected from earlier work

Primary session resume/fork:
```bash
meridian --continue REF
meridian --fork [REF]
meridian --fork-fresh [REF]
```

Child spawn resume/fork/context attach:
```bash
meridian spawn --continue ID -p "continue from where you left off"
meridian spawn --fork [REF] -p "start a new branch of this spawn/chat context"
meridian spawn --fork-fresh [REF] -p "branch and switch agent/model/skills"
meridian spawn --from REF -p "next task"
```

Use spawn refs such as `p123` or chat/session refs such as `c123`.

Primary `--continue REF` / `--fork [REF]` / `--fork-fresh [REF]` and spawn fork modes also accept a raw harness session id, for example:
```bash
meridian --continue 01JABCDEF1234567890
```

When a primary session ends, the quit message shows the chat ID (e.g. `c123`) as the preferred `--continue` reference. Chat IDs are stable and human-friendly; UUIDs still work but are not the default suggestion.

`--continue` resumes the same session. `--fork` starts a new session seeded from prior context while preserving source agent/model/skills. `--fork-fresh` starts a new fork and allows agent/model/skills overrides. `--from [REF]` starts an independent session with prior context as reference material (no transcript lineage). Bare `--from` defaults to `$MERIDIAN_SPAWN_ID`.

Inside a Meridian-managed session, `--fork`, `--fork-fresh`, and `--from` default `REF` to `$MERIDIAN_SPAWN_ID`, so bare forms work for "branch/seed from this session."

If you try `--fork` with `-m`, `-a`, or `--skills`, Meridian rejects it with:

```text
--fork preserves launch identity. Use --fork-fresh to change agent, model, or skills.
```

Use `--fork-fresh` for identity changes. Note this may reduce prompt-cache locality because the profile/system prompt can change.

To find which spawns belong to a work item:
```bash
meridian work                      # dashboard with attached spawns
meridian spawn report search "keyword"   # search across all spawn reports
```

## `--continue` refuses: the chat is held

```text
Pre-launch setup failed. error='Chat c123 is held by pid 4242; continue after it exits, or --fork c123'
Pre-launch setup failed. error='p45 moved to c130 but still holds c123 until it exits; continue after it exits, or --fork c123'
```

A run that started in chat `c123` keeps that chat's lock until its process exits, even
after `/clear` moves the conversation into a new chat (`c130`). `--continue` waits about
two seconds, then refuses and names the holder (the pid is omitted when the holder
has already died). Either wait for the process to exit and run `--continue` again, or
start a branch from the chat with `meridian --fork c123`.

A ref that names nothing fails with a not-found error (`Chat 'c99999' not found`)
rather than resuming. Chat refs are `c<digits>`; any other value is treated as a native
session ID. `@latest`, `@last-failed` and `@last-completed` also work with `--continue`.

## A moved project directory or Claude store

After `mv ~/repos/tether ~/repos/muxen`, `meridian --continue c419` from `muxen` used to
end with `native_binding_conflict` and `Session resume failed`: Claude's transcripts live
in a folder named after the project path, and Meridian refuses to continue a chat in a
different store. Now `--continue` stops before launch, names the old and new paths, and
prints the fix; on a terminal it asks whether to relocate this chat, every chat under the
old path (offered only when the old path no longer exists), or neither. With `--dry-run`,
`--no-input` or no terminal it prints the refusal and the command instead of asking.
Pi and OpenCode also offer "Launch anyway" in that first prompt, and again after a
relocate whose harness part was refused: their own TUI asks for the directory.

```bash
meridian session relocate --from ~/repos/tether --to ~/repos/muxen   # every chat under the old path
meridian session relocate c419                                        # one chat (also works while the old path exists)
meridian session relocate c419 --dry-run                              # print the plan, change nothing
```

Relocate rewrites Meridian's recorded paths and the harness's own record of the
directory (Claude: links to the transcript; OpenCode: the session's directory; Pi: the
transcript header). It refuses chats that are running. If the output reports a refused
harness change, follow the way out it prints. `spawn --continue` stops before launch with
the same command. `session log`, `session export` and `session search` print it only when
the transcript cannot be read and the chat's recorded directory is gone; after a plain move
they read the transcript as usual.

`relocate cN` finds where the chat moved from in the harness's own record, then the chat's
recorded `control_root`. A chat pinned to a worktree (its `task_cwd` differs from its
`control_root`) never has its worktree guessed as the old path, since the target is always
the project root you run from, not where a worktree went. If the worktree itself moved,
Meridian says so and prints `meridian session relocate cN --from OLD --to <where it is now>`
for you to fill in; it prints a runnable command, or offers a prompt choice, only when it
knows both ends. For Codex, OpenCode and Pi, continuing from a second checkout while
the recorded one still exists prints a note ("resumes in X (recorded); you're in Y"), and
only for a chat not pinned to a worktree.

A project without `[project] id` in `meridian.toml` gets a new identity when its path
changes, so its chats are not found at all (`Chat 'c419' not found`); relocate does not
re-home them yet. Set `[project] id` to keep state across moves.

If the project did not move but a Claude transcript file is missing from its recorded
store, `--continue` searches the recorded config root for that exact session ID. One
distinct file is linked back and resumed; several files are listed and refused. Pick one
with `meridian session relocate cN --native PATH`, which re-links the chat in place and
moves no path unless you also pass `--from`. A dangling link at the recorded path is
replaced.

## Spawn shows as `finalizing`

New spawns never show `finalizing`; they go from `running` straight to their outcome. You can still see it on a spawn an older build wrote, or in the output of `spawn cancel` when a cancellation did not finish within about 6 seconds because the runner's process is stuck. In both cases, if the runner has died the status reads as crashed or cancelled (see below); otherwise run `meridian doctor`.

## Spawn shows as crashed

Meridian classifies an active spawn as crashed as soon as its runner-lifetime launch lock is free. Status reads project that failure immediately. Plain `meridian doctor` lists such spawns under `dead_spawns_unfinalized`; `meridian doctor --kill-orphans` persists the terminal result and cleans up recorded process scopes.

- **`crashed`** — the runner's lifetime lock was freed before it wrote an outcome. A pending cancel request produces `cancelled` instead. Check `report.md`; the work may still be usable. Relaunch or use `meridian spawn --continue ID -p "continue"`.

To detect and reconcile orphaned state, run:

```bash
meridian doctor
```

After reconciliation, inspect the spawn:

```bash
meridian spawn show ID          # check status, report, and actionable failure context
meridian spawn show ID --verbose # include internal diagnostics (error field, lifecycle internals)
```

If `report.md` exists and looks complete, the work product is likely usable even though the spawn is marked `failed`. Relaunch only if the work wasn't done.

## Spawn exited with code 143 or 137

The process was killed externally (SIGTERM/SIGKILL). Check `meridian spawn show ID` — if status is `succeeded`, the signal hit during cleanup and no retry is needed. If it is `cancelled`, someone cancelled it on purpose (`spawn cancel` records `143`): do not retry it. Otherwise check for OOM or external kill, then retry.

## A package's hook doesn't run

Check these first:

- **Codex:** it runs a project's hooks only in a trusted project, and asks you to review new or moved handlers with `/hooks`.
- **Invalid hook in a dependency:** Mars keeps the last good install and warns `hook-invalid-kept`. Run `meridian mars sync` and read the warning.

Mars documents the hook format and per-harness behavior in its [reference](https://github.com/haowjy/mars-agents/blob/main/docs/config/mcp-and-hooks.md#declaring-hooks-in-a-package).

## Config not taking effect

Config resolution precedence: CLI flag > ENV var > YAML profile > project config > user config > harness default.

Verify what's actually resolved for a field:
```bash
meridian config show
```

A CLI `-m MODEL` override must also drive harness selection — a profile-level harness default cannot win over a CLI model override.

## Workspace issues

`meridian doctor` surfaces workspace findings as distinct codes. Fix workspace config by editing `[workspace.NAME]` entries in `meridian.toml` or `meridian.local.toml`; use `meridian workspace init` to scaffold local examples.

### `workspace_invalid`

The workspace config is invalid. Causes include invalid TOML, a `[workspace.NAME]` entry with a missing/empty/non-string `path`, an invalid entry name, scalar values directly under `[workspace]`, or a workspace config path that is a directory rather than a file.

Fix the TOML or schema error in `meridian.toml` / `meridian.local.toml`, then rerun `meridian doctor`.

**An invalid workspace blocks spawns.** Launches fail before contacting any harness until the config is fixed or removed.

### `workspace_unknown_key`

A workspace entry contains keys Meridian doesn't recognize. Forward-compatibility warning only — does not block launches. Safe to ignore if the key is intentional (written by a newer Meridian version). Otherwise, remove or rename the key.

### `workspace_local_missing_root`

A local `[workspace.NAME]` entry in `meridian.local.toml` points to a path that does not exist as a directory. The root is skipped at launch time and produces no projection.

Check the entry name and path in `meridian.local.toml`. Relative workspace paths resolve against the project root. Use an absolute path if the local checkout is outside the standard repo layout.

Committed workspace entries in `meridian.toml` behave differently: missing committed paths are skipped from projection and surfaced as `workspace_missing_root` findings (warnings), which usually indicate a partial checkout on this machine.

### `workspace_unsupported_harness`

Workspace roots could not be projected to the selected harness. The spawn proceeds, but that harness won't see the declared roots.

If multi-repo filesystem access is required, use a harness that supports workspace projection for your setup.

## Spawn artifacts

Each spawn writes artifacts under
`~/.meridian/projects/<project-id>/spawns/<spawn_id>/`. Spawns created by v0.18 and later
keep every file below except `state.json` in `launches/<n>/` inside that directory.
Use `meridian spawn show ID` and `meridian spawn report show ID` to read them
without navigating the path directly.

| File | Contents |
| ---- | -------- |
| `state.json` | Authoritative spawn record (status, metrics, error) |
| `report.md` | Agent's final report |
| `history.jsonl` | Legacy runner events from older builds; no longer written or read as a transcript. Eligible files can be removed with `meridian session archive --prune-runner-history --apply` |
| `output.jsonl` | Captured stdout of Claude `--print` runs only |
| `stderr.log` | Harness stderr, warnings, errors |
| `system-prompt.md` | System instruction content as sent to the harness (Claude composed launches) |
| `starting-prompt.md` | Full user-turn content (prompt + prepended context) |
| `projection-manifest.json` | Harness ID and per-category channel routing decisions |

If a spawn directory is missing entirely, the harness crashed before artifacts stabilized — relaunch.

## Slow first spawn after upgrade

After upgrading to a version that uses the v2 spawn state format, the first `meridian spawn` or `meridian spawn list` call triggers a one-time migration. Meridian reads the legacy `spawns.jsonl` event log, writes a `state.json` file for each existing spawn, and atomically archives the old file to `spawns.legacy-v1.jsonl`.

**This is automatic — no user action required.** Migration time scales with spawn history: a few seconds for small histories, up to 2–3 minutes for very large ones. After migration, spawn operations (including primary launch) are significantly faster.

Once migration completes, `spawns.legacy-v1.jsonl` is safe to delete if you want to reclaim space. It is not read after migration.

## Old Pi chats show "unbound" after upgrade

Meridian 0.6.7 never recorded Pi session IDs, so after upgrading,
`meridian session log cN` on an old Pi chat can print
`unbound: no verified native session for cN`.

`meridian doctor` (and the next interactive primary launch, in the background)
runs a one-shot recovery. It binds a spawned Pi chat only when its own spawn
session directory holds exactly one valid Pi session with a cwd matching the
spawn and a start within two minutes of the chat or spawn run. The session ID
must be unclaimed, and its first user message must equal the retained prompt (or,
when no prompt was retained, its final reply must equal the report). Primaries
shared one Pi directory, so they are never bound automatically. When doctor
binds any, it prints `repaired: legacy_pi_sessions` and a
`legacy_pi_sessions:` summary. Details: [After upgrading](upgrading.md#after-upgrading).

For chats recovery cannot prove, inspect the candidates and bind the right file
yourself:

```bash
meridian session repair c123                    # read-only: candidates, evidence, bind command
meridian session repair c123 --native <path>    # bind after validation
meridian session repair c123 --native <path> --force  # accept a cwd/time mismatch
```

A bound chat is never rebound, and a session bound to another chat is refused.

## Spawn state quarantined (pre-release 0.7 builds)

If you see ``Spawn state quarantined: …/state.json; run `meridian doctor` to migrate it``,
or a history-index initialization failure that names such a row, run `meridian doctor`
once. It rewrites rows written by a pre-release 0.7 build, and the history index
retries initialization by itself afterwards. A quarantined row without the doctor
hint needs manual repair; see [issue #530](https://github.com/haowjy/meridian-cli/issues/530).

## Stale state accumulating in `~/.meridian/`

Over time, committed orphan roots, ad-hoc roots, old spawn artifacts, and expired
telemetry segments accumulate under `~/.meridian/`. Per-project repairs run only
when that project's runtime root exists. `doctor` never creates one.

To inspect accumulated state:

```bash
meridian doctor           # per-project scan (cheap, run from anywhere)
meridian doctor --global  # add committed-orphan scan and list every ad-hoc root
```

`meridian doctor` reports telemetry cleanup candidates as `stale_telemetry_segments`. That warning can mean expired segments, total telemetry size above the cap, or both.

To clean up:

```bash
meridian doctor --prune           # prune stale spawn artifacts and telemetry retention targets (current project only)
meridian doctor --prune --global  # also prune eligible machine-wide roots
```

Telemetry pruning is current-project only: it removes expired non-live segments first, then may remove older closed segments if needed to get back under the telemetry size cap.

Pruning respects `state.retention_days` (default 30 days). Configure in `meridian.toml`:

```toml
[state]
retention_days = 30   # -1 = never prune, 0 = prune immediately
```

Or via environment variable: `MERIDIAN_STATE_RETENTION_DAYS=30`.

Ad-hoc roots use `state.adhoc_retention_days` from
`~/.meridian/config.toml` or `MERIDIAN_STATE_ADHOC_RETENTION_DAYS`, never from
the cwd project's config. The default is 30 idle days; a missing source path or
one that now contains a project marker uses the shorter of that window and 7
days. Every ad-hoc root also needs an hour without activity, even at `0`.
`doctor --global` reports every root's ID, origin path, reason, last activity,
size, and `prunable: yes|no`; global pruning deletes only `yes` roots, removing
both `projects/adhoc.*/` and their matching `context/adhoc.*/` directories.

Active spawns are always protected — pruning never deletes state for running spawns regardless of age.
