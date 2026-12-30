# Data

- View: data

What Meridian records, and where. Everything is a file under `~/.meridian/` (`$MERIDIAN_HOME`),
except what the harnesses keep in their own stores, throwaway files in the system temp folder, and
control sockets when a long `MERIDIAN_HOME` forces them under `/tmp`. Files are the authority. A SQLite index is a projection that can always be rebuilt. Every write is
atomic, and every reader survives a half-written file. An arrow says which record points at, or
is rebuilt from, which.

```mermaid
flowchart LR
  subgraph machinedir["One per machine"]
    identity["machine.json<br/><small>this machine's ID and name</small>"]:::files
    saved["machines.json<br/><small>saved machines</small>"]:::files
    claims["machine/ids/<br/><small>one link per spawn or chat ID</small>"]:::store
    inbox["machine/inbox/<br/><small>messages, claims, offers</small>"]:::store
    userconfig["config.toml<br/><small>user config, hooks, [message] people</small>"]:::files
    idle["idle/<br/><small>one file per harness session</small>"]:::files
    sockets["s/<br/><small>control sockets, one per running spawn</small>"]:::files
  end
  subgraph root["projects/PROJECT/ (one runtime root per project)"]
    spawns["spawns/ID/<br/><small>state.json and one directory per launch</small>"]:::store
    journal["sessions.jsonl<br/><small>every chat's events</small>"]:::store
    policies["policies/<br/><small>deduplicated launch policy snapshots</small>"]:::store
    work["work/ and archive/work/<br/><small>work items</small>"]:::store
    index["history index<br/><small>SQLite, rebuilt from the rows</small>"]:::store
    roots["roots/ and origin.json<br/><small>the folders this machine holds it in</small>"]:::files
  end
  context["context/PROJECT/<br/><small>local contexts and standing/</small>"]:::files
  scratch["scratch<br/><small>throwaway files in system temp, one folder per work item</small>"]:::files
  native["harness stores<br/><small>the transcripts</small>"]:::store
  claims -->|"a spawn ID's link points at"| spawns
  claims -->|"a chat ID's link points at"| journal
  spawns -->|"names its chat in"| journal
  spawns -->|"references launch policy hash in"| policies
  journal -->|"references launch policy hash in"| policies
  journal -->|"binds each chat to a session in"| native
  index -->|"rebuilt from"| spawns
  index -->|"rebuilt from"| journal
  sockets -.->|"named by hashing root and ID of"| spawns
  scratch -.->|"named after an item in"| work
  saved -.->|"matched by ID against another"| identity
  inbox -.->|"a message names its project, a claim its chat"| journal
```

## identity

`~/.meridian/machine.json`: the machine's fixed random ID, its name and its earlier names.
Written once. Only `meridian machine rename` changes the name.

- Kind: files
- Paths: `src/meridian/lib/state/machine_identity.py`

## saved

`~/.meridian/machines.json`: one entry per machine this one can reach (`name`, `ssh`, `id`,
`was`). A file Meridian owns, with a format version. The path of `meridian` on each machine is
cached beside it, in `cache/machines/<machine id>.json`. Nothing depends on the cache being
right.

- Kind: files
- Paths: `src/meridian/lib/state/saved_machines.py`, `src/meridian/lib/machines/discover.py`

## claims

`~/.meridian/machine/ids/p/<n/1000>/p<n>` and `.../c/...`: a symbolic link per issued ID, pointing
at its runtime root. Never rewritten or deleted.

- Kind: store
- Paths: `src/meridian/lib/state/machine_ids.py`
- See: [Issuing an ID](ids.md)

## inbox

`~/.meridian/machine/inbox/`: messages addressed to no session. One immutable file per message,
plus claim, offer, origin and hook-log files. `store.py` is its only writer.

- Kind: store
- Paths: `src/meridian/lib/inbox/store.py`
- Machines: [an inbox message](../../src/meridian/lib/inbox/.context/state-machines.md)

## userconfig

`~/.meridian/config.toml`, the user layer of config. A project adds `meridian.toml` and
`meridian.local.toml` above it. `[message]` and `[inbox]` are read from the user file only,
and so are command hooks and hook rows for machine events such as `inbox.received`.
`--config` and `MERIDIAN_CONFIG` cannot redirect these hooks. Project and local files
can configure only builtins. Meridian runs commands
outside the harness sandbox, so a repository's file must not be able to name a program.

The statusline renderer reads `[statusline]` from the user file, never the
project layers. Saved Claude and agy entries live in
`~/.meridian/statusline/backups/<sha256-of-resolved-settings-path>.json` until uninstall.

- Kind: files
- Paths: `src/meridian/lib/config`
- Docs: [configuration](../reference/configuration.md)

## idle

`~/.meridian/idle/<harness>-<session>.json`: one harness session's idle stretch.
`~/.meridian/idle/keepwarm/<harness>-<session>.json`: that session's prompt-cycle state
(state reminder, keepwarm pings, pending prompt nonce, and `/keepwarm` override), kept in a
subdirectory so older builds never open it. Files older than seven days in both directories
are collected.

- Kind: files
- Paths: `src/meridian/lib/state/idle_store.py`
- Machines: [an idle stretch](../../src/meridian/lib/idle/.context/state-machines.md)

## spawns

`spawns/<id>/state.json` is the authoritative record of a spawn. Each launch has its own
directory with the prompts, `params.json`, `output.jsonl`, `stderr.log`, `report.md` and the
permission journal, plus `usage-limit.json` when an account limit failed it. `launch.lock` beside it is held by the runner for its whole life. A
continued spawn keeps earlier launches as archives. The first launch's `params.json` records
`requested_skills`, the skills the spawner named, which `spawn tree` reads; `state.json` keeps
only the merged list.

- Kind: store
- Paths: `src/meridian/lib/state/spawn_store.py`, `src/meridian/lib/state/spawn`, `src/meridian/lib/state/paths.py`
- Machines: [a spawn's status](../../src/meridian/lib/state/spawn/.context/state-machines.md)

## journal

`sessions.jsonl`: one append-only file per runtime root with every chat's start, stop, update
and binding events. A primary's start event records its `mux_terminal`, the tmux pane or herdr
terminal it ran in. A start event also names the chats this one came from (`--fork`, `--from`, `/clear`);
nothing is written into those. A chat has no file of its own, which is why a chat ID needs its claim to be
found from outside its project.

- Kind: store
- Paths: `src/meridian/lib/state/session_store.py`, `src/meridian/lib/state/session_fold.py`
- Machines: [a chat's generation](../../src/meridian/lib/state/.context/state-machines.md)

## policies

`policies/<sha256>.json`: immutable content-addressed `LaunchPolicySnapshot` files shared by
`spawns/<id>/state.json` and `sessions.jsonl` through `launch_policy_hash`. Written atomically
before any row references the digest. `meridian doctor` extracts legacy inline snapshots into this
directory and rewrites `sessions.jsonl` and `spawns/*/state.json` to reference them by hash.

- Kind: store
- Paths: `src/meridian/lib/state/policy_store.py`

## work

Work items: a directory per item with its `__status.json` and its files. By default the
directory is under the runtime root. A project can point it at a git clone that the
`meridian-sync` daemon keeps in sync, under `~/.meridian/git/`. Where the directory sits, active
or archived, is the item's state. Its absolute paths (`task_dir`, `worktree.path`,
`worktree.repo_path`) each carry a record of the machine they were written on, and count only
there (`work_store.path_here`).

- Kind: store
- Paths: `src/meridian/lib/state/work_repository.py`, `src/meridian/lib/state/work_store.py`
- Machines: [a work item](../../src/meridian/lib/state/.context/state-machines.md)

## index

`history-index/`: the SQLite index used for listings and search. It finds new spawns by listing
the root's `spawns/` directory. Deleting it loses nothing. Each index format has its own files;
an older format's are removed once no build has used them for a week.

- Kind: store
- Paths: `src/meridian/lib/state/history_index.py`, `src/meridian/lib/state/history_index_gc.py`,
  `src/meridian/lib/state/native_search_index.py`

## roots

`roots/<key>.json`, `{path, created_at}`: one file per folder a project with a `[project] id`
in its `meridian.toml` was run in, keyed by the first 16 hex characters of the SHA-256 of the
resolved path. The first command run there that reads or writes the project's state writes it,
once. An ad-hoc project, a folder with no `meridian.toml`, keeps its one folder in
`origin.json` instead.
`--project <id>` reads them. They are hints: a folder counts only while the folder's
`meridian.toml` still gives the ID. Nothing deletes an entry but pruning the runtime root.

- Kind: files
- Paths: `src/meridian/lib/state/project_identity.py`

## context

`~/.meridian/context/<project id>/`: the project's hand-written context on this machine, beside
the runtime root, not in it (`doctor --prune --global` removes an orphaned ad-hoc project's
with its runtime root). Local-source `work` and `kb` sit here
by default (git-source contexts live in their clone under `~/.meridian/git/`). `standing/` holds
the machine's standing orders (`project.md`, `agents/<agent>.md`), which `meridian standing`
reads; the shared ones are in the context named `standing`. Meridian creates neither standing
root and never writes them.

- Kind: files
- Paths: `src/meridian/lib/state/user_paths.py`, `src/meridian/lib/ops/standing.py`

## sockets

`~/.meridian/s/<16 hex>.sock`, mode 0700, under Meridian's own home so `/tmp` cleaners and
private-`/tmp` sandboxes do not break running sessions. When the home path would push the
socket past 96 bytes, both runners and senders fall back to
`/tmp/meridian-<uid>/control-<32 hex>.sock`. The hash is SHA-256 of the runtime root and
spawn ID. A socket exists only while its spawn runs, and stale sockets from crashed runners
are swept on startup.

- Kind: files
- Paths: `src/meridian/lib/streaming/control_socket.py`

## scratch

`<system temp>/meridian-<uid>/<project id>/<work item or chat>/`, mode 0700 at `meridian-<uid>`:
throwaway files, in the folder `meridian scratch` creates and prints. The system temp is `/tmp`, or
on macOS the user's own directory under `/var/folders`; `TMPDIR` is ignored because harnesses set
theirs. Meridian records nothing about it and deletes nothing in it.

- Kind: files
- Paths: `src/meridian/lib/ops/scratch.py`, `src/meridian/lib/platform/temp.py`

## native

The harnesses' own stores: Claude Code under `~/.claude` (or `CLAUDE_CONFIG_DIR`), Codex under
`~/.codex` (or `CODEX_HOME`), Pi under `~/.pi/agent` (sessions older builds
started under `~/.meridian/meridian-pi/sessions/`), agy under `~/.gemini/antigravity-cli/`. Meridian reads them and
binds each chat to one session there, so every session can be resumed without Meridian.

- Kind: store
- Paths: `src/meridian/lib/harness`
