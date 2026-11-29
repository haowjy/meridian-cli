# Environment variables

## Public and internal namespaces

`MERIDIAN_*` is Meridian's public environment contract. Users, prompt packages,
agents, hook scripts, and companion tools may set or read these names according
to their role. Public names are stable and fall into four groups:

- **config inputs** such as `MERIDIAN_MODEL` and `MERIDIAN_MAX_DEPTH`;
- **injected handles** such as `MERIDIAN_PROJECT_DIR`, `MERIDIAN_TASK_DIR`, and
  `MERIDIAN_SPAWN_ID`;
- **hook payload** names (`MERIDIAN_HOOK_*`, `MERIDIAN_SPAWN_STATUS`,
  `MERIDIAN_SPAWN_AGENT`, `MERIDIAN_SPAWN_KIND`, `MERIDIAN_SPAWN_MODEL`,
  `MERIDIAN_SPAWN_DURATION_SECS`, `MERIDIAN_SPAWN_COST_USD`,
  `MERIDIAN_SPAWN_ERROR`, and for notification events
  `MERIDIAN_NOTIFICATION_TITLE`, `MERIDIAN_NOTIFICATION_BODY`,
  `MERIDIAN_NOTIFICATION_PRIORITY`, and for `inbox.received`
  `MERIDIAN_INBOX_MESSAGE_ID`, `MERIDIAN_INBOX_MESSAGE_PATH`); and
- **inter-tool signals**, currently `MERIDIAN_MANAGED`.

`_MERIDIAN_*` is repo-internal process plumbing. These values are documented
only for contributors and diagnostics; external callers must not set or depend
on them, and their names may change without notice. The source registry in
`src/meridian/env_registry.py` is authoritative for both tiers.

## Project root and task directory

Project root (control root for config, runtime state, and harness context) resolves
in this order:

1. `-C` / `--directory` (CLI flag)
2. `MERIDIAN_PROJECT_DIR` (inherited across spawns)
3. Literal process CWD (no marker walk-up)

A bare CWD is an ad-hoc place. Reads create nothing; runtime writes keep its
path-derived `adhoc.*` state under `MERIDIAN_HOME` and never write into the CWD.
Run `meridian init` when the directory should have committed, shareable identity.

Task directory (where source reads, edits, git, builds, and tests run) is separate.
Inside a managed run, `MERIDIAN_TASK_DIR` is the execution's own per-chat link
(`sessions/<chat>/task`), a projection of one rule and never an input to it.
Precedence within a session: the execution's pin (`meridian task-dir set`, stored in
per-spawn `scope.json`) → work-item `task_dir` (`meridian work task-dir`), on the machine
that set it → project root. Outside a managed run an exported `MERIDIAN_TASK_DIR` is an explicit checkout,
like `--task-dir`.

Three things pin a checkout to one execution at launch: `--task-dir`, a launch from a
directory outside the project (treated as an implicit `--task-dir`), and the pin of
the execution that launched it. Every other checkout — the item's, the project root —
is read from the work store, so it follows `work task-dir` and `work switch`; a child
of an execution that follows its item inherits no pin. `meridian task-dir clear`
removes the pin and returns the execution to its item's checkout.
`meridian task-dir` prints the resolved directory, not the link. Use `--task-dir` on
primary/spawn launch to give one execution its own checkout — not `-C`, which
retargets the entire project/control root.

## Core

| Variable | Purpose |
|---|---|
| `MERIDIAN_PROJECT_DIR` | Inherited project/control root; wins over literal CWD when set |
| `MERIDIAN_PROJECT_ID` | Project ID, the `project_id` that `meridian context --json` prints: a committed project's ID from `meridian.toml`, or `adhoc.<slug>.<hash>` for a directory with no project marker. Set at launch: a session keeps the value it started with when the ID changes later (`meridian init` in an ad-hoc directory). Dropped by `-C` into another project, which sets its own |
| `MERIDIAN_MACHINE_ID` | This machine's ID, the `id` in `$MERIDIAN_HOME/machine.json` (created on first need), set at launch. Unset when that file can't be read or created |
| `MERIDIAN_TASK_DIR` | Source-edit directory: a stable per-chat symlink (`sessions/<chat>/task`) for every execution, primary or spawn. It follows `meridian task-dir`, `meridian work task-dir`, and `work switch`, survives a Claude `/clear` or `/resume` and the session exiting. Set/clear via `meridian task-dir` |
| `MERIDIAN_CONFIG` | User config overlay path |
| `MERIDIAN_HOME` | Override user state root (default `~/.meridian/`) |
| `MERIDIAN_ACTIVE_WORK_ID` | Active attached work item slug, when one exists. Informational: every command reads the item from the execution's own chat row, which is what a `work switch` writes |
| `MERIDIAN_ACTIVE_WORK_DIR` | Work directory: a stable per-chat symlink for every execution, primary or spawn. It follows `work start`/`switch`/`rename`, follows the item into the archive on `work done` and back on `work reopen`, survives a Claude `/clear` or `/resume` and the session exiting, and returns to the ambient spawn scope after `work delete` |
| `MERIDIAN_SPAWN_ID` | Current run/spawn ID for primary and delegated execution |
| `MERIDIAN_CHAT_ID` | Chat of the conversation that launched this run: a primary's own chat, or for a spawn the chat of the session that spawned it. It is a launch snapshot; ambient commands read the run's own chat row, which follows a `/clear` or `/resume` in a primary |
| `MERIDIAN_MAX_DEPTH` | Max zero-based delegated spawn depth override |

Every session points `MERIDIAN_ACTIVE_WORK_DIR` and `MERIDIAN_TASK_DIR` at stable
symlinks. Harnesses that match file-permission rules against literal paths (Claude
Code) do not follow them: a profile's scoped `Edit` grant on the real work-item or
checkout path does not authorize a write through the link. Meridian's root
projection grants the runtime root, which contains both links, so file access is
covered; a scoped `Edit` rule needs the link's parent directory
(`sessions/<chat>/`) instead of the real path.

Internally, `_MERIDIAN_DEPTH` carries the current zero-based counter while the
public `MERIDIAN_MAX_DEPTH` remains the user-configurable cap. Other internal
handles include the resolved runtime directory, parent spawn ID, harness ID,
guardrail paths, and Pi transport settings; consult the registry rather than
depending on those names.

## Runtime Policy Overrides

These override spawn-level runtime policy. They sit above project config but below CLI flags in the precedence chain and apply independently of agent overlays.

| Variable | Purpose |
|---|---|
| `MERIDIAN_MODEL` | Model for this spawn (alias or canonical ID) |
| `MERIDIAN_EFFORT` | Reasoning effort: `auto`, `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`. See [Effort by harness](../agent-profiles.md#effort-by-harness) |
| `MERIDIAN_APPROVAL` | Approval mode: `default`, `confirm`, `auto`, `never` (`yolo` is read as `never`; `mars.toml` overlays no longer accept it). See [Permissions by harness](../agent-profiles.md#permissions-by-harness) |
| `MERIDIAN_SANDBOX` | Sandbox level: `default`, `read-only`, `workspace-write`, `danger-full-access`. See [Permissions by harness](../agent-profiles.md#permissions-by-harness) |
| `MERIDIAN_AUTOCOMPACT` | Context-token compaction threshold (int, minimum 1000). Overrides the model alias's `autocompact`; see [Compaction by harness](../agent-profiles.md#compaction-by-harness) |
| `MERIDIAN_AUTOCOMPACT_PCT` | Context-window percentage that triggers compaction (int 1–100) |
| `MERIDIAN_TIMEOUT` | Spawn timeout in minutes (float > 0) |
| `MERIDIAN_RESIDENT_REARM_BUDGET` | Maximum `spawn rearm` grants (int >= 0; unset is unlimited) |

## Config Overrides

- `MERIDIAN_KILL_GRACE_MINUTES`
- `MERIDIAN_GUARDRAIL_TIMEOUT_MINUTES`
- `MERIDIAN_WAIT_TIMEOUT_MINUTES`
- `MERIDIAN_EXPERIMENTAL_SKILL_DELIVERY` — `inline` (default) or `named`; see
  [experimental skill delivery](../configuration.md#experimental-skill-delivery)
- `MERIDIAN_RESIDENT_REARM_BUDGET`
- `MERIDIAN_HARNESS_MODEL_CLAUDE`
- `MERIDIAN_HARNESS_MODEL_CODEX`
- `MERIDIAN_HARNESS_MODEL_OPENCODE`
- `MERIDIAN_HARNESS_WAIT_YIELD_SECONDS_CLAUDE`, `_CODEX`, `_OPENCODE`, `_PI`
- `MERIDIAN_STATE_RETENTION_DAYS`
- `MERIDIAN_STATE_ADHOC_RETENTION_DAYS` — user-scope ad-hoc TTL (`-1` off,
  `0` once quiescent, default `30`); ignored from cwd project config
- `MERIDIAN_HISTORY_ARCHIVE_AUTOMATIC`
- `MERIDIAN_HISTORY_ARCHIVE_AFTER_DAYS`
- `MERIDIAN_HISTORY_ARCHIVE_DESTINATION`

See [history ZIP retention](../configuration.md#history-zip-retention) for the
archive keys, defaults and precedence. These do not control UI visibility archive.

## Guardrails and Secrets

| Variable | Purpose |
|---|---|
| `_MERIDIAN_GUARDRAIL_RUN_ID` | Spawn id passed to guardrail scripts |
| `_MERIDIAN_GUARDRAIL_CHAT_ID` | Chat id for `meridian session log` |
| `_MERIDIAN_GUARDRAIL_REPORT` | Path to `report.md` when a report exists |
| `MERIDIAN_SECRET_<KEY>` | Secret injection/redaction channel |

## Permission Naming

Use `workspace-write` (not `space-write`) as the writable middle tier.
