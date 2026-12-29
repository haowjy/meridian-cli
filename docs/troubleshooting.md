# When something goes wrong

Start from the symptom. Most spawn problems answer to the same three commands:

```bash
meridian spawn show p1000     # status, exit code, why it failed, the report if there is one
meridian session log p1000    # the conversation, when the harness got far enough to have one
meridian doctor               # reconcile spawns whose runner died, flag stale state
```

For a spawn that failed before its harness started (here, Pi could not run because `node` is
missing), `show` prints:

```text
Spawn: p1000
Status: failed (exit 1)
Model: claude-sonnet-5-5 (pi)
Failure: Unable to execute Pi at /home/you/.local/bin/pi: `--version` probe failed: /usr/bin/env: 'node': No such file or directory.
Verify the binary path and permissions, run `pi --version`, or set MERIDIAN_PI_BINARY=/path/to/pi to another Pi binary.
```

The `Failure:` line carries the fix. `session log` has nothing to show for this spawn (it prints
`unbound: no verified native session`), because no harness session ever started. `spawn wait p1000`
exits 1; `spawn show` exits 0 because it succeeded in showing you the spawn. Add `--verbose` to
`show` for internal diagnostics.

Sections: [a spawn failed or crashed](#a-spawn-failed-or-crashed) |
[exit codes](#exit-codes) | [`meridian` not found](#meridian-not-found) |
[the wrong `meridian` in a harness](#the-wrong-meridian-runs-inside-a-harness) |
[no harness](#a-harness-is-not-found) | [wrong harness](#a-model-goes-to-the-wrong-harness) |
[config ignored](#config-not-taking-effect) | [a hook does not run](#a-hook-does-not-run) |
[held chat](#--continue-refuses-the-chat-is-held) |
[moved project](#a-moved-project-or-a-missing-transcript) | [unbound chat](#a-chat-is-unbound) |
[workspace findings](#workspace-findings) | [stale state](#stale-state-in-meridian) |
[files](#where-a-spawns-files-live) | [index](#the-history-index-wont-build).

## The Meridian MCP tool is missing

`meridian claude` and `meridian codex` register the tool for each launch. Start a new
session if the running one predates the upgrade. For sessions you start with plain
`claude` or `codex`, run this from a terminal:

```bash
meridian doctor --format text
```

Follow the Claude command or Codex config snippet if doctor reports missing setup.
Meridian does not edit these registration files. In a new session, ask the agent to
call the `meridian` MCP tool with `{"args":["work","show"]}` to check that it can reach
your work. See [using the tool after an upgrade](upgrading.md#claude-code-and-codex-run-meridian-through-mcp).

## A spawn failed or crashed

`meridian spawn show ID` gives the status:

| Status | Meaning | What to do |
|---|---|---|
| `running` | The runner is alive | `meridian spawn wait ID`. A runner that is draining and writing its report is not stuck |
| `succeeded` | Finished | Read the report: `meridian spawn show ID` |
| `failed` | Ended with an error | Read `Failure:` and `report.md`; if the report is complete, the work is probably usable |
| `crashed` (shown as `failed`) | The runner's lifetime lock was freed before it wrote an outcome | Check the report; relaunch, or `meridian spawn --continue ID -p "continue"` |
| `cancelled` | Someone ran `spawn cancel`, or a pending cancel was found | Deliberate: do not retry it |
| `timed_out` | Exceeded its runtime budget | Raise the timeout, or split the task |

Meridian works out whether a running spawn's runner is alive every time you read it, so `spawn
list`, `show` and `wait` report a dead runner as `failed` or `crashed` at once. To write that
outcome to disk and clean up the processes the spawn left behind:

```bash
meridian doctor                  # lists such spawns under dead_spawns_unfinalized
meridian doctor --kill-orphans   # records the outcome, terminates orphaned process groups
```

Doctor is safe to rerun: it converges on the same result. You never need to edit state files or
kill background processes by hand.

If `report.md` exists and looks complete, the work product is probably fine even though the spawn
reads `failed`. Relaunch only if the work was not done.

Two things that look like a failure and are not:

- `spawn cancel` prints that cancellation is still pending when the runner did not stop within
  about six seconds. If the runner has died the status reads `cancelled`; otherwise run
  `meridian doctor`.
- A spawn directory that is missing entirely means the launch died before the artifacts
  stabilized. Relaunch.

### Out of quota or credit

When a CLI refuses a spawn because its account hit a limit, the failure says which limit, on
which account, and when that CLI says it resets:

```text
$ meridian spawn wait p42
p42 failed (exit 1) (23.1s)
Failure: You've hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase more credits or try again at Dec 10th, 2026 2:38 AM.
Usage limit: out of quota on /home/ana/.codex; Codex says it resets at 2026-12-10 02:38 EST
To continue this spawn: meridian spawn --continue p42 -p "continue"
```

What you do next depends on the limit:

- **`out of quota`** or **`out of credit`**: retrying on the same account fails again until
  something changes. Reset the quota, add credit or sign in to another account, then run the
  printed command: the spawn carries on in the same conversation, with the work it had done. Or
  give the task to another model with a new spawn.
- **`short-term rate limit`**: too many requests in a short time, not used-up quota. Run the
  printed command in a minute or so.

Meridian only passes this on. It doesn't switch accounts, retry or wait for the reset, and it
never holds a launch back because of an earlier limit, so you can continue the moment the account
works again.

The account is the login directory, the key's variable or the provider's name, never a key or an
email address. A part the CLI doesn't report is left out: xAI gives no reset time, for example,
and Antigravity spawns show no account. For a script, `--format json` has the same facts in
`usage_limit` and the command in `continue_command`
([fields](reference/commands.md#spawn-output)).

### Other model or API errors

If a model or API error is in the spawn's `stderr.log`, check `meridian mars models list` and your
provider credentials.

## Exit codes

A foreground `meridian spawn` and a primary launch exit with the status Meridian recorded for the
session. A clean quit is `0`; a harness killed by signal N exits `128+N`. Spawns detach by
default and report whether submission succeeded. To make a script receive the child's exit
code, pass `--no-bg` or set `MERIDIAN_SPAWN_AUTO_BG=false` in the script's environment.

| Code | Meaning | What to do |
|---|---|---|
| `127`, or `2` with an empty report | The harness program is not on `PATH` | Install it ([a harness is not found](#a-harness-is-not-found)) |
| `143` or `137` | The process was terminated (SIGTERM, SIGKILL) | See below |
| `130` | You pressed Ctrl-C on a foreground spawn | Intended |
| `129` | The terminal closed on a foreground spawn | A `--bg` spawn survives this |

For `143` and `137`, run `meridian spawn show ID`. If the status is `succeeded`, the signal
arrived during cleanup and nothing needs a retry. If it is `cancelled`, someone cancelled it on
purpose (`spawn cancel` records `143`): do not retry. Otherwise look for an out-of-memory kill or
an external `kill` in the host's logs, then retry. [spawning.md](spawning.md) covers statuses and
exit codes in full.

## `meridian` not found

Run `uv tool update-shell`, then restart your shell. In a virtual environment, activate it first.

## The wrong `meridian` runs inside a harness

Symptom: `which meridian` inside a harness shell prints `~/.meridian/bin/<hash>/meridian`.

That is deliberate. When the `meridian` on the `PATH` a harness would inherit is not the build
that launched it (an older install first on `PATH`, a `pip --user` or pyenv layout, a wrapper),
the launch puts a one-line shim for the launching build at the front of the harness's `PATH`, so
hooks, extensions and the agent's shell call that build. Nothing is written when `PATH` already
resolves to the launching build.

- If the build was deleted while the session ran, `meridian` in that session exits 127 and names
  the missing interpreter. Relaunch.
- Login shells (Codex runs `bash -lc`) rebuild `PATH` from your profile and may drop the shim.
- A `MERIDIAN_HOME` inside `/tmp`, the project directory or another sandbox-writable root is
  refused with a warning, because a sandboxed agent could write there. Primary and foreground
  `spawn` launches show the warning; `--bg` spawns do not.

## A harness is not found

`meridian doctor` does not look for harnesses. To see which are on `PATH` for this machine:

```bash
meridian machine name --json    # {"harnesses": {"claude": true, "codex": false, ...}, ...}
meridian machine status         # the same for each machine you saved with `machine add`
```

On a machine with no Codex or OpenCode, a launch says `cli harness codex is not on PATH`. Install
the harness (links are in [harnesses.md](harnesses.md)), then run the command again. A Claude
launch can also say `native_auth_unavailable`: Claude is installed but not signed in. agy appears in the `harnesses` list and supports headless spawns; interactive
`meridian agy` starts it directly.

Installed is not enough: Meridian runs only the harnesses whose directory the project links. A
harness that is installed but not linked fails with `explicit_harness_excluded` or
`disabled_target` (`harness pi is not permitted by configured targets`), or `spawn subagents NAME`
says "`codex` is not a target of this project". Link it, then retry:

```bash
meridian mars link codex        # several at once: claude,codex,opencode,pi
```

### `model_candidates_exhausted`

A spawn that fails with `cannot find a model for harness claude ... no linked harness eligible for
this model` and `Error: model_candidates_exhausted` found no harness that can run the model. The
usual causes are a harness that is not signed in (Claude: `native_auth_unavailable`), one that is
not on `PATH`, and one the project does not link (above). Each model line in the error says which.
`meridian mars models list --live --json` gives the `reason` for each model and harness pair, and
`meridian spawn subagents NAME` shows what one agent resolves to.

## A model goes to the wrong harness

Which harness runs a model comes from Mars (model aliases and what each harness can run), the
effective config, and what is installed. Check what resolves:

```bash
meridian mars models resolve sonnet --json   # harness, harness_candidates, availability, error
meridian mars models list --live             # eligibility per harness
meridian config show                         # defaults and where each came from
```

In a project where no harness can run `sonnet`, `resolve` prints `"harness": null`,
`"availability": "unavailable"` and the error `No permitted, runnable harness for model ...`,
and `harness_candidates` lists what it tried. Force a harness for one spawn with `--harness`:

```bash
meridian spawn -m MODEL --harness claude -p "task"
```

Per-harness `model` keys and their string shorthand were removed: they never selected a
launch model. Use `-m`, an agent's `models` list or a Mars alias instead.

## Config not taking effect

Values resolve in this order, highest first: a command-line flag, a `MERIDIAN_*` environment
variable, `meridian.local.toml`, `meridian.toml`, `~/.meridian/config.toml`, then the built-in
default. `config show` prints where every value came from:

```bash
meridian config show
# idle.push_seconds: 90 [source: file]
MERIDIAN_IDLE_PUSH_SECONDS=30 meridian config show
# idle.push_seconds: 30 [source: env var (MERIDIAN_IDLE_PUSH_SECONDS)]
```

If your value shows `[source: builtin]`, Meridian did not read your file: check the file name,
the table name and the project it sits in (`config show` starts with `project_root`). A `-m MODEL`
on the command line also drives which harness is chosen; a harness named in an agent profile does
not outrank it. Command hooks load only from `~/.meridian/config.toml`; a project row for one is
a config error (`meridian hooks check` reports it). Package agents and models belong to Mars:
[reference/configuration.md](reference/configuration.md) says which file owns what.

## A hook does not run

- `meridian hooks check` reports invalid rows, including command hooks placed outside `~/.meridian/config.toml`, and `meridian hooks list` shows every hook once none is invalid.
- **Codex** runs a project's hooks only in a trusted project, and asks you to review new or moved
  handlers with `/hooks`.
- **An invalid hook in a dependency:** Mars keeps the last good install and warns
  `hook-invalid-kept`. Run `meridian mars sync` and read the warning. Mars documents the hook
  format and per-harness behavior in its `config/mcp-and-hooks.md`, in the docs folder
  `meridian mars -h` prints.

[hooks.md](hooks.md) covers Meridian's own hooks.

## `--continue` refuses: the chat is held

```text
Pre-launch setup failed. error='Chat c123 is held by pid 4242; continue after it exits, or --fork c123'
Pre-launch setup failed. error='p45 moved to c130 but still holds c123 until it exits; continue after it exits, or --fork c123'
```

A run that started in chat `c123` keeps its lock until the process exits, even after `/clear` moves
the conversation to a new chat (`c130`). `--continue` waits about two seconds, then refuses and
names the holder; the pid is omitted if the holder has died. Wait for it to exit and run
`--continue` again, or branch with `meridian --fork c123`.

A ref that names nothing fails with `Chat 'c99999' not found`. Chat refs are `c<digits>`; any
other value is treated as a native session ID. `@latest`, `@last-failed` and `@last-completed`
work with `--continue`. Choosing between `--continue`, `--fork` and `--from` is in
[spawning.md](spawning.md).

## A moved project or a missing transcript

Claude keeps transcripts in a folder named after the project path, and Meridian refuses to
continue a chat in a different store. After `mv ~/repos/tether ~/repos/muxen`, `meridian --continue
c419` from `muxen` stops before launch, names the old and new paths, and prints the fix. On a
terminal it asks whether to relocate this chat, every chat under the old path (offered only when
the old path no longer exists), or neither. With `--dry-run`, `--no-input` or no terminal, it
prints the refusal and the command. Pi and OpenCode also offer "Launch anyway" there, because
their own TUI asks for the directory.

```bash
meridian session relocate --from ~/repos/tether --to ~/repos/muxen   # every chat under the old path
meridian session relocate c419                                        # one chat (also while the old path exists)
meridian session relocate c419 --dry-run                              # print the plan, change nothing
meridian session relocate p107                                        # the chat spawn p107 continues in
```

The one-chat form takes a chat ID, or a spawn ID or a selector such as `@latest` when you know the spawn
rather than its chat. The chat must belong to the project you run from: relocate rewrites one project's
records, so for a chat of another project it stops and prints the command with `-C` naming that
project.

Relocate rewrites Meridian's recorded paths and the harness's own record of the directory
(Claude: links to the transcript; OpenCode: the session's directory; Pi: the transcript header;
Codex needs nothing). It prints a plan and an undo line, refuses chats that are running, and never
moves, deletes or truncates a transcript. Rerun the same command to finish after a crash. If it
reports a refused harness change, follow the way out it prints.

How it chooses the old path: the one-chat form reads where the chat was recorded in the harness's
own record, then the chat's `control_root`. A chat pinned to a worktree never has its worktree
guessed as the old path, because the target is always the project root you run from. If the
worktree itself moved, Meridian prints `meridian session relocate cN --from OLD --to <where it is
now>` for you to fill in.

`spawn --continue` stops with the same command. `session log`, `export` and `search` print it only
when the transcript is unreadable and the chat's recorded directory is gone.

A project without `[project] id` in `meridian.toml` gets a new identity when its path changes, so
its chats are not found at all (`Chat 'c419' not found`) and relocate does not re-home them. Set
`[project] id` (`meridian init` writes one) to keep state across moves.

If the project did not move but a Claude transcript file is missing from its recorded store,
`--continue` searches the recorded config root for that exact session ID. One file is linked back
and resumed; several are listed and refused. Pick one with `meridian session relocate cN --native
PATH`, which re-links the chat in place and moves no path unless you also pass `--from`.

## A chat is unbound

Symptom: `meridian session log c1000` prints `unbound: no verified native session for c1000`.
The chat has no harness session recorded: the harness never started (as in the opening example),
or the record is gone. Ask Meridian for candidates. This only reads:

```bash
meridian session repair c1000                          # candidate files, evidence, the exact bind command
meridian session repair c1000 --native PATH            # bind after validation
meridian session repair c1000 --native PATH --force    # accept a working-directory or time mismatch
```

It never rebinds a bound chat, a file that is not a valid session for the chat's harness, or a
session bound to another chat. Candidate listing covers Pi and Claude; for Codex and OpenCode,
pass `--native`. An OpenCode database holds many sessions, so it binds only a chat that already
records its session ID. Only `session relocate` changes recorded paths.

## Workspace findings

`meridian doctor` reports workspace problems as warnings with a code. Fix them in the
`[workspace.NAME]` entries of `meridian.toml` (committed) or `meridian.local.toml` (yours), then
rerun `meridian doctor`. `meridian workspace init` scaffolds a local file. For example, a local
root that does not exist:

```text
warning: workspace_local_missing_root: Local workspace root 'sib' does not exist: /tmp/.../nope.
```

| Code | Meaning | Fix |
|---|---|---|
| `workspace_invalid` | Invalid TOML, an entry with a missing, empty or non-string `path`, a bad entry name, scalar values directly under `[workspace]`, or a config path that is a directory. **It blocks launches** before any harness starts | Fix the TOML or schema error |
| `workspace_unknown_key` | An entry has a key Meridian does not know (often written by a newer Meridian). Warning only | Ignore it if intended, else remove or rename it |
| `workspace_local_missing_root` | A `meridian.local.toml` entry points to a directory that does not exist; it is skipped at launch | Check the name and path. Relative paths resolve against the project root; use an absolute one for a checkout elsewhere |
| `workspace_missing_root` | The same, for a committed `meridian.toml` entry; usually a partial checkout on this machine | Clone it, or ignore it |
| `workspace_unsupported_harness` | The selected harness cannot take workspace roots. The spawn runs, but that harness does not see them | Use a harness that supports projection |

## Stale state in `~/.meridian/`

Committed orphan roots, ad-hoc roots, old spawn artifacts and expired telemetry accumulate. `doctor`
never creates a runtime root, and repairs a project only if its runtime root exists.

```bash
meridian doctor           # this project (cheap; run it anywhere)
meridian doctor --global  # also scan committed orphans and list every ad-hoc root
meridian doctor --prune           # delete stale spawn artifacts and telemetry for this project
meridian doctor --prune --global  # also delete eligible machine-wide roots
```

`--global` must run from the root process, not inside a spawn.

| Warning | Meaning |
|---|---|
| `stale_spawn_artifacts` | Artifact directories of finished spawns older than the retention window |
| `stale_telemetry_segments` | Expired segments, or total telemetry over the size cap, or both (this project only) |
| `stale_orphan_project_dirs` | Project state with no live project (`--global` only) |
| `stale_adhoc_project_dirs` | Quiescent `adhoc.*` roots past their retention window, each with a reason and source path (`--global` only) |

Retention is 30 days by default, and running spawns are never pruned, however old:

```toml
[state]
retention_days = 30   # -1 = never prune, 0 = prune immediately
```

or `MERIDIAN_STATE_RETENTION_DAYS`. Ad-hoc roots use `state.adhoc_retention_days` from
`~/.meridian/config.toml` (or `MERIDIAN_STATE_ADHOC_RETENTION_DAYS`), never from the current
project's file. The default is 30 idle days; a root whose source path is missing, or now holds a
project marker, uses the shorter of that and 7 days, and every ad-hoc root needs an hour without
activity even at `0`. `doctor --global` prints each root's ID, origin path, reason, last activity,
size and `prunable: yes|no`; `--prune --global` deletes only the `yes` ones, with their matching
`context/adhoc.*/` directories.

## Where a spawn's files live

`meridian doctor` prints the project's runtime root as `runtime_root`, under
`~/.meridian/projects/<project-id>/`. The project ID is a name such as `light-ember-artifact`, not
a UUID. A spawn's files are in `<runtime_root>/spawns/<spawn-id>/`. Prefer the commands to reading
paths: `meridian spawn show ID`, `meridian spawn report show ID`, `meridian session log ID`.

| File | Contents |
|---|---|
| `state.json` | The authoritative spawn record: status, metrics, error |
| `launch.lock` | Held while the runner lives; a free lock on an active spawn means a crash |
| `launches/<n>/report.md` | The agent's final report for that run |
| `launches/<n>/stderr.log` | Harness stderr, warnings, errors |
| `launches/<n>/usage-limit.json` | The account limit that failed the run, when one did |
| `launches/<n>/system-prompt.md`, `starting-prompt.md` | What was sent to the harness |
| `launches/<n>/projection-manifest.json` | How each category of content was routed |
| `launches/<n>/output.jsonl` | Captured stdout of a Claude `--print` run only |

Each `--continue` adds a run under `launches/`. `spawn report show ID` shows the latest run;
`spawn report search QUERY` finds an earlier one, and `session log ID` reads the conversation.
To tail a live log: `tail -f <runtime_root>/spawns/ID/launches/N/stderr.log`. A spawn that failed
before its harness started has no `launches/` content, as in the opening example. For shared
files between spawns, `ls "$(meridian context kb)"`.

## The history index won't build

Conversations live in each harness's own session files; Meridian keeps lifecycle records beside
them and a SQLite index that is rebuilt from them and never the only copy. Each index format has
its own file `history-index/history-v<N>-sessions-v<M>.sqlite3` with its own markers and locks.
An upgrade starts a new file and keeps the older build's, since that build may still be running.
`meridian doctor` and each primary launch remove an older format's files once no build has used
them for a week; doctor lists that as `obsolete_history_indexes` under `repaired`.
The first indexed command builds a missing index within a 60-second metadata budget, with no
progress bar. A real failure is recorded outside the index directory, and later automatic calls
report it instead of retrying forever.

```bash
meridian session index status                    # schema, failure state, pending work; changes nothing
meridian session index rebuild --metadata-only   # retry the discovery metadata; success clears the failure
meridian session index rebuild                   # metadata and native search
meridian session index rebuild --reset           # damaged coordination for dirty sources
```

`status` on a fresh project prints `History index: absent; pending sources: 0` and a native
search line. A current schema does not prove complete coverage; the search line counts fresh,
stale, unindexed and unavailable sources. A file whose schema does not match its name needs an
explicit rebuild and is never queried silently. Files copied in by hand need `rebuild`; normal
writes are found automatically.

To remove the index by hand, stop everything that uses that runtime, then delete only its
`history-index/` directory. Leave `locks/` alone and never unlink a held lock. Deleting SQLite
alone does not clear a remembered failure. If a successful rebuild warns that it could not clear
its old failure marker, restore write access and run any history read or rebuild before deleting
the index.
