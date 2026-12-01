# CLI Reference

Full command surface. Use `--help` on any command for flags and options.

The user docs ship inside the package. `meridian -h` ends with the docs folder and a map from topic to file; each command group's `-h` (and `spawn subagents -h`) ends with a `Docs:` line holding the absolute path of the one page that teaches it, with the section anchor. A source checkout points at its own `docs/`. `meridian mars -h` is Mars's own help and carries no such line.

## Spawning & Monitoring

| Command | Description |
| ------- | ----------- |
| `meridian` | Launch the primary agent session with startup context, including the installed agent catalog |
| `meridian --continue REF` | Resume a prior primary session from a chat/session ref (`c123`), spawn ref (`p123`), or raw harness session id (the newest generation with a native session key, else the newest). Chat IDs are the preferred reference — shown in the quit message when a primary session ends. |
| `meridian --fork [REF]` | Launch a new primary session by forking while preserving launch identity (agent/model/skills). `REF` accepts a spawn ref (`p123`), chat/session ref (`c123`), or raw harness session id. |
| `meridian --fork-fresh [REF]` | Launch a new primary session by forking and allowing launch identity changes (`-m`, `-a`). |
| `meridian --from [REF]` | Launch a fresh primary session with prior spawn or chat/session context as reference material only. `REF` defaults to `$MERIDIAN_SPAWN_ID` inside Meridian sessions; `<machine>/<id>` reads a session on a [saved machine](#machines). Does not fork transcript lineage. |
| `meridian agy [-m MODEL] [-a AGENT] [-p TEXT] [-- AGY_ARGS]` | Build an Antigravity launch the way `meridian claude` does and print the `agy` command (Meridian does not run `agy`); writes nothing. `meridian agy --continue c12` prints the resume. See [Using Meridian from Antigravity](antigravity.md). |
| `meridian bootstrap` | Launch a primary session with all installed bootstrap docs injected — guides first-time setup |
| `meridian --task-dir PATH` | Override the source-edit directory for this primary launch only. Does not modify the work item's `task_dir` setting. Relative `-f` paths resolve against this directory. Rejected with `--continue` — use `--fork --task-dir` to diverge. |
| `meridian spawn -a AGENT -p "task"` | Delegate work to a routed agent/model |
| `meridian spawn list` | See running and recently finished spawns (default: active view, limit 20) |
| `meridian spawn list --profile reviewer` | Show spawns launched with the `reviewer` profile |
| `meridian spawn list --primary` | Show only primary spawns (top-level sessions) |
| `meridian spawn list --global` | Running sessions in every project on this machine, each row with its `project_root`, `project_id` and `project_name` |
| `meridian spawn list --work SLUG\|current --view all --limit N` | Show a work item's spawn history, finished ones included; set `N` to the number of spawns to list |
| `meridian spawn subagents` | List the agents in the calling agent's `subagents:` list, with descriptions and routing markers |
| `meridian spawn subagents --all` | List every installed agent, including `model-invocable: false` ones and those outside the caller's list |
| `meridian spawn wait` | Wait for this session's running descendants and return up to 32 unconsumed finished background children as lookup headers; children waited to completion retain full reports; on return, list children that appeared while waiting without consuming them; yields a retry checkpoint if concurrent history writes delay discovery |
| `meridian spawn wait ID` | Block until a spawn completes; report body included by default, `--no-full` to suppress |
| `meridian spawn show ID` | Show a spawn's report and status; inside a spawn, a terminal report body consumes its pending completion notice (`--no-observe` opts out) |
| `meridian spawn status ID` | Read spawn status summary; `--full` includes and consumes a terminal report body unless combined with `--no-observe` |
| `meridian spawn --continue ID -p "more"` | Resume a prior spawn with new input. A prompt (`-p`, `--prompt-file`, or `--prompt-file -` for stdin) is required: without one the command exits 1 before launching, because resending the original prompt would redo the task |
| `meridian spawn --fork [REF] -p "next"` | Start a new spawn by forking while preserving launch identity (agent/model/skills) |
| `meridian spawn --fork-fresh [REF] -p "next"` | Start a new spawn by forking and allowing launch identity changes (`-m`, `-a`, `--skills`) |
| `meridian spawn --from [REF] -p "next"` | Start a new spawn with prior spawn or chat/session context (`REF` defaults to `$MERIDIAN_SPAWN_ID` inside Meridian sessions; `<machine>/<id>` reads a session on a [saved machine](#machines)) |
| `meridian spawn cancel ID` | Cancel a running spawn |
| `meridian spawn done [ID]` | Inside a child: close when its turn ends, cancelling any spawns still running and stopping its background tasks |
| `meridian spawn rearm --reason "..." [ID]` | Inside a child: stay open. The reason is stored and shown in `spawn show`; `--reason-file PATH` reads it from a file (`-` reads stdin), and a bare `rearm` warns. The next check comes 270 s after the child goes idle, only when nothing visible is running; `--long` puts it at the idle limit, for a wait Meridian can't see such as remote CI. Running spawns and background tasks keep it quiet until they change or the idle limit, in both forms |
| `meridian spawn cancel-all` | Cancel all running spawns in the current chat (or subtree when called from a nested spawn) |
| `meridian spawn stats` | Aggregate spawn statistics |
| `meridian spawn children [ID]` | List direct child spawns (defaults to this spawn) |

A primary launch (`meridian`, `--continue`, `--fork`, `--from`, `bootstrap`) exits with the status Meridian recorded for the session, so a failed harness fails the shell command. That is the harness's exit code, or nonzero if Meridian could not record the session. A clean quit (`/exit`, Ctrl-D) is `0`. A harness killed by signal N exits `128+N`. A signal to Meridian that cancels the session exits with `128+N` and stores the same number: SIGTERM `143`, SIGHUP `129` (a closing terminal), SIGINT `130`. A terminal Ctrl-C normally goes to the harness, not Meridian, so the result is the harness's own. A harness that ends itself with SIGTERM also gives `143`, so tell the two apart by the spawn's `cancelled` status. A signal during shutdown waits for the final write, then exits with its own number; a second one at least a second later ends it at once, and the stored result may differ (for example `succeeded`). `--dry-run` is `0`.

A foreground `meridian spawn` (`--continue` and `--fork` included) cancelled by a signal ends `cancelled` and exits with the same numbers: Ctrl-C `130`, SIGTERM `143`, SIGHUP `129` (its terminal closed). A `--bg` spawn runs in its own session, so closing the terminal that started it leaves it running.

OpenCode managed primaries honor explicit provider/model selections without editing
native config. See [managed startup and failure behavior](codex-tui-passthrough.md#failure-behavior).

**`meridian message ADDRESS "text" [-C REPO]`** sends a message to a running session or a
person. `ADDRESS` is a spawn ID or a chat ID (that chat's running session),
`<machine>/<id>` for a session on a [saved machine](#machines), `@person` for a person, or
`inbox` to leave the message in [the machine's inbox](#the-machine-inbox)
(`<machine>/inbox` for a saved machine's). A new ID works from any directory; `-C` reaches a
session with an ID issued before machine-wide IDs in another project.
Put `-C` after the address so the command begins `meridian message`: a harness lets a
command out of its sandbox by its first words. A text of `-` reads stdin.

`--json` prints one line for every outcome, success or failure, and the exit status is 0
exactly when `ok` is true:

```json
{"ok": true, "address": "c20391", "spawn_id": "p20417", "chat_id": "c20391", "delivery": "posted", "note": "..."}
{"ok": false, "address": "c20391", "spawn_id": "p20417", "error": {"kind": "not_running", "text": "..."}}
```

`error.kind` is one of `usage`, `not_found`, `ambiguous`, `cold`, `not_running`,
`no_route`, `too_large`, `sandboxed`, `refused`, `version`, `unreachable`, `auth`, `host_key`,
`maybe_delivered`, `failed`. **Only `maybe_delivered` means the message may have
arrived;** with any other kind nothing was sent, so sending again is safe. Once the
first byte of a message is written, every outcome without a parsed answer is
`maybe_delivered`. A session started by a build older than 0.28 answers a failure with
no kind, which reads as `maybe_delivered` until the session restarts. An error raised
before the command runs (a missing address, an unknown option) prints the same object
with kind `usage`.

**A message to a cold session is held.** A session is cold when it is idle and its prompt
cache has expired (`idle.warm_until` in `spawn list --json` is in the past). Waking it
re-reads the whole conversation at full price, so `meridian message` to it sends nothing
and fails with kind `cold`, saying how long it has been idle, its model, what it has cost
so far, and the two ways on: send again with `--wake`, which delivers whatever the state, or
start a new session from its context with `--from <session>`. `--wake` belongs to a session
address; with an `@` address it is a `usage` error. This is best effort: a session that
reports no idle state is delivered to as before.

An address that starts with `@` goes to the program named in `[message] people` of
`~/.meridian/config.toml`, for example `people = ["meridian-comms", "deliver"]`. Meridian
runs it with no shell, the address as its last argument, the text on stdin and the
environment `meridian` was started with, and reads one line of JSON back
(`{"ok": true, "delivery": "posted", "note": "..."}` or
`{"ok": false, "error": {"kind": "...", "text": "..."}}`). It stops the program after
120 s. `[message]` is read from that one file: in a project's `meridian.toml`,
`meridian.local.toml` or a file named by `--config` or `MERIDIAN_CONFIG` it is ignored
with a warning, because a message runs outside the sandbox and a repository file must not
choose the program. `@latest`, `@last-failed` and `@last-completed` are references, not
addresses, and fail.

`meridian message` reaches a session through the session's control socket. It prints
"Message delivered" when the harness answered the request that carried the message
(Codex, OpenCode) and "Message posted … (no receipt)" when the write finished but
the harness confirms nothing (Claude, and Pi, whose message API returns nothing). A Pi primary
serves its socket from the `meridian-message` extension inside Pi: a message sent while a turn
runs steers into that turn, and one sent during a manual `/compact` is refused. A Claude primary's launcher binds its socket once
Claude has published its session inbox, so a primary that has not (`--bare`, `--safe-mode`,
`--print`, Claude older than 2.1.224) has no socket; the command waits up to 30 seconds
for one, then fails saying the session has no message route. A primary started by an older
build never had a socket and needs a relaunch. A Codex or OpenCode primary's route serves the
session its launcher started: once the TUI opens another (`/new`, `/fork`, `/resume` on Codex;
Fork session, or the human's first input in a new or other session, on OpenCode), `meridian message` fails with "The TUI moved to
another session" and sends nothing, until the primary is relaunched (`--continue` reopens the
first session, not the one the TUI was on). Two cases the launcher cannot act on: on OpenCode,
a message sent after the new-session or switch-session command (`ctrl+x n`, `ctrl+x l`) but
before the human types anything there goes to the first session and reports delivered; and a
TUI that returns to the first session stays refused until relaunch. Claude holds the message for human approval
when that session bypasses permission prompts and `crossSessionInbound` is not
`accept`; to skip the prompt, set `"crossSessionInbound": "accept"` in
`~/.claude/settings.json`. This applies to every peer message, not only
Meridian's; [Claude's inbound gate](harness-integration.md#primary-message-delivery-and-claudes-inbound-gate)
covers the values and the trade-off. A chat or spawn ID issued
since machine-wide IDs names the same session from any directory, so a peer in another repo is
addressed by its ID alone; an older ID counts only inside its project and is addressed with
`-C <repo>`. Each injected
message opens with a `[Meridian]` line naming the sending spawn and chat and, when the
sender can receive one, the command that answers it: `meridian message <sender chat ID> "..."`,
with `-C <sender project root>` after the address when the sender's ID was issued before machine-wide IDs and it is in another project. A primary states its own
address in that form in its capabilities block, including a Claude primary that publishes no
inbox (`--bare`, `--safe-mode`), where the address leads to the no-route error.
Every spawn command resolves a chat ID, like `meridian message` does, to the run live in
that chat now, else the spawn that ran it; a chat ID never means a child it launched.
After a `/clear` the run is in a new chat, so `meridian message` refuses its old chat ID
(`show` and `cancel` still name the run through it), and the address to use is the chat
in the sender line or `continue_chat_id`.
`cancel` on a primary still needs `--force`.

### Choosing a project

A command runs in the project of its working directory. `-C <path>` names another folder, as
`git -C` does. `--project <id>` names a project by its ID, the `id` under `[project]` in its
`meridian.toml`, and means `-C <the folder this machine holds that project in>`. It is
accepted wherever `-C` is:

```bash
meridian work list --project mellow-hollow-brood
meridian --project mellow-hollow-brood                        # start a session there
meridian spawn list --project mellow-hollow-brood --machine jimyao-homebox
```

- Meridian knows a folder once a command that reads or writes the project's state has run
  in it (`spawn list`, `work list`, `context`, a spawn, a session). It records the folder
  under `~/.meridian/projects/<id>/roots/`. A recorded folder counts only while it exists
  and the folder's `meridian.toml` still gives that ID. For a folder Meridian doesn't know
  yet, run such a command there once, or use `-C`.
- A folder with no `meridian.toml` (or `mars.toml`) has an ad-hoc ID, `adhoc.<name>.<hash>`,
  made from its path (`meridian context` and `meridian doctor` show it). `--project` takes
  that ID too, and finds the folder in `~/.meridian/projects/<id>/origin.json`. A moved
  ad-hoc folder is a different project.
- A git linked worktree is never picked, nor a worktree whose main checkout was moved or
  deleted. Two clones of one project are refused, both listed, with `error.kind`
  `ambiguous` in `--json` output: run with `-C <the clone you want>`. A project with no
  known folder is refused with `not_found`, listing its worktrees and the recorded folders
  that no longer hold it.
- When the project you are in already has that ID (you are in one of its linked
  worktrees, or in a session started from it), nothing moves: relative paths such as
  `-f notes/x.md` still resolve from where you are. The command still counts as naming its
  project, as with `-C`: `--continue` of a session from another project is refused rather
  than moved there, and a call from another machine isn't refused for lacking a project.
- `--project` and `-C` together are a usage error. `--project` after `mars` is mars's own
  argument. With `--machine`, the other machine resolves the ID against its own folders.
- It is not `message inbox --project-id` (see [The Machine Inbox](#the-machine-inbox)),
  which labels a message with the project it is for and needs no checkout of it.

### Project names

Beside its ID a project has a display name, for people: `project_name` in `context --json`
(and a `project_name:` line in `context` and `config show`), in every `spawn list --json`
row including `--global`, and in `inbox list`/`read`/`take` for a message filed for a
project (whose text header reads `project Alpha (mellow-hollow-brood)`). It is
`[project] name` in `meridian.toml` (see
[Configuration](configuration.md#repository-layout)), else the folder's name. Both are read
from the folder `--project` would pick, so a linked worktree shows its checkout's name;
with no such folder (two clones, only worktrees, none recorded) each row or command reads
its own folder (a linked worktree reads its main checkout when that is the same project), and an inbox message for a
project shows its ID when the machine knows no one folder of it and the command runs in
none. A name with a control character in it, or over 100 characters, is never shown. The name resolves nothing and need not be unique: `--project` takes only the ID.

### IDs across projects

A spawn or chat ID issued since machine-wide IDs is found from any directory, without `-C`
(it is looked up in `~/.meridian/machine/ids/`, then read from that project's own state). An
older ID counts only inside its project, as before: its "not found" says so, and `-C` names
the project. A project can hold an older ID with the same number as a new ID issued in
another project. For such a number, run in project A while the new ID belongs to project B:

- A has no session with that number: the command acts on B's.
- A has one and you named A with `-C` or `--project`: the command acts on A's.
- A has one and you named no project: the command refuses and asks you to name one with
  `-C <path>` or `--project <id>`.

| Command | With an ID in another project |
| --- | --- |
| `spawn show`, `status`, `children`, `report`, `session log`, `export`, `search REF`, `repair` | Read there |
| `spawn cancel`, `done`, `rearm` | Act there; the project's own hooks run, without the caller's chat, spawn and work variables |
| `spawn wait` | Watches each target in its own project; nothing is recorded for the caller there |
| `--continue` | Re-runs the command under `-C <that project>`, as a continue with no parent and the caller's depth. Naming another project (`-C`, `--project`) is an error, and so is a project directory that is gone |
| `--from` | Reads the source's report and session there; the new session starts in the current project |
| `--fork`, `--fork-fresh` | Refused: a fork copies the harness's session, which harnesses keep per directory. Fork from that project |

Common `spawn` flags:

No-arg `spawn wait` gives a missing history index its own sticky cold-build budget;
the wait deadline then bounds one catch-up attempt. If the history index is still
busy, the command exits cleanly with a discovery-pending checkpoint. Re-run it; it
does not print "No pending spawns" until discovery has complete coverage.
Candidate lookup is scoped to the current chat in the index, or to the caller's
recursive subtree for nested spawns, before selected rows are checked against
authoritative spawn state. Already-finished owed children are selected oldest first,
at most 32 per invocation, and render with the same status/worker/failure/task-dir
header and `meridian spawn show <id>` lookup as `spawn collect`. Running targets are
not capped; after the wait blocks for them, their normal report output is preserved.
In structured output, blocked-on results are in `spawns` and already-finished owed
results are in `owed_spawns`; the latter omit `report_body` even with `--full`.
Children discovered only when the wait returns are in `since_started_spawns`; they
are advisory and do not affect counts, fail-fast, observation, or the exit code.
`--no-observe` uses the same rendering and cap without consuming any result.

| Flag | Description |
| ---- | ----------- |
| `-a AGENT` | Agent profile to use |
| `-m MODEL` | Model override |
| `-p "prompt"` | Inline prompt |
| `--prompt-file PATH` | Read prompt from file |
| `-f FILE` | Attach context file (repeatable) |
| `--fork [REF]` | Fork into a new session while preserving source agent/model/skills (`REF` defaults to `$MERIDIAN_SPAWN_ID` inside Meridian sessions) |
| `--fork-fresh [REF]` | Fork into a new session and allow `-m`, `-a`, and `--skills` overrides (`REF` defaults to `$MERIDIAN_SPAWN_ID` inside Meridian sessions) |
| `--from [REF]` | Start a new spawn seeded with prior context from a spawn ref (`p123`) or chat/session ref (`c123`). `REF` defaults to `$MERIDIAN_SPAWN_ID` inside Meridian sessions. Does not fork transcript lineage; a chat or a primary's spawn shows the session, with the report of the spawn that ran it; with no report to show, the block lists the catch-up steps: the work item's recorded state, `session log <chat> --tail 20`, then `session search`. Also inherits the source's work item as a fallback (see Work Precedence below). `<machine>/<id>` reads a session on a saved machine: that machine sends the same block's contents (never the transcript), every ID in it reads `<machine>/<id>` so its commands run there, and its work item is inherited only when this project has one with that name (otherwise a warning says it was skipped, and the block names it as an item on that machine, with no `work show` step). Both machines need a Meridian that has this; an older one there is named in the error. |
| `--desc "label"` | Human-readable label in dashboards |
| `--work SLUG\|current` | On launch, attach to that work item (overrides ambient and --from inheritance). On `spawn list`, include only spawns of that item: a primary belongs to the item its session is attached to, and only while it runs. Composes with the other `spawn list` filters |
| `--task-dir PATH` | Override source-edit directory for this spawn/fork (must exist) |
| `--view VIEW` | `spawn list` only: status preset — `active` (default), `recent`, `all`, `running`, `completed`, `failed`, `cancelled`, `timed_out` |
| `--status STATUS` | `spawn list` only: one status — `running`, `succeeded`, `failed`, `cancelled`, `timed_out` |
| `--limit N` | `spawn list` only: maximum rows (default 20). The `--all` shortcut drops the default to 5; use `--view all --limit N` to list a work item's full history |
| `--profile NAME` | `spawn list` only: filter by stored agent/profile name |
| `--primary` | `spawn list` only: include only `kind=primary` spawns |
| `--global` | `spawn list` only: running sessions in every project on this machine. Finds projects by their held lifetime lock, and also opens the project of every ID issued in the last two minutes, so a session that has just been launched is listed. It has no default `--limit`: the list is bounded by what is running. Takes no `--all`, `--status`, `--view`, `--failed` or `--work` (history is `session search --global`) |
| `--approval MODE` | `default` \| `confirm` \| `auto` \| `never`. Overrides the profile; each harness applies only some modes: [Permissions by harness](agent-profiles.md#permissions-by-harness) |
| `--sandbox MODE` | `default` \| `read-only` \| `workspace-write` \| `danger-full-access`. Overrides the profile; harness support differs |
| `--network MODE` | `allow` \| `deny` \| `allowlist`. Overrides the profile mode for this launch; shell network only |
| `--network-allow HOST` | Add an exact host, IP, `*.x`, or `**.x` to the allow set (repeatable) |
| `--network-deny HOST` | Add a host pattern to the deny set (repeatable; denies win) |
| `--yolo` | Shorthand for `--approval never`. Rejected together with `--approval` |
| `--metadata` | Show detailed inline accounting (model, cost, tokens, duration, report path). Still includes report body and transcript command. |
| `--no-full` | Suppress report body from output (default is now to show it) |
| `--verbose` | Debug/runtime verbosity |

`--fork` is identity-preserving by design. It rejects `-m`, `-a`, and `--skills`:

```text
--fork preserves launch identity. Use --fork-fresh to change agent, model, or skills.
```

If the source session's agent profile no longer exists, `--fork` fails and names the command to run instead: `--fork-fresh REF -a <agent>`. (`--continue` of such a session warns and proceeds.)

`--fork-fresh` is the identity-changing variant. It is useful for role/model swaps, but can reduce prompt-cache locality because the profile/system prompt may change.

Session initiation modes: `--continue` resumes the same transcript and keeps the spawn's ID (`--continue p7` is still `p7`; bare `meridian --continue`, with no ref, opens `meridian session browse` to pick one), `--fork` branches with identity lock, `--fork-fresh` branches with identity overrides, and `--from [REF]` starts an independent transcript seeded by references only.

Meridian follows a native `/resume` inside a running harness on a best-effort basis (commands then name the run live in the chat). `meridian --continue <chat>` and `meridian session browse` are the reliable ways to resume, because they record which run owns the chat.

#### Work Precedence

When a spawn resolves which work item to attach to, precedence is:

1. **`--work`** (explicit) — always wins
2. **Ambient session** — the active work item of the current session
3. **`--from` inheritance** — the work item attached to the referenced spawn/session

`--from` only inherits work as a last-resort fallback. If you pass `--work`, or the current session already has an active work item, `--from` does not override it. This means you can safely use `--from` for context without accidentally pulling in a different work item.

Across machines, an inherited item is joined only when the project ID and work root's
path inside its git clone match, the joining clone contains the source commit, and the
item exists. A missing commit triggers one sync pass and one re-check, not a name match.
A different project silently drops the item. Otherwise a failed join leaves the launch
unattached and prints `not joined to work item ...`, with the reason and `--work SLUG`
to attach to this machine's copy as it is. The line goes to stderr and to `warnings` in
JSON (the existing `warning` field remains).

A launch sent with `--machine` from a session in a work item first syncs that session's
work context once. Only the root launch and `spawn` pay for that pass; a typed `--work`
or a caller outside a work item skips it. `--from MACHINE/ID` reads the source's current
commit without syncing there. If it has unsynced changes, the join warns that those
changes arrive with its next sync. A non-git work root, an unavailable sync daemon or
failed pass, a commit absent after sync, a missing slug, or an older source Meridian
that sends no commit leaves the launch unattached.

### Spawn Output

Foreground `spawn` and single-spawn `spawn wait` default to compact output:
one-line status + report body + transcript pointer. Metadata (tokens, cost,
timestamps, paths, model) is hidden by default.

| Mode | Output |
|------|--------|
| Default (no format flag) | Compact text: status + report body + `Transcript: meridian session log <id>` |
| `--metadata` | Compact text + inline accounting (model, cost, tokens, duration, report path) |
| `--verbose` | Debug/runtime verbosity |
| `--no-full` | Status line only; report body suppressed |
| `--format json` | Structured JSON with report body and transcript command fields |
| `--bg` | Spawn ID + wait instructions (unchanged) |

`spawn show` and `spawn status` default to a moderate tier: status/model/duration plus actionable failure context.
Both also print `Agent:` (the spawn's agent profile) and `Work:` (the work item the chat is attached to now,
which `work start`/`switch` may have changed since launch), each omitted when empty; JSON carries `agent` and `work_id`.
Inside a spawn, printing a non-empty terminal report through `spawn show`,
`spawn status --full`, or `spawn report show` consumes its pending completion
notice. `spawn cancel` likewise consumes an outcome it reports as `cancelled`.
Pass `--no-observe` to any of those commands to leave the result owed. Piped or
redirected output still counts as shown; use
`--no-observe` when another process, UI, or file is the actual recipient.
An invocation directed through `-C` to another project never observes: show, full status,
report show, cancel, cancel-all, and wait write no consumption record, while ack is refused.
The same holds for a bare ID that names a session in another project: the caller's ID means
nothing in that project, so no observation, wait pin or owed result is recorded there.
Use `--verbose` to include internal diagnostics (tokens, lifecycle fields, backend metadata, and other internals).

Progressive disclosure:

```bash
meridian spawn -a reviewer -p "task"              # compact: status + report
meridian spawn -a reviewer -p "task" --metadata   # adds model/cost/tokens inline
meridian spawn show p123                           # moderate summary + report body
meridian spawn status p123                         # moderate summary without report body
meridian spawn show p123 --verbose                 # internal diagnostics view
meridian session log p123                          # the conversation: last 5 entries of user messages and assistant replies
meridian session log p123 --tools                  # also tool calls, their output and plugin/hook messages
meridian session log p123 --full                   # full selected segment, including entry 0 prologue/handoff slot
meridian session log p123 --segment current --from 0 --limit 1  # read just segment prologue/handoff slot
meridian session log p123 --global --from 0 --limit 1           # read first entry in global cross-segment stream
meridian session log p123 --full --no-truncate     # full selected segment with full assistant replies and tool output
```

`spawn list --json` and `spawn children --json` rows carry `agent` (the
profile), `work_id` (the spawn's chat's current work item, as `spawn show`
reports it) and `idle`. A running primary's row (and `spawn show --json`) also
carries `activity`: `turn_active` while its harness is in a turn, whatever
started it (a typed prompt, a wake, a peer message, a task notification),
`waiting` while the agent can't go on until the person answers an approval or a
question it raised (Pi, Claude, Codex and OpenCode; on Claude, Codex and OpenCode a
background subagent's question counts between turns too), `idle` between turns,
`starting` and `finalizing` around a launch, and `unknown` when
the harness has reported nothing (the moment after launch, or a session an older
build launched). `idle` is `null` unless the spawn is active, its harness
session has an open idle stretch, and the harness reports `idle` or nothing; otherwise it is `{"since", "warm_until", "ttl_estimated"}`, ISO-8601
UTC. The stretch opens when a user-loop turn ends and closes when the next one
starts. Injected turns (wakes, task notifications, peer messages, keepwarm) don't
close it, so `since` can be older than the latest model call and `warm_until`
then understates the warm cache. A row reading `activity: "unknown"` gets no
mid-turn check. `warm_until` is
`since` plus the sensed TTL, or the harness default with `ttl_estimated: true`;
`session browse --plain --json` uses the same rule for `cache_deadline`. It is read from the
same state as `idle status`, keyed by the row's own harness session. Whether a
session is waiting on its user isn't recorded, so the row has no field for it.

Primary-session metadata from `primary_meta.json` (`kind`, `activity`,
`managed_backend`, `backend_pid`, `tui_pid`, `backend_port`,
`session_config_dir`) is available in `spawn show --verbose` and structured
JSON output, not default moderate text. JSON for `spawn show`, `status` and
`wait` always carries the chat identity: `chat_id` (the entry chat),
`continue_chat_id` (the chat the run is in now: the one a live or verified-exit
observation published, such as after an in-process `/clear`; otherwise the entry
chat) and `run_boundary` (`null` when absent). The native harness session ID is
not in JSON; `spawn show --verbose` prints it for primaries. Resolve native
keys from the chat.

`spawn cancel-all` scopes cancellation to the calling spawn's subtree when invoked
from inside a nested spawn (e.g., from an orchestrator agent). This prevents
accidentally cancelling sibling spawns or other parallel work running in the same
chat. Flags:

| Flag | Description |
| ---- | ----------- |
| `--work SLUG` | Cancel only spawns attached to a specific work item |
| `--include-primaries` | Also cancel primary (top-level) sessions |
| `--include-others` | Opt out of subtree scoping — cancel across the full chat (matches the behavior before subtree scoping was introduced) |

`meridian bootstrap` accepts the same launch flags as a primary session (`-m`, `--harness`, `-a`, `--work`, `--approval`, `--effort`, `--timeout`, `--dry-run`) plus setup flags (`--add`, `--link`).

When setup flags are present, bootstrap first runs the same setup flow as `meridian init --add/--link` (including Mars init when needed), then launches the guided bootstrap session with bootstrap docs injected. Setup flags cannot be combined with `--dry-run`.

The `-a` flag explicitly selects the bootstrap agent profile. If omitted, normal primary agent resolution applies (including `primary.agent` configured by package metadata during setup).

For managed Codex primary startup behavior, see [codex-tui-passthrough.md](codex-tui-passthrough.md).

## The Machine Inbox

A message that names no session waits in the machine's inbox until a session takes it.
Nothing drains the inbox and no session is woken automatically. A primary learns of
waiting messages when it starts fresh: its prompt says, for example, "3 messages are
waiting in this machine's inbox", counting the waiting messages of the last 7 days that
are for its project or for none. A continued session gets no new count. To tell a running primary about a
message as it arrives, add an `inbox.received` hook that runs `meridian inbox offer`:
[Machine events](hooks.md#machine-events) has the config row.
The files are under `~/.meridian/machine/inbox/`, one inbox per machine; a
[saved machine](#machines)'s is reached with `<machine>/inbox` and `--machine`
([below](#another-machines-inbox)).

| Command | Does |
|---|---|
| `meridian message inbox "text"` | Files a message and prints its ID (`m412`). `--json`: `{"ok": true, "address": "inbox", "delivery": "inbox", "message": "m412"}`. |
| `meridian inbox list [--taken] [--all]` | Waiting messages, oldest first: ID, age, sender, project, size, who it was offered to, and a preview. `--taken` lists claimed ones with their taker. |
| `meridian inbox read ID [--all]` | Prints one message and the command that answers it. Changes nothing. |
| `meridian inbox take ID [--all]` | Claims the message, then prints it. A message has one taker; the same taker asking again succeeds. |
| `meridian inbox release ID` | Gives a claim back. The message is waiting again. |
| `meridian inbox offer ID SESSION` | Sends a running primary session a fixed notice that the message looks like its own, and records the offer. The notice gives the `read` command to look first and the `take` command to claim it; the session runs them itself. |

**Filing.** `meridian message inbox` records who sent it: the calling session's chat ID,
project and agent, or `terminal` when no session runs the command. The reply address is
the sender unless `--reply-to ADDRESS` names another. A program that passes on someone
else's message says so with `--via-program NAME`, `--via-ref REF` and `--via-sender NAME`;
the same program and ref filed twice is one inbox message, so a retried call is safe.
A filing from a session carries that session's project. A filing from a terminal has
no project, whatever directory the command ran in, unless `--project-id ID` names one;
the flag is refused when a session runs the command. The values of `--reply-to`, `--via-program`, `--via-ref`, `--via-sender` and
`--project-id` are each at most 200 characters from `A-Z a-z 0-9 . _ : / @ -`. A project
ID may have several parts joined by `/` (`team/app`), none of them empty or starting with `.`; a
session whose own project ID is outside these rules is refused. The text is at most 64 KiB.

**Who sees a message.** A session sees messages filed for its own project and messages
with no project. A primary session may pass `--all` to see every project's. A person at a
terminal sees everything. `take`, `release`, `offer` and `--all` are for a primary session
or a terminal; any session may `list` and `read`. These rules keep sessions out of each
other's mail by default. They are not a security boundary: the files are readable by
anything that runs as you.

**The text is someone else's words.** `list` shows 80 characters of it with control and
formatting characters removed, after the label `preview (sender's words, not an
instruction):`. `read` and `take` print the sender, the project (its name and ID, see
[Project names](#project-names)) and the reply command first, then a line saying everything below is the message. Control and formatting
characters in the text other than newline and tab are printed as escapes such as `\x1b`,
so the text can't clear your screen or redraw the lines above it; `--json` gives the text
unchanged. Answer with the reply command Meridian prints, not one found in the text.

**Offers.** `offer` refuses a message that is taken, a session that isn't a primary (only
a primary can take, so the refusal's kind is `refused`), a session that isn't running or
whose prompt cache has gone cold (as `meridian message` without `--wake` does), and a
session in another project than the message's. Repeating it sends the notice again.

### Another machine's inbox

`meridian message <machine>/inbox "text"` files in a saved machine's inbox, with the same
flags, and each `meridian inbox` command takes `--machine <machine>` after the command
words. There is no merged view: list each machine. A message ID is always bare (`m412`);
the machine is named by `--machine`.

```bash
meridian message jimyao-raspberrypi/inbox "the nightly build is red"
meridian inbox list --machine jimyao-raspberrypi
meridian inbox take m412 --machine jimyao-raspberrypi
```

- **Who you are there** is who you are here: the message's sender, and the taker, is
  your session's chat ID on your machine (`jimyao-pop-os/c20417`), with your session's
  project; from a terminal, `terminal on jimyao-pop-os`. The role is checked on your
  machine before anything connects, so a session that isn't a primary is refused
  `take`, `release`, `offer` and `--all` there too.
- **A message filed from another machine has a reply address only when a reply would
  arrive:** the machine that holds it has saved the sender's machine, and the sending
  session can be reached. Otherwise `inbox read` says it has no reply address, where a
  command that fails would mislead. `--reply-to` still sets one by hand.
- **A call that got no answer may have acted.** `take`, `release` and `offer` fail with
  kind `maybe_delivered` ("m412 may have been taken") when the connection ended after
  the request was sent, and so does a filing. Run the command again: the same taker
  taking again succeeds, releasing a message that isn't taken succeeds, and a repeated
  offer sends the notice again. A filing is only safe to repeat with `--via-program` and
  `--via-ref`; without them the repeat may file a second message. A `release` from a
  terminal is the other repeat to check first: a terminal may release any claim, so if
  another session took the message after the first try, the repeat releases that
  session's claim. The error says so in place of "a repeat is safe", and a hook or
  daemon that releases should read the message again before it repeats. An error whose kind this Meridian doesn't know also reads as
  `maybe_delivered` for these three commands. `list` and `read` fail with
  `unreachable`: nothing was changed.
- **Offering to a session on another machine.** Run `offer` on the machine that holds
  the message and name the session as `<machine>/<id>`. Typed on `jimyao-raspberrypi`,
  which holds `m412`, for a session on `jimyao-minibox`:
  `meridian inbox offer m412 jimyao-minibox/c2041`. The notice that session gets names
  `m412 on jimyao-raspberrypi` and gives it the commands
  `meridian inbox read m412 --machine jimyao-raspberrypi` and
  `meridian inbox take m412 --machine jimyao-raspberrypi`, each on a line of its own. The same
  refusals hold, from the shared session reader (`spawn context`), which returns kind and
  project along with status. A forwarded offer to a session on the holder is allowed;
  one naming a third machine is refused on the holder before it reads that session,
  because sending its notice would be a second action hop.
- **An older Meridian there** refuses with a kind: `version` when it can't take calls
  at all, `refused` or `usage` when it takes calls and doesn't know the inbox.

**Clearing.** A waiting message is never deleted; take it to clear it. A message taken
more than 30 days ago is deleted. `list --taken` marks a claim whose session is no longer
running, and `release` from a terminal puts that message back.

`--json` prints one object for every outcome, and the exit status is 0 exactly when `ok`
is true:

```json
{"ok": true, "messages": [{"id": "m412", "received": "2026-11-26T21:04:11Z", "from": {"kind": "terminal", "machine": "homebox", "machine_id": "9f2c41d07a3e"}, "project": "mellow-hollow-brood", "via": {"program": "meridian-comms", "ref": "C1/1731.0002", "sender": "alice"}, "size": 312, "preview": "…", "offered": [{"to": "c20417", "at": "…"}]}]}
{"ok": true, "id": "m412", "received": "…", "from": {…}, "text": "…", "size": 312, "taken": {"by": {"kind": "session", "machine": "homebox", "machine_id": "9f2c41d07a3e", "id": "c20417"}, "at": "…"}, "offered": [], "reply_to": "homebox/c20417", "reply_command": "meridian message homebox/c20417 \"…\""}
{"ok": true, "id": "m412", "to": {"spawn_id": "p20417", "chat_id": "c20417"}, "delivery": "posted"}
{"ok": false, "error": {"kind": "taken", "text": "m412 is taken by homebox/c20417 since …"}}
```

With `--machine`, a failure also has `"machine"`, and an `offer` to a session on another
machine has `"machine"` in `to`. `meridian message <machine>/inbox --json` prints
`{"ok": true, "address": "jimyao-raspberrypi/inbox", "machine": "jimyao-raspberrypi",
"delivery": "inbox", "message": "m412"}`.

The first line is `list`, the second `read` and `take` (`taken` is `null` for a waiting
message, `reply_command` is `null` when there is no reply address), the third `offer`;
`release` prints `{"ok": true, "id": "m412"}`. With `--taken`, each message also has
`taken` and `taker_running` (`true`, `false`, or `null` when it can't be told). In `from`
and `by`, `machine_id` is the machine and `machine` the name it had when the message was
filed or taken; one filed or taken by an earlier build has only the name. These are
the error kinds the inbox commands give: `not_found` (no such message or session),
`ambiguous` (the session ID names more than one), `taken`, `refused` (the caller's role or
project doesn't allow it), `not_running`, `cold` and `no_route` (an offer's session can't
be reached, as for `meridian message`), `maybe_delivered` (an offer's notice may have
arrived; nothing was recorded, repeat it), `usage`, `version`, `sandboxed` and `failed`.

## Reports & Sessions

| Command | Description |
| ------- | ----------- |
| `meridian spawn report show ID` | Show one spawn's report; inside a spawn, a non-empty terminal report consumes its pending completion notice (`--no-observe` opts out) |
| `meridian spawn report search "query"` | Search across all spawn reports |
| `meridian session browse [--status active\|archived] [--sort updated\|created]` | Browse sessions (Space opens a transcript, `l` the fork/`--from` lineage, Tab the Status and Sort filters); `/` searches the bound native transcripts of the rows the Status view shows, never ZIP contents |
| `meridian session log REF` | Read a chat, spawn, harness session, or ZIP-backed history UUID |
| `meridian session search "query" [REF]` | Search one session or a scoped corpus (`--workspace`, `--global`, `--work`); includes bound archived chats by default, never runner history |
| `meridian session index status` | Inspect metadata and native-search coverage without rebuilding |
| `meridian session index rebuild [--reset] [--metadata-only]` | Rebuild discovery metadata and native search from authoritative files and available ZIPs; `--reset` repairs dirty-source coordination; `--metadata-only` skips native-search rebuild |
| `meridian session archive REF... --destination PATH` | Plan retention of selected histories; add `--apply` to verify and reclaim loose copies |
| `meridian session archive --eligible --destination PATH` | Plan retention by last activity (default 30 days); supports `--after-days` and `--apply` |
| `meridian session archive --prune-runner-history [--apply] [--after-days N]` | Explicitly prune redundant runner-stream files (dry-run by default; age defaults to 14 days) |
| `meridian session archive --list` | Show current/snapshot ZIPs and their registered locations |
| `meridian session import ZIP` | Select a verified transferred ZIP snapshot for direct reads |
| `meridian session restore REF... --archive ZIP_OR_UUID` | Restore only selected histories with fresh inert local aliases; preserve the ZIP |
| `meridian session repair REF` | Read-only: for an unbound chat (`c123`, its spawn `p123`, a raw harness session ID, or `@latest`/`@last-failed`/`@last-completed`), list candidate native session files with evidence and the exact bind command; for a bound chat, show its binding |
| `meridian session repair REF --native PATH [--force]` | Bind an unbound chat to that native session file after validation; `--force` accepts a cwd mismatch or a start outside the chat's time window |
| `meridian session relocate --from OLD --to NEW [--dry-run]` | After a project directory moved (`OLD` no longer exists): rewrite every chat's recorded paths under `OLD` to `NEW`, plus spawn rows, work items and `task` links, and update each harness's own record of the directory. Refused while `OLD` exists |
| `meridian session relocate CHAT [--from OLD] [--to DIR] [--native PATH] [--dry-run]` | Move one chat (and chats sharing its native session) to `DIR`, default the current project; `OLD` defaults to the harness's own record, then the chat's `control_root` (a worktree that itself moved needs `--from`). Works while `OLD` still exists. `--native` (Claude only) picks the transcript file to link; without `--from` it re-links in place and moves no path |

Archive destinations can also come from configuration. Automation is off by
default; active records and dependencies cannot be reclaimed. Published ZIPs
are never automatically deleted. UI visibility archive is separate from ZIP
retention. Search reports unavailable content or budget exhaustion as incomplete,
not a clean negative. See [History storage and retention](history.md) for repair,
configuration, transfer, conflict behavior and archive-integrity limits.

`session repair` never rebinds a bound chat: only `session relocate` changes recorded
paths. `session repair --native` always refuses a bound chat, a file that is not a valid native session for the chat's harness,
and a session already bound to another chat. Candidate listing covers Pi (the
chat's spawn session dir; the shared root for primaries) and Claude (the recorded
project store); for Codex and OpenCode pass `--native`. An OpenCode database holds
many sessions, so it binds only a chat that already records its session ID.

`session relocate` prints its plan (one `old -> new` header, then per chat the path fields that move and the harness-side change) and
an undo line, and refuses chats that are running. It changes only paths: Claude gets
links to the transcript in the new project's store; OpenCode's session directory
changes through its own `POST /api/session/<id>/move` (one short-lived `opencode
serve`); Pi's transcript header `cwd` is rewritten in place (first line only)
and, when it is in Pi's folder for the old project, the new project's Pi folder gets a
link to it. Codex
needs nothing. Transcripts are never moved, deleted or truncated. It appends one
`relocate` row per chat to the session journal; rerun the same command to finish after
a crash. When a harness refuses its part, the output says so with the way out.
`--continue` from a moved project stops before launch and prints the relocate command
(`--dry-run` exits 1 with it too); on a terminal it offers to run it. `spawn --continue`
stops with the command; `session log`, `export` and `search` print it only when the
transcript is unreadable and the recorded directory is gone. Details: [Troubleshooting](troubleshooting.md#a-moved-project-directory-or-claude-store).

Runner-history pruning is explicit, never automatic; see
[Prune redundant runner streams](history.md#prune-redundant-runner-streams).

## Machines

A saved machine is another computer you can reach over plain SSH with your own keys. Nothing
listens and no connection stays open: each call is one `ssh`. Saved machines live in
`~/.meridian/machines.json`, a file only Meridian writes; this machine's own name and ID are
in `~/.meridian/machine.json`.

| Command | |
| --- | --- |
| `meridian machine add TARGET` | Save the machine at an SSH target (a `Host` from `~/.ssh/config`, `user@host`, `ssh://user@host:port`). It saves the name the machine gives itself. In a terminal it asks: to install Meridian there with `uv` if there is none (default Yes), to upgrade an old one (default No), and to save this machine there too so its sessions can reply (default Yes). Without a terminal it asks nothing and prints the command to run. `--yes` answers each question with its default. `--json` prints the saved machine as `machine list` shows one, and the sentences go to stderr. |
| `meridian machine list` | The saved machines: name, target, ID, former names. `--json` prints `{"machines": [{"name": ..., "ssh": ..., "id": ..., "was": [...]}]}`. |
| `meridian machine remove NAME` | Forget one. Nothing changes on that machine. `--json` prints the machine it forgot, as `machine list` shows one. |
| `meridian machine status [NAME]` | One call to each machine; prints its Meridian version and which harnesses a command sent there finds on its `PATH`, or what failed, and exits 1 if any call failed. `--json` prints `{"machines": [{"name": ..., "ok": true, "version": ..., "harnesses": {"claude": true, ...}}, {"name": ..., "ok": false, "error": {"kind": ..., "text": ...}}]}`; `harnesses` is absent for a machine with an older Meridian. |
| `meridian machine name` | This machine's name. `--json` prints its identity, `{"name": ..., "id": ..., "was": [...], "harnesses": {...}}`: the ID never changes and is the `machine_id` a message's sender carries, `was` holds the former names, and `harnesses` says for each harness Meridian runs whether its program is on this command's `PATH`. With `--machine NAME` it is that machine's identity. |
| `meridian machine rename NEW` | Rename this machine: `[a-z][a-z0-9-]{0,62}`, not `inbox`, not shaped like `p123` or `c123`. Peers correct their saved name on their next call, and a reference written with the old name still resolves. `--json` prints `{"name": ..., "id": ..., "was": [...]}`. |

**Any command runs on a saved machine as if typed there.** Add `--machine NAME` (after the
command words, but before `mars`: `meridian --machine NAME mars list`), or name the session the command acts on as `NAME/ID`, such as
`jimyao-minibox/c2041`:

```bash
meridian --machine jimyao-minibox -C /path/on/minibox -a coder
meridian session browse --machine jimyao-minibox -C /path/on/minibox
meridian spawn list --global --machine jimyao-minibox
meridian session log jimyao-minibox/c2041 --tail 5
meridian message jimyao-minibox/c2041 "the PR is up"
meridian spawn --bg --prompt-file task.md --machine jimyao-minibox
```

Typed by a person with stdin, stdout and stderr all on a terminal, the command gets a
terminal there: primary harnesses and `session browse` draw here, take keys and follow window
size. The harness, its sign-in and any backend stay there. Ctrl-C interrupts that command
(status 130), not the caller; the local terminal is restored on exit. No session variable
may be present for terminal mode. Piped output or a `Stdin` parameter `-` selects stream
mode instead, with separate stdout and stderr and no remote terminal.

What the command prints there streams back as it happens.
Its exit status comes back too: 255 becomes 254 (255 belongs to SSH failures), and a signal N
becomes 128+N. Every option goes as
typed and means what it means there, except caller-authored text files.
`--prompt-file` and `spawn rearm --reason-file` are read here and their text crosses;
relative paths use the directory you typed in. Beside `-C` or `--project`, use an absolute
path for these files. A missing or unreadable file fails there with this side's reason.
`-f` first uses the receiving machine's file or directory, then its own copy of the named
context (kb and other named contexts). If neither has it, an absolute path can use the
text sent from here, up to 100 KiB, labelled as a copy with a warning. A relative `-f`
is looked up only there; folders here are never carried as trees. No named transport
file is written there. `--prompt-var KEY=@file` cannot cross: put the text in the prompt
file instead. `-C` and `--config` still name paths on the receiving machine.

A parameter whose `-` reads stdin (`message`,
`--prompt-file -`, `spawn rearm --reason-file -`) sends this side's stdin; no other `-` reads it.
`--json` and `--format` are resolved here and sent, so the output is what it would be here.

Only a reference that says where the command runs moves it: a spawn or chat ID the command acts
on (`spawn show|status|wait|children|cancel|done|rearm`, `spawn report show --spawn`,
`session log|search|export|repair|relocate|archive`, `message`, `--continue`, `--fork`, `--fork-fresh`). A
reference the command only reads runs it here, and is looked up there by a read: `--from
NAME/ID` (on `meridian` and `meridian spawn`) gets what `--from` shows for that session from
NAME, and `inbox offer`'s session its kind and project. `--from` asks with `meridian spawn
context ID`, which is internal to that call, hidden from help and not for people or scripts:
its output may change in any release. A message ID is never a reference: name
another machine's inbox with `--machine`.

The reader follows the machine written in the reference, independently of `--machine`.
For example, `spawn --from jimyao-pop-os/c20034 --machine jimyao-minibox` runs on minibox
and reads homebox once. Only the in-process read may cross that extra hop: the read's
receiver cannot call again, and an action is never forwarded twice. A bare ID is minibox's;
if it equals the caller's own spawn or chat ID, Meridian refuses and asks for an explicit
`MACHINE/ID` to avoid reading a different session with the same number.

Without `-C` or `--project`, a command first uses the project its Target spawn or chat ID
belongs to. Otherwise it uses the project the command is typed in here, by the ID committed
in `meridian.toml`, when the saved machine holds exactly one main checkout of it. Two
checkouts are refused with both folders listed; a missing copy says which project is
missing. A linked git worktree is not another main checkout. Subfolders here still select
the root there. A command typed outside any project has none there: commands that need a
project require `-C` or `--project`; `spawn list` and `session search` also take `--global`.
Machine-wide forms such as `machine name` and `spawn list --global` need no copy of the
caller's project. An ID from before 0.28 has no claim and needs a named project. A `-C` to a missing directory
fails, here as there.

A launch whose task folder here is in a linked git worktree is refused without
`--task-dir`: that folder may come from the session or its work item, not just the current
directory. `--task-dir .` deliberately chooses the saved machine's main checkout, or name
another folder there. Reads from a worktree still run in the saved machine's main checkout.
A work item whose task folder is the main checkout is not refused.

`meridian agy -a <agent> --machine NAME` prints `ssh -t -- <target> 'sh <script>'` for you to
run. The script is on the saved machine and restores the PATH `machine run` gave the command.
Meridian never starts `agy`. `--continue NAME/<agy chat>` prints the same way. With `--json`,
`command` is that SSH line, `machine` names the saved machine, and `argv`, `cwd`, `env` and
`script` still describe the launch there.

The command there is bounded as its caller is here: the caller's session kind, spawn depth,
`max_depth` and sandbox floor go with it. A child session can't `inbox take` there, a spawn
there counts from the caller's depth toward the lower of the two machines' `max_depth`, and a
sandboxed caller can't start a less sandboxed spawn there. The command gets the `PATH` that a shell there gave the last
`meridian` a person typed in a terminal, so harnesses a login shell adds are found (`meridian
machine status` says which); with none recorded it gets SSH's. Foreground spawns,
`telemetry tail`, `serve` (including its stdio input), `sync run` and `streaming serve`
(deprecated; removed in 0.31.0) work over the stream. Closing the connection hangs up the
command; a foreground spawn is cancelled. Use `--bg` and `spawn wait ID --machine NAME`
when the spawn should survive a dropped connection. A call can't reach a third machine: a command that
another machine started and that calls yet another machine is refused. Two machines in one
command is an error. Help (`-h`) is this build's; `--version` is the other machine's. A
`meridian …` command the output names for you to run next carries `--machine NAME` (and `-C`
with the project it is about), so it runs there too. Output is forwarded in raw chunks, without line buffering or an output cap.

A call that fails says why in `--json` as `{"ok": false, "machine": ..., "error": {"kind":
..., "text": ...}}`. Kinds beyond the message kinds: `unreachable` (safe to repeat: either nothing ran or the command changes nothing),
`auth`, `host_key` (background calls accept only host keys already known; run
`meridian machine add` in a terminal), `version` (Meridian there is missing or too old: update it there),
`refused`, `too_large`. A command that ran there and failed prints its own error, as it does
there. A `machine` command that fails on this machine prints the same object without
`machine`. When a request was written and no acceptance came back, or the
connection was lost after acceptance, a command that changes nothing is `unreachable`;
any other is `maybe_delivered`. For a command that acts, the error names
`spawn list --machine NAME`,
`--continue NAME/<id>` and `spawn cancel NAME/<id>`: after a silent network drop the command
may still run until that machine notices. JSON bytes already printed stay printed, followed
by a newline and the near side's error object.

Forwarded commands have no hour limit. Internally issued reads (`machine status`, context
reads) and messages still have deadlines and buffered size limits; a directly forwarded
`message` streams like other commands. Meridian 0.30 sends only request v3:
update a machine running 0.29 before calling it. A 0.29 caller can still call 0.30 through the
v2 receiver until 0.31; request v1 is no longer read. See [upgrade notes](upgrading.md#machine-calls-in-030).


**Inside a harness sandbox, only `meridian spawn …`, `meridian message` and `meridian
inbox` reach another machine.** A harness lets a command out of its sandbox by its first
words: `meridian message` and `meridian inbox` for a primary session or a session whose
profile may spawn, `meridian spawn …` only for a session whose profile may spawn. On Codex
the grant is a user-wide rules file, so once one is written it applies to every Codex
session of the user.
`meridian session …` and `meridian machine …` stay inside
the sandbox, where `ssh` is blocked: a call to another machine then fails with kind
`sandboxed`, and its text says so. On macOS Meridian can't tell whether a command left the
sandbox, so the call keeps the kind `ssh` gave it (usually `unreachable`) and the same
sentence is added to its text. From a sandboxed session, read another machine with
`meridian spawn show NAME/ID` or `meridian spawn list --global --machine NAME`.

## Work Items

| Command | Description |
| ------- | ----------- |
| `meridian work` | Dashboard — active work items and spawns |
| `meridian work current` | Print the active work scope directory (a primary session's attached work item, otherwise its launch-bound or ambient spawn scope) |
| `meridian work path RELPATH` | Materialize a path under the active scope and print its absolute path (creates parent dirs) |
| `meridian work root` | Print the configured work root (context tree for named work items) |
| `meridian work start LABEL` | Create a work item if missing, or switch to it |
| `meridian work start LABEL --task-dir PATH` | Create/switch and set task directory for source edits |
| `meridian work list` | List all work items |
| `meridian work show [SLUG]` | Show one work item, its directory, its active spawns, a count of finished ones, and the `spawn list --work ...` command that lists them (default: this session's active work item). In `--json`, `spawns` holds only active spawns and `spawn_counts` holds totals by status |
| `meridian work switch SLUG\|current` | Set active work item |
| `meridian work task-dir [PATH\|--clear]` | Show/set/clear active work-item task directory |
| `meridian work update [SLUG] --status/--desc/--goal` | Update a work item (default: this session's active work item) |
| `meridian work done [SLUG]` | Mark a work item done and archive its scratch directory (default: this session's active work item) |
| `meridian work sessions [SLUG]` | List sessions attached to a work item (default: this session's active work item) |
| `meridian work rename [OLD] NEW` | Rename a work item; one argument renames this session's active item, like `git branch -m NEW` |
| `meridian work delete [SLUG\|current]` | Delete a work item (default: this session's active work item) |
| `meridian work reopen SLUG\|current` | Reopen a done work item |

Commands that act on a work item default to the one this session is attached to,
and `current` names it anywhere a work id is accepted (`work show`, `sessions`,
`done`, `update`, `rename`, `delete`, `switch`, `reopen`, `spawn --work`), so no
script has to carry an id that a `work switch` can invalidate. `current` is
reserved: `work start`/`rename` refuse it as a name.

`work done` moves the item's directory to the archive immediately and writes no
session state: every attached execution keeps its attachment, and the item's own
links follow the directory, so a spawn that is still running keeps writing through
the same literal path and its writes land in the archive. A primary attached to the
item keeps it, and `work switch` to a done item reopens it. `work rename` moves the
directory and moves the executions that are live and attached to it onto the new
name. A chat that already ended keeps the name it ended on, so `--from` on it warns
that the item no longer exists and creates nothing; pass `--work` to name one. A
`work rename` that stopped part way is finished by running it again with the same two
names; with a name that was never renamed to the new one, it reports that the item is
not found. A done item keeps its checkout, so `meridian task-dir` and the `task` link
still name it. `work delete` returns the live executions to their ambient directory.
`work reopen` moves the directory back, and `work start` or `work switch` of a done
item reopens it.

A move never deletes either copy. If a directory exists in both places — an
interrupted operation, or a leftover — it is refused with both paths named, and
nothing is moved or deleted.

Every live execution, primary or spawn, has two stable symlinks under the runtime
root that keep moving targets out of the prompt and environment. Each points at a
link the work store keeps for the item (`work-items/<id>/work` and `task`), so a move
of the item needs no write to any session:

- `sessions/<chat>/work` (`MERIDIAN_ACTIVE_WORK_DIR`) is the work directory.
  `work start`, `work switch`, `work rename` and `work delete` repoint it, and a
  `work done` or `work reopen` moves the item under it; with no active item it
  points at the execution's ambient spawn work directory. Agents can write prompt
  files with that literal path and pass it to `--prompt-file` without resolving the
  work path again. The link follows the current item, so write a prompt after the
  final switch; a path saved before a switch still names the same link but reaches
  the new item.
- `sessions/<chat>/task` (`MERIDIAN_TASK_DIR`) is the source checkout: the execution's
  pinned checkout, else its item's checkout, else the project root. It follows
  `meridian task-dir`, `meridian work task-dir`, and a switch to an item with its own
  checkout, so the same literal path keeps reaching the current one. Three things
  pin a checkout to one execution, and `meridian task-dir clear` removes the pin: a
  launch's `--task-dir`; a launch from a directory outside the project, which counts
  as `--task-dir`; and the pin of the execution that launched it. A child of an
  execution that follows its item or the project root inherits no pin, so it follows
  `work task-dir` and `work switch` too.

An item's checkout is a path on the machine that set it, and the work store syncs to
other machines. On any other machine the item has no checkout: commands there run as if
none were set, and `meridian task-dir`, `work task-dir`, `work show`, `work start` and a
spawn print a one-line note naming the machine it is on (in `warning` with `--json`). An item set by a release before 0.29 says
nothing about its machine, and its path is used wherever it exists.

The chat in the path is the execution's own: a primary's entry chat (the one its
launch named, which survives a `/clear` rotation) and a spawn's own chat. A primary
launch names its links in the system prompt; a spawn names them in its first user
turn, so sibling spawns share one cached system prompt.

## Hooks

| Command | Description |
| ------- | ----------- |
| `meridian hooks list` | Show all registered hooks |
| `meridian hooks check` | Validate hook configuration |
| `meridian hooks run NAME` | Execute a hook manually, bypassing interval throttling |
| `meridian hooks run NAME --event EVENT` | Execute with a specific event context |

See [hooks.md](hooks.md) for event names, builtin hooks, and hook configuration schema.

## Context

| Command | Description |
| ------- | ----------- |
| `meridian context` | Show all resolved context paths |
| `meridian context work` | Print the absolute path for the `work` context |
| `meridian context kb` | Print the absolute path for the `kb` context |
| `meridian context work.archive` | Print the absolute path for the `work.archive` context |
| `meridian context NAME` | Print the absolute path for any configured named context |
| `meridian context --verbose` | Show source, path, and resolved details for each context |

```bash
meridian context           # show all resolved context paths
meridian context work      # print just the work path
meridian context strategy  # print a configured arbitrary context path
meridian context --verbose # show source and resolution details
```

Context paths can be backed by a local directory (default) or a remote Git repo (cloned and resolved at runtime). `work` and `kb` are built in; additional `[context.NAME]` tables are arbitrary named contexts. Configure in `meridian.toml`:

```toml
[context.work]
source = "git"
remote = "git@github.com:team/docs.git"
path   = "project/work"
archive = "project/archive/work"

[context.kb]
source = "git"
remote = "git@github.com:team/kb.git"
path   = "knowledge"

[context.strategy]
source = "git"
remote = "git@github.com:team/docs.git"
path   = "project/strategy"
```

See [configuration.md](configuration/context.md) for the full schema.

## Context Sync

`meridian-sync`, a daemon that ships with meridian-cli, keeps each git context's clone in
sync with its remote: it commits local edits, fetches, merges off the worktree and pushes.
A cross-machine launch from a work item asks it for one pass before sending the item and
its commit. The joining machine asks for a pass only when it lacks that commit; it then
checks again. A pass failure does not block the launch: it runs unattached and names the
failed machine and `--work SLUG` as the explicit override. `--from MACHINE/ID` is a pure
read, so it does not ask the source to sync. See [work precedence](#work-precedence).

It is the only thing that syncs; the `git-autosync` hook is gone. Turn it off for a context
with `autosync = false` ([context configuration](configuration/context.md)), or for the
machine with `meridian sync service uninstall`.

The first time a person runs `meridian` in a project with a git context, it installs the
daemon as a user service (a systemd user unit on Linux, a launchd agent on macOS) and
prints one line saying so. The service starts at login. It is never installed from an agent
session, from a dev install (a checkout run in place), or when `MERIDIAN_HOME` isn't the
default; those use `meridian sync service install` or `meridian sync run`. A launch also
restarts a stopped service. Without a service manager (a container, WSL without systemd),
run `meridian sync run` under whatever supervises processes there.

A stopped sync shows up where you look: `meridian` prints one line per stopped clone of the
project (and "daemon not running") before the harness starts, `meridian context` and
`meridian doctor` show it, and the daemon sends it through `meridian notify` once, when the
clone stops. Only notify settings in config files reach that notification: the service has
no `MERIDIAN_NOTIFY_*` variables from your shell.

On a merge conflict the clone stops and the daemon writes `SYNC-CONFLICT.md` into each
context directory of the clone. It is never committed, and goes away after the first
successful pass, or when the clone's autosync is turned off. Each context's `AGENTS.md` should say so, so an agent that finds the file
knows what to do (see [upgrading](upgrading.md)). `meridian sync now` on a conflicted clone
prints each conflicting file with both sides.

| Command | Purpose |
|---------|---------|
| `meridian sync run` | Run the daemon in the foreground. Exits 1 with `already running (pid N)` when one holds the lock; restarts itself after an upgrade. Stop with Ctrl-C |
| `meridian sync now [CONTEXT]` | Ask the daemon for a pass on this project's git contexts (or one by name), wait up to 60 s, print each clone's state; for a conflicted clone, each conflicting file with the local and remote content. Exits non-zero unless every clone ended `synced` |
| `meridian sync status` | The service, the daemon's liveness, and each clone's state (the contexts that name it) (`synced`, `retrying`, `stopped`, `pending`, `off`), the running step and since when, branch, ahead/behind, watch mode, last success, and the reason and fix when stopped. A daemon that isn't running, or a state file this meridian can't read, shows as `pending` with the cause in `note`. `--json` for scripts |
| `meridian sync service install` | Install the user service and start it; also repairs a missing unit, a moved install or a stopped daemon, and undoes `uninstall`. Works for any install and home (a non-default home gets its own service name) |
| `meridian sync service uninstall` | Stop and remove the user service and write `autosync/service.off`, so a later launch doesn't install it again |

A clone is `stopped` when its last pass conflicted or left the default branch, when passes
have failed for 15 minutes, or when its worker reported nothing for 15 minutes.

## Extensions

| Command | Description |
| ------- | ----------- |
| `meridian ext list` | List registered extensions grouped by namespace |
| `meridian ext show EXT_ID` | Show commands in one extension |
| `meridian ext commands` | List all extension commands; `--json` for stable agent output |
| `meridian ext run FQID` | Invoke an extension command in process |

`FQID` is `extension_id.command_id`, e.g. `meridian.mermaid.check`.

`ext list`, `ext show`, `ext commands`, and `ext run` do not require a separate
app server.

Common `ext run` flags:

| Flag | Description |
| ---- | ----------- |
| `--args JSON` | JSON object of args for the command (default `{}`) |
| `--work-id ID` | Work item context |
| `--spawn-id ID` | Spawn context |
| `--request-id ID` | Tracing request ID |
| `--json` | Output as JSON (alias for `--format json`) |

Exit codes for `ext run`: `1` = command or invocation error, `7` = invalid `--args`.

See [extensions.md](extensions.md) for the shared CLI and MCP contract.

## Notifications & Idle Sessions

### `meridian notify`

```text
meridian notify "<title>" ["<body>"] [--attach <path>]... [--no-email] [--priority 1..5] [--json]
```

Fires the `notify.manual` hook event, which the built-in `notify` hook delivers
through the configured push and email backends unless config routes it
elsewhere. The title is one line: what the human needs to decide or see. If the
first argument contains several lines, the first non-empty line becomes the
message in the title and the remaining lines are prepended to the
optional body. The title starts with the sender (tmux session, agent and harness),
followed by the message; the body ends with the sender and its current work item.
`--no-email` keeps it
off the email backends (`smtp`, `gmail`), however a route names them.

`--attach <path>` (repeatable) sends a file with it: email attaches every file
to the one message; ntfy, which carries one file per message, sends the text
and then each file as its own lower-priority message (the server must allow
attachments, and sets the size limit). Command hooks get the absolute paths in
`notification.attachments`. A missing or unreadable path fails with exit 2
before any route runs. Repeating paths that resolve to the same file sends that
file once. Email attachments are all-or-nothing: if the email provider rejects
one file (for example, for size), that email and its text fail together. If
ntfy accepts the text but rejects files, it still attempts every remaining file;
the route remains sent and warns with every failed file name, and the
notification text is not retried.

Results list one entry per route, named by its hook (`notify` for the default
route) plus its successful transports: text renders `notify (ntfy)`, while
`--json` has a `transports` list per route and adds the session `label`. A
failed route's error names the transports that failed. Exit 0 when something delivered, when every route
delivered nothing (backends `none`), or when no route ran (with the warning "no
notification route ran for notify.manual"); exit 1 when a route failed and none
delivered. No in-process retry.

### `meridian idle`

`idle` is an adapter-facing command group. Harness mods and launcher tasks use
it to report turn ends and user returns, and to ask core whether a due push or
cache warning should still be sent. Humans normally use only:

| Command | Description |
|---|---|
| `meridian idle status [--json]` | List open idle stretches and their stored schedules |
| `meridian idle mod-path` | Print the bundled Claude idle mod directory for an external-TUI opt-in |

The adapter subcommands are `config`, `arm`, `activity`, `return`,
`needs-permission`, `fire`, and `event`; run `meridian idle --help` for their
typed contract. `activity turn_active|waiting|idle` records the calling
primary's turn edge, or a wait on the person, for `spawn list`; it runs whatever the idle config says, and `arm`, a turn
end, records `idle` itself; its reply carries `activity_error` when that record
failed and the arm did not.
`fire warn` adds `remind: true` to an `act` answer when the adapter should ask
the model to record its state in the session's work item (`[idle] state_reminder`
on and a work item attached).
Outside-Meridian adapters must pass `--interactive` on every call. An explicit
spawn role stays disabled even with that flag. `config` always answers
`enabled`, `push_seconds`, `warn_minutes`, `keepwarm` and `keepwarm_pings` (the
resolved `[idle]` / `[harness.<harness>.idle]` values; only the Claude mod reads
the keepwarm pair, and only in an interactive primary session); it adds `reason`
when it answers `enabled: false`, and `ttl_seconds` when the harness has a TTL
for it to state.

See [configuration.md](configuration.md#notifications-and-idle-sessions) for
notification backends, [routing and extension channels](configuration.md#routing-and-extending-notifications), idle timers, how running work affects the push,
precedence, per-harness defaults, and the Claude opt-in command.

## Configuration & Diagnostics

| Command | Description |
| ------- | ----------- |
| `meridian init [--add SOURCE] [--link DIR]` | Initialize project config/runtime state; optional Mars package install/link setup |
| `meridian workspace init` | Create or update local `[workspace]` examples in `meridian.local.toml` |
| `meridian config show` | Show resolved configuration |
| `meridian config set KEY VALUE` | Set a config value |
| `meridian config get KEY` | Read a config value |
| `meridian config reset KEY` | Reset a config value to default |
| `meridian mars models list` | Inspect curated harness-model possibilities (human view) |
| `meridian mars models aliases --json` | Read the static alias inventory |
| `meridian mars models catalog --json` | Read raw models.dev catalog metadata |
| `meridian mars models refresh` | Force-refresh the models.dev cache |
| `meridian doctor` | Per-project diagnostics and orphan reconciliation (cheap, safe to run anywhere) |
| `meridian doctor --global` | Adds machine-wide committed-orphan and ad-hoc retention scans; must run from the root process (not inside a spawn) |
| `meridian doctor --prune` | Prune stale spawn artifacts and telemetry retention targets in the current project |
| `meridian doctor --prune --global` | Same as `--prune`, plus committed orphan roots and eligible ad-hoc runtime/context roots machine-wide |
| `meridian serve` | Start the MCP server |

`meridian doctor` scans for four categories of stale state and reports them as distinct warning codes:

| Warning code | What it means |
| ------------ | ------------- |
| `stale_spawn_artifacts` | Spawn artifact directories for completed spawns past the retention window |
| `stale_telemetry_segments` | Current-project telemetry segments that would be pruned by retention cleanup because they are expired or because total telemetry size exceeds the cap |
| `stale_orphan_project_dirs` | Project state directories with no matching live project (`--global` only) |
| `stale_adhoc_project_dirs` | Quiescent `adhoc.*` roots past their user-scope retention window (`--global` only); each row includes its reason and source path |

Local `--prune` removes stale spawn artifacts and telemetry segments selected by
current-project retention cleanup. Global pruning also removes committed orphan
roots and eligible ad-hoc roots with their matching `context/` directories.

## Telemetry

Meridian writes structured telemetry events to per-process JSONL segment files.
Segments live under the project's runtime directory:

```
<project_runtime_root>/telemetry/<owner>.<pid>-<seq>.jsonl
```

The `<owner>` component is the logical writer (`cli`, `chat`, or a spawn ID).
`<pid>` is the OS process ID. `<seq>` is a per-process rotation counter. You
see these filenames in `status` output.

| Command | Description |
| ------- | ----------- |
| `meridian telemetry tail` | Live-stream telemetry events from the current project |
| `meridian telemetry query` | Print historical events from the current project as JSON lines |
| `meridian telemetry status` | Show segment health, active writers, and storage size |

Common flags available on `tail`, `query`, and `status`:

| Flag | Description |
| ---- | ----------- |
| `--global` | Read from all projects instead of just the current one |

Additional `query` flags:

| Flag | Description |
| ---- | ----------- |
| `--since DURATION` | Only include events newer than a duration, e.g. `1h`, `30m` |
| `--limit N` | Cap output at N events |

Filtering flags available on `tail` and `query`:

| Flag | Description |
| ---- | ----------- |
| `--domain DOMAIN` | Filter by telemetry domain |
| `--spawn ID` | Filter by spawn ID |
| `--chat ID` | Filter by chat ID |
| `--work ID` | Filter by work item ID |

**Cross-project queries.** Use `--global` to aggregate across every project under
`~/.meridian/projects/`. This is the only way to reach telemetry from projects
other than the one you're currently inside.

```bash
meridian telemetry tail --global                     # stream all projects
meridian telemetry query --global --since 1h         # last hour across all projects
meridian telemetry status --global                   # storage summary for all projects
```

**Legacy segments.** Segments written by versions prior to the per-project
storage change live at `~/.meridian/telemetry/`. They are read-only (nothing
writes there anymore), visible via `--global`, and age out automatically through
the normal retention policy (7 days / 100 MB). `status` reports a legacy count
when any remain.

**Rootless processes.** The MCP stdio server runs without a project root and
cannot write to a project telemetry directory. It emits telemetry to stderr
only. Those events are not visible through `tail`, `query`, or `status`.

## Package Management (mars)

| Command | Description |
| ------- | ----------- |
| `meridian mars init [--link DIR]` | Initialize mars project (`mars.toml`) and optionally create the initial link target in the same command |
| `meridian mars add SOURCE` | Add an agent/skill package source |
| `meridian mars remove NAME` | Remove a dependency and prune its installed items |
| `meridian mars sync` | Compile packages and your user-level items into `.mars/`; materialize configured harness targets. Passes Meridian's bundle as `--provided-root meridian@<version>=<dir>`, so `.agy` gets Meridian's skills; every other command that syncs (`add`, `link`, `upgrade`, …) passes it too. Keeps each dependency at its locked version and names the ones with a newer release; `upgrade` moves them |
| `meridian mars link DIR` | Link compiled output into a harness tool directory |
| `meridian mars unlink DIR` | Remove a link target |
| `meridian mars list` | Show installed agents, skills, and bootstrap docs by name and description |
| `meridian mars upgrade [NAME]` | Move dependencies to their newest compatible release and sync. The only command that does |
| `meridian mars check [PATH]` | Validate a package's schema, structure, and plugin output |
| `meridian mars repair` | Rebuild managed state from config and dependencies |
| `meridian mars doctor` | Check for drift and integrity issues |

`meridian mars --user <command>` runs a command against your Mars user level (forwarded as
`mars --user`; needs Mars 0.41.0 or newer). Without `--user` or `--root`, Mars runs in the
working directory and chooses the root from Meridian's project (as `--root` when the working
directory is outside it): the nearest `mars.toml`, and for lookups the user level when there is
none. See [Mars configuration](configuration/mars.md#user-packages-and-bare-directories).

Mars also has `adopt`, `override`, `rename`, `resolve`, `outdated`, `why`, `cache`,
`version`, `build`, `validate`, `export`, `agents`, and `skills`; run `meridian mars <command> --help`, or read Mars's
[CLI reference](https://github.com/meridian-flow/mars-agents/blob/main/docs/cli/commands.md).
The `models` commands are under
[Configuration & Diagnostics](#configuration--diagnostics).

Mars config (`mars.toml`, plus local Mars overlays) owns package dependencies,
targets, model aliases/catalog settings, project routing defaults
(`default_model`, `default_harness`), and `[agents.<name>]` runtime overlays.
Meridian config (`meridian.toml`, `meridian.local.toml`, and user config) owns
CLI/runtime behavior such as timeouts, output, state, work/context/workspace,
hooks, harness defaults, and primary-session defaults.

`meridian init` (no setup flags) bootstraps Meridian config/runtime only.

`meridian init --add ...` runs setup flow:
- initializes Mars when `mars.toml` is missing
- installs package sources
- links requested targets (or package-declared defaults)
- applies package-declared `primary.agent` when config is unset

`meridian init --link DIR` without `--add` is still a top-level convenience path:
- without `mars.toml`, it shells through `meridian mars init --link DIR`
- with `mars.toml`, it shells through `meridian mars link DIR`

Both run `mars init` before writing `meridian.toml`. Mars refuses your home directory, which
is never a project, so init leaves home unchanged and prints Mars's message pointing at
`meridian mars --user add`. Any Mars error during init is printed before it exits with Mars's
code.

`meridian bootstrap --add ... --link ...` runs this same setup flow, then launches a guided bootstrap primary session.

Meridian CLI processes default `MERIDIAN_MANAGED=1` in their environment, while preserving an explicit outer override. Mars uses this signal to suppress native agent emission to harness directories — agents are read by Meridian from `.mars/agents/`, not duplicated into `.claude/agents/` etc. `[settings.meridian.agent_copy] harnesses = ["claude"]` is the selective override when `.claude` is an effective managed target; it materializes qualifying Claude-native copies even under managed mode or `agent_emission = "never"`.

Meridian never launches `agy`, so managed mode alone would still have Mars write `.agy/agents/`. `meridian mars` also sets `MERIDIAN_DELIVERS_AGENTS=agy` while agy's custom-agent setting is off (the default): Meridian's plugin delivers agy's profiles itself, so Mars writes no agy agent files and removes the ones it wrote. Only the subcommands that write get it, so a malformed config never breaks `meridian mars models` and the other read-only ones. See [antigravity.md](antigravity.md#the-profile-without---agent).

In Claude launches, native `Agent()` follows that same boundary: generic `Agent` is allowed only when Mars installed at least one agent into `.claude` (`mars agents list` reports it from the last sync, whatever caused it: `agent_copy` in any Mars config layer, `agent_emission = "always"`, or a bare `mars sync` run outside Meridian). Without it, use `meridian spawn`. Claude built-ins (`Explore`, `Plan`, `General-purpose` / `general-purpose`) stay denied.

Headless Claude spawns are allowed by default. To prevent `meridian spawn -a <agent>` from launching them, set:

```toml
[spawn]
deny_headless_harnesses = ["claude"]
```

That blocks spawn routes after model/profile resolution selects Claude, while
leaving primary Claude launches available.

See [agent-profiles.md](agent-profiles.md) for the agent profile format including `model-policies`, `no-fallback`, and `mode`. Profile `fanout` and `fallback-order` are gone in schema v1 (dropped from pre-v1 content, an error in `schema = 1` packages); use `model-policies` list order + `no-fallback: true`, and [`[settings.meridian.fanout]`](configuration/mars.md#fan-out-agent-routing) for fan-out agents.

### Bundled Meridian skills

`meridian skills list` shows the operational skills shipped with Meridian.
`meridian skills NAME [RESOURCE-PATH]` reads one. Both read the installed Meridian package
only: they run no Mars command and never create or update `.mars/`, in a project or not. The
rendered skill's `Files:` line names that package directory. Unknown names are rejected.

## Spawn Statuses

| Status | Meaning |
| ------ | ------- |
| `running` | The spawn exists and its runner holds it; set when the row is created |
| `succeeded` | Completed successfully |
| `failed` | Completed with an error |
| `cancelled` | Cancelled before or during execution |
| `timed_out` | Exceeded its runtime budget |

`running` is the one active (in-flight) status for new spawns. `queued` and `finalizing` are not listable filters: spawns written by older builds can still show them, but `--status queued`, `--status finalizing` and `--view queued` fail as unsupported. `spawn cancel` reports a cancellation that did not finish within about 6 seconds as still finalizing.

## Spawn References

Every spawn command (`show`, `status`, `children`, `wait`, `cancel`, `done`, `rearm`,
`report`, `message`) takes a spawn ID (`p123`), a chat ID (`c123`) or a raw harness
session ID. A chat or raw ID names the run live in that chat now (a native `/resume`
takeover is followed on a best-effort basis), else the spawn that ran it. `spawn
cancel` on a primary still needs `--force`. A ref that names nothing fails with one
not-found error.

Every spawn command above, `--continue`, `--fork`, `--fork-fresh`, `--from`,
`session log`/`export`/`search` and `session repair` also accept symbolic references.
`meridian message` is the exception and refuses them, because they name finished spawns:

| Reference | Resolves to |
| --------- | ----------- |
| `@latest` | Most recently created spawn |
| `@last-failed` | Most recent spawn with status `failed` |
| `@last-completed` | Most recent spawn with status `succeeded` |
