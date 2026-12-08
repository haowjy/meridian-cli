# Command reference

One row per command and subcommand. Flags stay in `-h`: run `meridian COMMAND -h` for them. Each
section names the page that teaches the task; this page holds the tables and output shapes a script
reads. Statuses, spawn references (`@latest` and the others) and exit codes are in
[Delegating work](../spawning.md), and config keys are in [Configuration](configuration.md).

## Global options and choosing a project

| Option | Does |
| --- | --- |
| `-C, --directory PATH` | Run in the project at that path, as `git -C` does |
| `--project ID` | Run in the project with that ID, as `-C <the folder this machine holds it in>` would |
| `--machine NAME` | Run the command on a saved machine as if typed there ([Messaging](../messaging.md)). Goes after the command words, but before `mars` (`meridian --machine NAME mars list`) |

```bash
meridian work list --project mellow-hollow-brood
meridian spawn list --project mellow-hollow-brood --machine jimyao-homebox
```

`--project` and `-C` together are a usage error. How Meridian finds the folder of a project, what
it does with two clones, and how an ID issued before 0.28 behaves in another project (with the
table of what each command does then) is in [Messaging](../messaging.md).

## Statuslines

Teaching: [Harness statuslines](../statusline.md).

| Command | Does |
| --- | --- |
| `meridian statusline` | Preview and edit the layout in a terminal; show status elsewhere |
| `meridian statusline status` | Show the segment list and setup for each harness |
| `meridian statusline install [--harness HARNESS]` | Install for Claude Code, agy, Pi, or all detected harnesses |
| `meridian statusline uninstall [--harness HARNESS]` | Restore the previous entry or remove Meridian's statusline |
| `meridian statusline render --harness claude\|agy` | Render one line from a harness's JSON payload on stdin |

## Launching a primary session

Teaching: [Getting started](../getting-started.md), [Delegating work](../spawning.md),
[Harnesses](../harnesses.md).

| Command | Does |
| --- | --- |
| `meridian` | Launch the primary agent session with startup context, including the installed agent catalog |
| `meridian claude`, `codex`, `opencode`, `pi` | Launch the primary on that harness |
| `meridian agy [-m MODEL] [-a AGENT] [-p TEXT] [-- AGY_ARGS]` | Start Antigravity in your terminal; its plugin registers the session. `meridian agy --continue c12` resumes it. Requires a terminal; use `--dry-run` for a preview |

| `meridian --continue REF` | Resume a prior primary session from a chat (`c123`), spawn (`p123`) or raw harness session ID. Bare `--continue` opens `session browse` |
| `meridian --fork [REF]` | New primary session forked from `REF`, keeping its agent, model and skills unless `-a`, `-m` or `--skills` makes it a fresh fork |
| `meridian --fork-fresh [REF]` | Fork and allow `-m` and `-a` to change them |
| `meridian --from [REF]` | Fresh primary session with `REF`'s context as reference material only (`<machine>/<id>` reads a saved machine's session) |
| `meridian --task-dir PATH` | Override the task directory for this launch only. Rejected with `--continue`; use `--fork --task-dir` |
| `meridian bootstrap [--add SOURCE] [--link DIR]` | Primary session with the installed bootstrap docs injected. Takes the primary launch flags; `--add` and `--link` run the `init` setup first and can't combine with `--dry-run` |
| `meridian init [--add SOURCE] [--link DIR]` | Initialize the project (writes `meridian.toml` with its ID) and optionally install and link a Mars package |

`meridian spawn -m neon -p "reply OK"` routes to agy headless. It supports profiles,
messages, reports, usage, resume, cancellation and background-child wake-up like other spawns.

A primary launch exits with the status Meridian recorded for the session (the harness's exit
code; `128+N` for a signal). Exit codes: [Delegating work](../spawning.md).

## Spawns

Teaching: [Delegating work](../spawning.md). Statuses, references (`@latest`, `@last-failed`,
`@last-completed`) and exit codes are defined there.

| Command | Does |
| --- | --- |
| `meridian spawn -a AGENT -p "task"` | Delegate work to a routed agent; detaches by default. `--prompt-file`, `--bg`, `--dry-run`, `-m`, `-f`, `--work`, `--task-dir`, `--desc` |
| `meridian spawn --continue ID -p "more"` | Resume a spawn with new input; a prompt is required |
| `meridian spawn --fork [REF]`, `--fork-fresh [REF]`, `--from [REF]` | Fork (identity kept or changeable) or start fresh with prior context, as for a primary |
| `meridian spawn list` | Running and recently finished spawns |
| `meridian spawn show ID` | One spawn's status and report |
| `meridian spawn status ID` | Status summary; `--full` adds the report |
| `meridian spawn wait [ID...]` | Block until the spawns finish; with no ID, wait for this session's running descendants |
| `meridian spawn collect` | Collect unconsumed background spawn results |
| `meridian spawn children [ID]` | Direct children of a spawn (default: this one) |
| `meridian spawn tree [REF] [--work SLUG] [--depth N\|all] [--all-skills]` | A primary and the spawns under it (default: this session's primary), deeper levels counted as `(+N nested)`; `--work` alone shows every primary the item's spawns ran under. See [See what a session spawned](../spawning.md#see-what-a-session-spawned) |
| `meridian spawn trace [IDS...] [--work SLUG] [--checkout PATH]` | The current work item's spawns as Markdown for a pull request comment, grouped under the primary that ran them; labels come only from `--goal` or `--desc`, never prompt text. `IDS` traces exactly those spawns and their descendants |
| `meridian spawn subagents [NAME]` | Recommendations for a spawning session (its declared list or the built-ins) and what each runs on; `NAME` shows one; `--all` lists every installed agent (an error with a `NAME`) |
| `meridian spawn cancel ID` | Cancel a running spawn (`--force` for a primary); inside a session, only itself or its descendants |
| `meridian spawn cancel-all` | Cancel running descendants without cancelling the caller; `--work SLUG`, `--include-primaries`, terminal-only `--include-others` |
| `meridian spawn done [ID]` | Inside a child: close when its turn ends |
| `meridian spawn rearm --reason "..." [ID]` | Inside a child: stay open; `--long`, `--reason-file PATH` |
| `meridian spawn stats [REF] [--session REF] [--flat]` | Totals (runs, successes, failures, cost, duration) for a spawn and its descendants, or with no `REF` the whole project; `--session` counts only one chat's runs. Each reference reads its own project; an unknown one is `not_found` |
| `meridian spawn report show ID` | One spawn's report |
| `meridian spawn report search "query" [--spawn REF]` | Search all spawn reports, or one spawn's; inside a spawn with no `--spawn`, its own. `--spawn <machine>/<id>` runs on that machine |
| `meridian spawn message ADDRESS --message TEXT` | Deprecated name of `meridian message`; removed in 0.31.0 |

`spawn list` filters: `--view` (`active` default, `recent`, `all`, `running`, `completed`,
`failed`, `cancelled`, `timed_out`), `--status`, `--failed`, `--model`, `--profile NAME`,
`--primary`, `--work SLUG|current`, `--limit N` (default 20), `--all` (same as `--view all`, with
a default limit of 5). `--global` lists the running sessions of every project on this machine, each
row with its `project_root`, `project_id` and `project_name`; it finds projects by their held
lifetime lock and also opens the project of every ID issued in the last two minutes, has no
default `--limit`, and takes no `--all`, `--status`, `--view`, `--failed` or `--work` (history is
`session search --global`).

### Spawn output

| Mode | Output |
| --- | --- |
| Default | Compact text: status line, report body, `Transcript: meridian session log <id>` |
| `--metadata` | Adds model, cost, tokens, duration and report path |
| `--verbose` | Debug and runtime internals |
| `--no-full` | Status line only; no report body |
| `--format json` | Structured JSON with the report body and transcript command |
| `--bg` | The spawn ID and how to wait |

`spawn show` and `spawn status` print a moderate summary: status, model, duration and the
failure context. They also print `Agent:` (the spawn's profile) and `Work:` (the work item the
chat is attached to now, which `work start` or `switch` may have changed since launch), each
omitted when empty; JSON carries `agent` and `work_id`. A `failed` or `timed_out` spawn that ran an
agent also gets one line wherever its failure shows (`spawn show`, `spawn wait`, the wake and
`spawn collect` text): `If the model or its harness is the problem (quota, outage, sign-in, won't
start): meridian spawn subagents <agent>`. Meridian records no "finished its first turn" fact, so
the line shows on every such failure and its wording says when it applies. JSON carries it as
`failure_pointer`, apart from `failure_reason`. Success, cancel and a spawn with no agent get
none, and so does a spawn that failed before it started for any reason but finding no model to run
it on: an agent that isn't installed, or a session that may not spawn.

Inside a spawn, printing a non-empty terminal report through `spawn show`, `spawn status --full` or
`spawn report show` consumes its pending completion notice, and `spawn cancel` consumes an outcome
it reports as `cancelled`. `--no-observe` on any of them leaves the result owed. Piped or
redirected output still counts as shown, so use `--no-observe` when another process, UI or file
is the real recipient. A call directed through `-C` to another project, or a bare ID that names a
session in another project, never observes: the caller's ID means nothing there, so no
observation, wait pin or owed result is recorded.

`spawn wait` with no ID returns up to 32 unconsumed finished background children as lookup headers
(the `spawn show ID` command is in each). In structured output the targets it blocked on are in
`spawns`, the finished-but-owed ones in `owed_spawns` (without `report_body`, even with `--full`),
and children that appeared while it waited in `since_started_spawns`; those last are advisory and
change no count, fail-fast, observation or exit code.

### JSON fields

`spawn list --json` and `spawn children --json` rows carry `desc` (the label: `--goal`, else
`--desc`, else the prompt's first heading or line), `agent` (the profile), `work_id` (the
spawn's chat's current work item, as `spawn show` reports it) and `idle`. A running primary's row
(and `spawn show --json`) also carries `activity`:

| `activity` | Meaning |
| --- | --- |
| `turn_active` | The harness is in a turn, however it started (a typed prompt, a wake, a peer message, a task notification) |
| `waiting` | The agent can't go on until the person answers an approval or a question it raised (Pi, Claude, Codex and OpenCode; on Claude, Codex and OpenCode a background subagent's question counts between turns too) |
| `idle` | Between turns |
| `starting`, `finalizing` | Around a launch |
| `unknown` | The harness has reported nothing yet, or an older build launched the session. A row reading `unknown` gets no mid-turn check |

`idle` is `null` unless the spawn is active, its harness session has an open idle stretch, and the
harness reports `idle` or nothing; otherwise it is `{"since", "warm_until", "ttl_estimated"}`,
ISO-8601 UTC. The stretch opens when a user-loop turn ends and closes when the next one starts.
Injected turns (wakes, task notifications, peer messages, keepwarm) don't close it, so `since`
can be older than the latest model call and `warm_until` then understates the warm cache.
`warm_until` is `since` plus the sensed TTL, or the harness default with `ttl_estimated: true`;
`session browse --plain --json` uses the same rule for `cache_deadline`. It is read from the same
state as `idle status`, keyed by the row's own harness session. Whether a session is waiting on
its user isn't recorded, so the row has no field for it.

`spawn show`, `status` and `wait` JSON always carry the chat identity: `chat_id` (the entry
chat), `continue_chat_id` (the chat the run is in now: the one a live or verified-exit
observation published, such as after an in-process `/clear`; otherwise the entry chat) and
`run_boundary` (`null` when absent). The native harness session ID is not in JSON;
`spawn show --verbose` prints it for primaries. Primary-session metadata from `primary_meta.json`
(`kind`, `activity`, `managed_backend`, `backend_pid`, `tui_pid`, `backend_port`,
`session_config_dir`) is in `spawn show --verbose` and structured JSON, not default text.

## Sessions and history

Teaching: [Delegating work](../spawning.md) (reading transcripts), [Troubleshooting](../troubleshooting.md)
(repair and relocate).

| Command | Does |
| --- | --- |
| `meridian session browse [--status active\|archived] [--sort updated\|created]` | Browse sessions (Space opens a transcript, `l` the fork and `--from` lineage, Tab the Status and Sort filters); `/` searches the bound native transcripts of the rows the Status view shows, never ZIP contents |
| `meridian session log REF` | Read a chat, spawn, harness session or ZIP-backed history UUID, about 8 KB a page; `--tail`, `--around`, `--from`, `--before`, `--limit`, `--segment`, `--user`, `--tools`, `--no-truncate`, `--full`, `--raw`, `--file` ([Read a transcript](../spawning.md#read-a-transcript)) |
| `meridian session search "query" [REF]` | Search one session or a corpus (`--workspace`, `--global`, `--work`); includes bound archived chats, never runner history |
| `meridian session export REF` | A full transcript as clean markdown, after a triage block: state, the continue or fork and `--from` commands, the terminal and its attach command, the first ask and the last answer ([Decide whether to continue a session](../spawning.md#decide-whether-to-continue-a-session)) |
| `meridian dashboard [--port N] [--open]` | Serve a read-only web page on 127.0.0.1 of open work items across projects, their sessions, spawn trees, transcripts, work files and reports; runs until Ctrl+C. See [The dashboard](../dashboard.md) |
| `meridian session index status` | Metadata and native-search coverage, without rebuilding or indexing; native-search coverage is left out while the history index isn't `current` |
| `meridian session index rebuild [--reset] [--metadata-only]` | Rebuild discovery metadata and native search from authoritative files and available ZIPs; `--reset` repairs dirty-source coordination; `--metadata-only` skips the native-search rebuild |
| `meridian session archive REF... --destination PATH` | Plan retention of selected histories; `--apply` verifies and reclaims loose copies |
| `meridian session archive --eligible --destination PATH` | Plan retention by last activity (`--after-days`, default 30; `--apply`) |
| `meridian session archive --prune-runner-history [--apply] [--after-days N]` | Prune redundant runner-stream files (dry run unless `--apply`; age defaults to 14 days) |
| `meridian session archive --list` | The current and snapshot ZIPs and their registered locations |
| `meridian session import ZIP` | Select a verified transferred ZIP snapshot for direct reads |
| `meridian session restore REF... --archive ZIP_OR_UUID` | Restore only the selected histories with fresh inert local aliases; the ZIP is kept |
| `meridian session repair REF` | Read-only. For an unbound chat (`c123`, its spawn `p123`, a raw harness session ID, or a symbolic reference), lists candidate native session files with evidence and the exact bind command; for a bound chat, shows its binding |
| `meridian session repair REF --native PATH [--force]` | Bind an unbound chat to that native session file after validation; `--force` accepts a cwd mismatch or a start outside the chat's time window |
| `meridian session relocate --from OLD --to NEW [--dry-run]` | After a project directory moved (`OLD` no longer exists): rewrite every chat's recorded paths under `OLD` to `NEW`, plus spawn rows, work items and `task` links, and update each harness's own record of the directory. Refused while `OLD` exists |
| `meridian session relocate REF [--from OLD] [--to DIR] [--native PATH] [--dry-run]` | Move one chat (and chats sharing its native session) to `DIR`, default the current project; works while `OLD` still exists. `REF` is a chat ID, or a spawn ID or selector for the chat that spawn continues in; a chat of another project is refused with the `-C` command to run. `--native` (Claude only) picks the transcript file to link |

`session repair` never rebinds a bound chat: only `session relocate` changes recorded paths.
`repair --native` refuses a bound chat, a file that is not a valid native session for the chat's
harness, and a session already bound to another chat. Candidate listing covers Pi (the chat's
spawn session dir; the shared root for primaries) and Claude (the recorded project store); for
Codex and OpenCode pass `--native`. An OpenCode database holds many sessions, so it binds only a
chat that already records its session ID.

`session relocate` prints its plan (one `old -> new` header, then per chat the path fields that
move and the harness-side change) and an undo line, and refuses chats that are running. It changes
only paths: Claude gets links to the transcript in the new project's store; OpenCode's session
directory changes through its own `POST /api/session/<id>/move` (one short-lived `opencode
serve`); Pi's transcript header `cwd` is rewritten in place (first line only) and, when it is in
Pi's folder for the old project, the new project's Pi folder gets a link to it; Codex needs
nothing. Transcripts are never moved, deleted or truncated. It appends one `relocate` row per chat
to the session journal; rerun the same command to finish after a crash. `--continue` from a moved
project stops before launch and prints the relocate command (`--dry-run` exits 1 with it too; on a
terminal it offers to run it). `spawn --continue` stops with the command; `session log`, `export`
and `search` print it only when the transcript is unreadable and the recorded directory is gone.

### History retention and archive

`[history.archive]` controls optional ZIP retention, not the UI visibility archive or stale-state
pruning. Keys and environment variables are in [Configuration](configuration.md#history-zip-retention).
Automation is off by default:

```toml
[history.archive]
automatic = true
after_days = 30
destination = "/mnt/history/meridian"
interval_hours = 24
max_records = 256
max_uncompressed_bytes = 1073741824
```

Use a writable local or mounted destination that supports POSIX file locks, hard-link publication
and fsync. Unsupported publication fails without reclaiming loose history. Automation runs a
finite maintenance pass after a primary stops, at the configured interval, with the same
eligibility and verification as manual archiving. Active records and dependencies are protected.
Published ZIPs are never expired or deleted automatically.

```sh
meridian session archive --list
meridian session archive --eligible --destination /mnt/history/meridian
meridian session archive --eligible --apply --destination /mnt/history/meridian
meridian session archive p123 --apply --destination /mnt/history/meridian
```

Without `--apply`, archive is a dry run: it copies nothing and lists the records whose native
transcripts `--apply` would capture. `--eligible` applies the age threshold to last activity;
explicit references (spawn IDs, chat IDs, history UUIDs) select records without the threshold but
cannot override activity or dependency protections. A pass takes at most 256 records or about
1 GiB (one oversized record may occupy its own ZIP); repeat eligible passes for a larger backlog.
`--apply` copies each exact, inactive native source into a verified snapshot before final
selection. Every ZIP is verified against both source selection and member bytes before originals
are removed; changed sources keep their loose copy. An interrupted removal leaves the verified ZIP
readable. A failure may leave a private partial ZIP or restore stage, which is not a published
archive and no reason to delete source history.

**Runner streams.** Older builds wrote runner `history.jsonl` files beside native conversations.
`--prune-runner-history` deletes only those retired streams (`history.jsonl` and
`last-observed-event.json`, attempt copies included) for terminal spawns with resolvable exact
native transcripts; skipped rows report why. It never touches native transcripts, session
authority, reports or lifecycle state, and never runs automatically. Claude deletes its own
transcripts older than `cleanupPeriodDays` (default 30) whether or not you prune; such a chat then
reads as `native_transcript_missing`. To keep them, raise that setting or archive them
([Upgrading](../upgrading.md)).

**Read, transfer and restore.**

```sh
meridian session import /mnt/history/meridian/meridian-history-UUID.zip
meridian session log HISTORY_UUID
meridian session search "phrase"
meridian session browse --status archived
meridian session restore HISTORY_UUID --archive /mnt/history/meridian/meridian-history-UUID.zip
```

`import` selects a verified ZIP for direct reads without extracting it; run it again after moving
a ZIP to update its locator. Rebuild and automatic recovery find orphan ZIPs as snapshot-only
metadata, and `archive --list` shows them with the selected ones. Loose authority wins while it
exists; offline content can use an equivalent verified copy but never falls back silently to an
older, different snapshot. `restore` accepts a path or a known archive UUID, selects only the
requested histories, keeps the ZIP, and assigns new local aliases, printed beside each history
UUID; `browse` labels these rows historical. Restored state is historical: foreign processes,
leases and harness continuation identifiers cannot become live. Repeating a restore is safe;
conflicting changed content or session metadata is rejected, not overwritten.

Search answers complete when its scope is one session, or up to 100 sessions in one runtime root
such as a work item (`--work`) or a small project. A search of one session reads it directly; a
search of up to 100 reads the sessions the search index lacks for up to 10 seconds before it
answers, and indexes them for the next search. A larger corpus, or a search across runtime roots
(`--workspace`, `--global`), indexes what it can within a few seconds, newest sessions first, and
reports the rest as pending. Sessions whose transcript is gone come last, so they don't use the
budget while newer ones wait. When a search stops at its time limit, it prints a line saying so.
When every pending session is in one project and no runtime root was skipped, the line names the
rebuild that indexes them:

```text
Searched 854/7145 sources (incomplete: 6291 pending; 100-hit limit reached; raise it with --limit).
Stopped at the time limit. Run `meridian session index rebuild` to index the rest, or narrow the search with a REF or --work.
```

A rebuild indexes one project, so when the search missed sessions in several roots, the line
leaves the project to you. Sessions in a root it never reached are not in the total:

```text
Searched 854/7145 sources (incomplete: 6291 pending; 340 runtime roots not searched; 100-hit limit reached; raise it with --limit).
Stopped at the time limit. Narrow the search with a REF or --work, or index a project with `meridian session index rebuild -C <project>`.
```

No match then says nothing about the sessions it didn't reach. Run the rebuild once to index
every session in a project, or search one session by reference or a work item with `--work`. A
root whose history index is first being built takes up to 60 seconds. A corpus search prints the 100
newest matches and a session search every match; `--limit N` sets the number for either, and
says when there were more. Common words can fill the 100 with the newest sessions. Corpus
`session search` includes bound archived chats whose native file is still on disk; ZIP snapshots
are left out and reported as a warning (search one by reference:
`session search "phrase" HISTORY_UUID`). Coverage warnings and unavailable
sources are reported with the results and never turn confirmed matches into false negatives.

`session browse` reads no transcript while you move through the list. Space opens a detail view
that reads and parses the selected chat's transcript once, off the UI thread; it reloads only when
the chat's session generation changes. A ZIP-only transcript is read from the archive, and reading
never restores it. Pi logs show recorded append order, including messages from earlier branches;
compactions start segments with their recorded summaries, and branch summaries and parent changes
appear as annotations. They do not reconstruct Pi's active prompt context, and unsupported
material is reported as incomplete rendering.

## Messages, inbox and machines

Teaching: [Messaging](../messaging.md).

| Command | Does |
| --- | --- |
| `meridian message ADDRESS "text" [-C REPO]` | Send to a running session (spawn or chat ID, `<machine>/<id>`), a person (`@name`) or the inbox (`inbox`, `<machine>/inbox`). `--wake` delivers to a cold session; text `-` reads stdin. `--prompt-file PATH` sends the file's text instead of the text argument. Put `-C` after the address |
| `meridian message inbox "text"` | File a message in this machine's inbox and print its ID; `--reply-to`, `--via-program`, `--via-ref`, `--via-sender`, `--project-id` |
| `meridian inbox list [--taken] [--all]` | Waiting messages, oldest first |
| `meridian inbox read ID [--all]` | Print one message and the command that answers it; changes nothing |
| `meridian inbox take ID [--all]` | Claim the message, then print it |
| `meridian inbox release ID` | Give a claim back |
| `meridian inbox offer ID SESSION` | Send a running primary a fixed notice that the message looks like its own |
| `meridian machine add TARGET` | Save the machine at an SSH target; `--yes`, `--json` |
| `meridian machine list` | The saved machines: name, target, ID, former names |
| `meridian machine remove NAME` | Forget one; nothing changes on that machine |
| `meridian machine status [NAME]` | One call to each machine: its Meridian version and the harnesses on its `PATH`; exits 1 if any call failed |
| `meridian machine name` | This machine's name; `--json` prints `{"name", "id", "was", "harnesses"}` |
| `meridian machine rename NEW` | Rename this machine (`[a-z][a-z0-9-]{0,62}`, not `inbox`, not shaped like `p123` or `c123`) |

`--json` on `message` prints one line for every outcome, and the exit status is 0 exactly when
`ok` is true:

```json
{"ok": true, "address": "c20391", "spawn_id": "p20417", "chat_id": "c20391", "delivery": "posted", "note": "..."}
{"ok": false, "address": "c20391", "spawn_id": "p20417", "error": {"kind": "not_running", "text": "..."}}
```

`error.kind` is one of `usage`, `not_found`, `ambiguous`, `cold`, `not_running`, `no_route`,
`too_large`, `sandboxed`, `refused`, `version`, `unreachable`, `auth`, `host_key`,
`maybe_delivered`, `failed`. **Only `maybe_delivered` means the message may have arrived;** with
any other kind nothing was sent, so sending again is safe. An error raised before the command runs
(a missing address, an unknown option) prints the same object with kind `usage`. A session started
by a build older than 0.28 answers a failure with no kind, which reads as `maybe_delivered` until
the session restarts.

The inbox commands print one object per outcome in `--json`, with the same exit rule:

```json
{"ok": true, "messages": [{"id": "m412", "received": "2026-11-26T21:04:11Z", "from": {"kind": "terminal", "machine": "homebox", "machine_id": "9f2c41d07a3e"}, "project": "mellow-hollow-brood", "via": {"program": "meridian-comms", "ref": "C1/1731.0002", "sender": "alice"}, "size": 312, "preview": "…", "offered": [{"to": "c20417", "at": "…"}]}]}
{"ok": true, "id": "m412", "received": "…", "from": {…}, "text": "…", "size": 312, "taken": {"by": {"kind": "session", "machine": "homebox", "machine_id": "9f2c41d07a3e", "id": "c20417"}, "at": "…"}, "offered": [], "reply_to": "homebox/c20417", "reply_command": "meridian message homebox/c20417 \"…\""}
{"ok": true, "id": "m412", "to": {"spawn_id": "p20417", "chat_id": "c20417"}, "delivery": "posted"}
{"ok": false, "error": {"kind": "taken", "text": "m412 is taken by homebox/c20417 since …"}}
```

The first line is `list`, the second `read` and `take` (`taken` is `null` for a waiting message,
`reply_command` is `null` when there is no reply address), the third `offer`; `release` prints
`{"ok": true, "id": "m412"}` and filing prints `{"ok": true, "address": "inbox", "delivery":
"inbox", "message": "m412"}`. With `--taken`, each message also has `taken` and `taker_running`
(`true`, `false`, or `null` when it can't be told). In `from` and `by`, `machine_id` is the machine
and `machine` the name it had when the message was filed or taken; one filed or taken by an
earlier build has only the name. With `--machine`, a failure also has `"machine"`, and an `offer`
to a session on another machine has `"machine"` in `to`. Inbox error kinds: `not_found`,
`ambiguous`, `taken`, `refused` (the caller's role or project doesn't allow it), `not_running`,
`cold`, `no_route`, `maybe_delivered` (an offer's notice may have arrived; nothing was recorded,
repeat it), `usage`, `version`, `sandboxed`, `failed`. An error whose kind this Meridian doesn't
know reads as `maybe_delivered` for `take`, `release` and `offer`; `list` and `read` fail with
`unreachable`, and nothing was changed.

A call to a saved machine that fails says why in `--json` as `{"ok": false, "machine": ...,
"error": {"kind": ..., "text": ...}}`. Kinds beyond the message kinds: `unreachable` (nothing was
sent, safe to run again), `auth`, `host_key` (background calls accept only host keys already
known; run `meridian machine add` in a terminal), `version` (Meridian there is missing or too old),
`refused`, `too_large`. `machine status --json` prints `{"machines": [{"name", "ok": true,
"version", "harnesses": {...}} | {"name", "ok": false, "error": {"kind", "text"}}]}`
(`harnesses` is absent for a machine with an older Meridian); `machine list --json` prints
`{"machines": [{"name", "ssh", "id", "was"}]}`. Saved machines live in `~/.meridian/machines.json`,
this machine's identity in `~/.meridian/machine.json`, the inbox in `~/.meridian/machine/inbox/`.

## Work items and context

Teaching: [Organizing work](../work.md).

| Command | Does |
| --- | --- |
| `meridian work` | Dashboard: active work items and spawns |
| `meridian work start LABEL [--task-dir PATH]` | Create a work item if missing, or switch to it; optionally set its task directory |
| `meridian work list [--done] [--all] [-n N]` | List work items; `--done` shows done and archived ones (10 by default) |
| `meridian work show [SLUG]` | One item, its directory, its active spawns, a count of finished ones and the `spawn list --work` command that lists them. In `--json`, `spawns` holds active spawns and `spawn_counts` the totals by status. No attached item: exit 0 and JSON `null` |
| `meridian work current` | The active work directory (a primary's attached item, otherwise its launch-bound or ambient scope) |
| `meridian work path RELPATH` | Materialize a path under the active scope and print its absolute path |
| `meridian work root` | The configured work root |
| `meridian work switch SLUG\|current` | Set the active work item |
| `meridian work clear` | Detach the current session from its work item |
| `meridian work task-dir [PATH\|--clear]` | Show, set or clear the item's task directory |
| `meridian work update [SLUG] --status/--desc/--goal` | Update an item |
| `meridian work done [SLUG]` | Mark done and archive its scratch directory |
| `meridian work reopen SLUG\|current` | Reopen a done item |
| `meridian work rename [OLD] NEW` | Rename; one argument renames the active item, like `git branch -m NEW` |
| `meridian work delete [SLUG\|current] [--force]` | Delete an item. Fails while scratch artifacts exist unless `--force` |
| `meridian work sessions [SLUG] [--all]` | Sessions attached to an item; `--all` includes past ones |
| `meridian task-dir [set PATH\|clear]` | Print this session's resolved source directory, or pin or unpin it for this execution (`work task-dir` is the item's, durable setting) |
| `meridian context` | All resolved context paths; `--verbose` adds each source |
| `meridian context NAME` | One absolute path: `work`, `kb`, `work.archive`, or a `[context.NAME]` you configured |
| `meridian standing [REF]` | The standing orders for this session's agent on this project, then its work item's details and a count of its spawns, and for a session that may spawn, a pointer to `meridian spawn subagents`. With a spawn or chat ID, the orders, agent and work item for that session, read from its own project and chat; the delegation pointer appears only for your own session. `agent`, `may_spawn`, `work`, `spawn_id` and `chat_id` are JSON `null` when unresolved. See [Standing orders](../work.md#standing-orders) and [Another session's standing orders](../work.md#another-sessions-standing-orders) |

Commands that act on a work item default to the one this session is attached to, and `current`
names it anywhere a work ID is accepted, so no script has to carry an ID that a `work switch` can
invalidate. `current` is reserved: `work start` and `work rename` refuse it as a name. Context
tables: [Configuration](configuration.md#context).

| Command | Does |
| --- | --- |
| `meridian sync status [--json]` | The service, the daemon's liveness, and each git clone's state (`synced`, `retrying`, `stopped`, `pending`, `off`), with the running step, branch, ahead and behind, last success, and the reason and fix when stopped |
| `meridian sync now [CONTEXT]` | Ask the daemon for a pass on this project's git contexts, wait up to 60 s, print each clone's state and, for a conflicted clone, each conflicting file with both sides. Exits non-zero unless every clone ended `synced` |
| `meridian sync run` | Run the daemon in the foreground; exits 1 with `already running (pid N)` when one holds the lock |
| `meridian sync service install` | Install and start the user service; also repairs a missing unit or a stopped daemon, and undoes `uninstall` |
| `meridian sync service uninstall` | Stop and remove the user service, and write `autosync/service.off` so a later launch doesn't install it again |

A clone is `stopped` when its last pass conflicted or left the default branch, when passes have
failed for 15 minutes, or when its worker reported nothing for 15 minutes.

## Hooks, notifications and idle

Teaching: [Hooks](../hooks.md), [Notifications](../notifications.md).

| Command | Does |
| --- | --- |
| `meridian hooks list` | The registered hooks, with event, source and status |
| `meridian hooks check` | Validate hook configuration |
| `meridian hooks run NAME [--event EVENT]` | Run a hook now, bypassing interval throttling |
| `meridian notify "<title>" ["<body>"] [--attach PATH]... [--no-email] [--priority 1..5] [--json]` | Fire the `notify.manual` event |
| `meridian idle status [--json]` | Open idle stretches and their stored schedules |
| `meridian idle mod-path` | The bundled Claude idle mod directory, for an external Claude TUI |

`notify` exits 0 when something delivered, when every route delivered nothing (backends `none`), or
when no route ran (with the warning "no notification route ran for notify.manual"); 1 when a route
failed and none delivered; 2 when an `--attach` path is missing or unreadable, before any route
runs. There is no in-process retry. `--json` has one entry per route, named by its hook, with a
`transports` list and the session `label`.

`idle` is an adapter-facing group: harness mods and launcher tasks use it to report turn ends and
user returns. Its other subcommands (`config`, `arm`, `activity`, `return`, `needs-permission`,
`fire`, `event`) are described by `meridian idle -h`. Adapters outside Meridian pass
`--interactive` on every call; an explicit spawn role stays disabled even with it. `activity
turn_active|waiting|idle` records the calling primary's state for `spawn list`. `config` always
answers `enabled`, `push_seconds`, `warn_minutes`, `keepwarm`, `keepwarm_pings` and
`compact_min_tokens` (the resolved `[idle]` and `[harness.<harness>.idle]` values), plus
`reason` when `enabled` is false and
`ttl_seconds` when the harness has one. `fire warn` adds `remind: true` to an `act` answer when
the adapter should ask the model to record its state in the session's work item.

## Configuration and diagnostics

Teaching: [Troubleshooting](../troubleshooting.md). Keys: [Configuration](configuration.md).

| Command | Does |
| --- | --- |
| `meridian config show` | Resolved configuration, each value with its source; `--json` adds each workspace root |
| `meridian config get KEY` | One resolved value with its source |
| `meridian config set KEY VALUE` | Write a key to `meridian.toml` |
| `meridian config reset KEY` | Remove a key from the file overrides |
| `meridian config init` | Scaffold `meridian.toml` with commented defaults |
| `meridian workspace init` | Create the `[workspace]` scaffold in `meridian.local.toml` |
| `meridian doctor` | Per-project diagnostics and orphan reconciliation; prints `runtime_root`; safe anywhere |
| `meridian doctor --global` | Adds machine-wide committed-orphan and ad-hoc retention scans; run from the root process, not inside a spawn |
| `meridian doctor --prune [--global]` | Remove stale spawn artifacts and telemetry past retention; `--global` also removes committed orphan roots and eligible ad-hoc runtime and context roots machine-wide |
| `meridian skills list`, `meridian skills NAME [RESOURCE-PATH]` | List or read the operational skills bundled with Meridian. They read the installed package only and never create or update `.mars/` |
| `meridian artifact serve\|list\|stop\|gc` | Share a directory as a temporary Tailscale URL; `list` changes nothing, `gc` removes expired serves |
| `meridian kg check\|graph`, `meridian qi graph\|list\|check`, `meridian mermaid check` | Markdown link health and topology, `AGENTS.md` and `.context/` locations, mermaid diagram syntax |
| `meridian models list` | Raw catalog models without routing claims (the same data as `meridian.models.list`) |
| `meridian streaming serve` | Deprecated; removed in 0.31.0, use `meridian spawn` |

`meridian doctor` reports `stale_spawn_artifacts` (artifact directories of completed spawns past
the retention window), `stale_telemetry_segments` (this project's segments that retention would
prune, by age or because total size exceeds the cap), and, with `--global`,
`stale_orphan_project_dirs` (project state with no matching live project) and
`stale_adhoc_project_dirs` (quiescent `adhoc.*` roots past their retention window, each with its
reason and source path). It reports no harness: `meridian machine status` does. `--prune` removes
what those warnings name.

## Telemetry

| Command | Does |
| --- | --- |
| `meridian telemetry tail` | Live stream of this project's events |
| `meridian telemetry query [--since DURATION] [--limit N]` | Historical events as JSON lines (`--since 1h`) |
| `meridian telemetry status` | Segment health, active writers and storage size |

`tail` and `query` filter with `--domain`, `--spawn ID`, `--chat ID` and `--work ID`. `--global`
(on all three) reads every project under `~/.meridian/projects/`, which is the only way to reach
another project's telemetry:

```bash
meridian telemetry tail --global
meridian telemetry query --global --since 1h
meridian telemetry status --global
```

Retention keeps 7 days and 100 MB. The rootless `meridian serve` command sends its
events to stderr, outside these commands.

If a harness MCP server uses too much memory, look for a report beside the
Antigravity session it held or the Meridian spawn that started it. From that
project's directory, replace `p1234` with the spawn ID:

```bash
meridian telemetry query --domain server --spawn p1234 --since 24h
```

Look for `mcp.memory.threshold`. Each report lists which thresholds (1, 4 and
8 GiB RSS) the server first reached in that poll. On Linux it records native
thread IDs and CPU times, so you can match a hot thread in your process monitor
to its Python stack. On macOS it records Python threads only (native IDs, names
and stacks), without CPU times. A server with no held sessions or invoking
spawn to report to writes these reports to stderr instead.

At 8 GiB, the server marks the report with `"stopping": true`, prints its
location to stderr, and exits with status 1. The harness session stays open, but
loses that server's Meridian tools. If reporting or shutdown stalls, the server
exits hard five seconds after the poll detects the ceiling.

## Mars

Teaching: [Getting started](../getting-started.md), [Agents](../agents.md). Mars config is
described in [Configuration](configuration.md#mars-owned-config).

`meridian mars ...` runs the bundled Mars; run `meridian mars COMMAND --help` for its flags. Mars's
own CLI reference is the `cli/commands.md` page in the docs folder `meridian mars -h` prints.

| Command | Does |
| --- | --- |
| `meridian mars init [--link DIR]` | Create `mars.toml` and optionally the first link target |
| `meridian mars add SOURCE` | Add an agent or skill package |
| `meridian mars remove NAME` | Remove a dependency and prune its installed items |
| `meridian mars sync` | Compile packages and your user-level items into `.mars/` and materialize the configured targets. Keeps each dependency at its locked version and names the ones with a newer release |
| `meridian mars upgrade [NAME]` | Move dependencies to their newest compatible release and sync; the only command that does |
| `meridian mars link DIR`, `unlink DIR` | Link or unlink compiled output in a harness tool directory |
| `meridian mars list` | Installed agents, skills and bootstrap docs |
| `meridian mars check [PATH]` | Validate a package's schema, structure and plugin output |
| `meridian mars repair`, `doctor` | Rebuild managed state; check for drift and integrity problems |
| `meridian mars models list\|aliases\|catalog\|resolve\|refresh\|alias\|prompting` | The model catalog: `list` is a curated human view, `aliases --json` the static alias inventory, `catalog --json` raw models.dev entries, `resolve ALIAS` one alias's resolution, `refresh` forces a cache refresh |
| `meridian mars agents ...`, `skills ...` | List and inspect agents and skills; `agents set` writes an agent overlay |
| `meridian mars --user COMMAND` | Run the command against your Mars user level (`mars --user`; needs Mars 0.41.0 or newer) |

Mars also has `adopt`, `override`, `rename`, `resolve`, `outdated`, `why`, `cache`, `version`,
`provide`, `build`, `validate` and `export`. Every `meridian mars` command that syncs passes
Meridian's own skill bundle to Mars, so plugin-hosted harnesses (`.agy`) receive
Meridian's skills.

## Extensions and the MCP server

`meridian ext list|show|commands|run` and `meridian serve`:
[Extension commands and the MCP server](extensions-and-mcp.md).
