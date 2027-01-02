# lib/state/ — Context

### Session State

Sessions remain event-sourced JSONL (`sessions.jsonl`). Lifecycle and control
reads use the keyed seam in `session_store.py`; multi-chat callers select all
needed chats in one pass and project the accepted binding and generation.
Discovery uses the disposable history index; its recency reads
select the highest-ordinal generation from the same authority.
An absent event `v` is legacy v1. Events with an unsupported version are
skipped with a warning rather than being folded as if their shape were current.
Lock-scoped reads that decide what to append refuse unsupported rows in their chat
or native-session scope with `UnsupportedSessionFormat`; blind appends never read
the journal. Scoped writes do not let unsupported rows in other chats disable the command.

A scoped `SessionBindings` snapshot raises `ChatOutsideBindingScope` for chats
outside its scope; cross-chat repair uniqueness requires `scope=None`.
See [history.md](history.md) for read ordering, append epochs, projection and
namespace contracts.

### Machine-wide IDs

Spawn (`pN`) and chat (`cN`) IDs are unique on the whole machine. `machine_ids.allocate()`
issues one by creating a claim: a symlink `~/.meridian/machine/ids/<p|c>/<n // 1000>/<id>`
pointing at the runtime root (relative for a root under `projects/`, absolute otherwise).
`symlink(2)` is atomic and fails if the name exists, so the claim is the only authority:
no counter file, and a crash leaves no claim or a whole one. Claims are never rewritten or
deleted; a pruned root leaves its claims pointing at nothing, which records the number as
used. `claim_root(id)` is one `readlink`, never followed, and answers `None` for a legacy
ID. A claim says which root an ID was issued for, not that the root holds the row.

`ids/format` holds `1`; a build that finds another value issues no ID. There is no lock:
the next number is the highest claim or the target root's own legacy counter, whichever is
higher, plus one, and a lost `EEXIST` race tries the next number (listing the claims again
after eight losses). The root's own counter is the floor because the seed is one snapshot:
a root it never scanned (an external `_MERIDIAN_RUNTIME_DIR`, a restored backup) may hold
numbers above the claims. The first allocation of a kind seeds above every number any
root has used (counter files, `spawns/p*`, `sessions/c*`), rounded up to the next
thousand plus one thousand, so older builds still running in a root, or a rollback, have
room (a first-ever allocation starts at 1000). An allocation that cannot create the claim
fails; nothing falls back to a counter.

The per-root `spawn-id-counter` and `session-id-counter` no longer move: each stays the
highest legacy number in its root, for older builds that still allocate from it. Every
spawn allocation, under `spawns_flock` and before its claim, writes a missing
`spawn-id-counter` holding the highest `spawns/p*` number no claim covers (or 0), because
an older build with the file missing seeds from the highest `spawns/p*` and would issue a
claimed number. Chat allocation writes no counter (an older build with none restarts at
`c1`, a legacy number).

### Relocate rows

Relocate rows rewrite recorded paths and the native store, with explicit keep
paths for checkouts that stay put. Rebasing is idempotent even when the destination
is inside the source, so a crash can be retried. Spawn rows, work items and task
links are not session events; the relocation operation updates them separately.
Older builds ignore the event and retain the old paths.

### Conversation model selections

`session_store` projects `model_selection` events separately from session liveness
and historical `SessionRecord.model`. The key is harness plus native conversation ID
within the runtime root; log order, not timestamps, determines the latest selection.
Only accepted-running callbacks may append an invocation selection. An initial seed
represents original legacy intent and never outranks a started invocation.

Pending selections bind through ID updates with the same captured chat generation
and startup attempt. Binding does not move the original event's position. Pair-level
invocation/conversation dedup prevents duplicate accepted-running callbacks from
promoting an old selection; separate launches can retain distinct new conversations.
Identity conflicts fail rather than moving a selection. Reads do not write seeds or consult attempted snapshots.
New-protocol starts cannot seed prelaunch intent. Launch callers must pass the
protocol marker and commit only at their accepted-running boundary.

## Patterns

### Work Item Directory Moves

The location is the state for Python writes: `work done` moves `<work root>/<slug>` to
`<archive>/<slug>` and `work reopen` moves it back, each in one step; there is no
"done but not yet moved" status and no sweep to finish one. A directory in the archive
is done by location, whatever its `__status.json` still says, so a crash between the
rename and the metadata write reads correctly and `meridian doctor` normalizes the
file. Reopen writes the reopened status before its move, so an interrupted reopen
leaves the item archived and running the command again repairs it. An active directory
whose status says `done` (as Rust writes when finishing an item in place) is listed
under `work list --done` instead of `work list`, and is repaired in place by
`work reopen` (and so by `work switch`), instead of refusing as already active forever.

`names` (all names an item has had, current first) and `parent` (another item's folder
name) are known optional fields in `__status.json`. They are omitted when unset so older
builds do not warn on them, ignored for display here, and preserved across writes; a
malformed value drops only that field.

Per-chat work links follow moves, so running spawns need no deferral. A rename moves
the folder, writes `names` with the new name first (behind it what was there, or else
the old folder name), and then forwards the old link to the new item, allowing a retry
after forwarding to finish repointing sessions. A crash between the move and forwarding
leaves no evidence for that retry: rerun from the new name. A done item keeps its
checkout for agents still using it.

## Reference details

### Work-item metadata and project identity

`project_identity.py` is the only identity reader and writer. Its named minting
seam atomically writes init scaffolds with their committed identity. A root
containing `meridian.toml` or `mars.toml` uses committed identity, whose ID may
be absent until a write. `generate_committed_project_id` first checks for a
usable git remote (clearing `_GIT_REPO_ENV_VARS` in `_run_git`): `origin`, or the
sole remote when there is no `origin`. `_parse_remote_segments` accepts only
`http`/`https`/`ssh`/`git` scheme URLs with a host or single-colon SCP URLs
with at least two path segments (`owner/repo`, or nested groups), stripping
`.git`; userinfo, host, port, query, and fragment are discarded, while paths
containing `@` (a malformed URL's credentials), local paths, and remote helpers
(`::`) are rejected and fall back to `<folder-slug>-<7-random-hex>`. At repo root
the ID is the hyphen-joined lowercase ASCII slug (`haowjy-meridian-cli`); in a
subdirectory it appends the repo-relative path segments (`haowjy-monorepo-apps-web`).
When the joined slug exceeds 64 chars or drops more than case, accents, and
separators (`c++`, non-Latin names), `_format_remote_project_id` truncates the
slug to 56 chars and appends `-` plus a 7-hex SHA-256 of the NFC-normalized
segments to keep distinct paths from colliding. This deterministic remote branch
skips the local existence check so independent clones share the ID. Otherwise
(outside git, no usable remote, or `git` fails) it builds
`<folder-slug>-<7-random-hex>` (using `main_checkout` / `worktree_common_dir`
for linked worktrees; if the slug is empty, `project` is used), checked against
existing `projects/` and `context/` entries under `user_home`. A committed ID outside `core/refs.is_project_id_form` is
refused when read, because `runtime_root_project_id` reads the ID back from the root's
path and `a//b` would come back as `a/b`, and because Meridian's own entries under
`projects/` are dot-names (`.locks`), which no ID component may start with. A marker-less root gets a stable `adhoc.<slug>.<hash>` ID
derived from its canonical path. Ad-hoc
state is materialized only on writes, under `~/.meridian/projects/<id>/`, and
nothing is written into the source directory. Projects with a committed ID can move without
losing runtime history; moving an ad-hoc directory changes its identity. Project
lifetime gates sit outside the deletable project root and are never unlinked.
Real-launch materialization pre-creates the exact lock inode;
launch bind only projects that path and remains write-free.

It also records where this machine holds each project, which `find_project_root` reads for
`--project <id>`. A committed project gets `projects/<id>/roots/<key>.json`, `<key>` being
the first 16 hex characters of the SHA-256 of the folder's resolved path: one write-once file
per folder, since clones and worktrees share an ID. `record_project_root` writes it, called
from `ensure_project_identity` and from startup's read preparations. An ad-hoc project's one
folder is its `origin.json`. Both are written under the lifetime lock held shared, so they
don't race the prune that holds it exclusive. The writer never raises: an exception there
would drop the command's project root or fail a spawn.

The record is a hint, and `find_project_root` checks each folder it names:

- A committed folder counts while it exists and its `meridian.toml` gives the ID. An ad-hoc
  folder counts while it exists, has no project marker, and `_adhoc_project_id` of its path
  is still the ID; pruning shares the first two tests through `adhoc_origin_state`.
- `git_layout` (`lib/config/project_root.py`) rules out a linked worktree and a folder whose
  `.git` names no git directory (`broken`), which git can't use.
- Two folders left raise `ProjectLookupError` with kind `ambiguous`; none, kind `not_found`.

`ProjectNames` gives every output site a project's display name (`project_name`), so no site
has its own rule. It reads `[project] name`, else the folder's name, from the one folder
`find_project_root` would pick (the same `_known_folders` scan, without its "already here"
shortcut, which hands over the tables it read), so a worktree shows its checkout's name; with
no single folder, from the row's or command's own folder while that holds the project, a
linked worktree replaced by its main checkout (`config/project_root.main_checkout`) when that
holds the project too; with
neither, the ID. `_project_table` is the one reader of `[project]`, for the ID and the name.
A name is never shown with a control character (`_is_control`: category Cc, a line or
paragraph separator, a bidi embedding, override or isolate; a ZWJ passes) or over 100
characters: a bad
`name` falls back to the folder name, a bad folder name to the ID. One instance serves one command and
caches the scan per ID and the read per folder: a `spawn list --global` pays once per
project, not per row, and a long-lived process never holds a stale name. A bad `name` warns
once, saying why: a name never fails a read. `set_project_id` adds the ID to a
`[project]` table that holds only a `name`, keeping it; builds before 0.29 refused that.

Work items live under the configured `[context.work]` root. Marked projects may
use project-relative paths; ad-hoc read resolution does not fall back to them.
See `docs/reference/configuration.md` for context-path resolution.

A work item has three absolute paths, `task_dir`, `worktree.path` and `worktree.repo_path`,
each a path on one machine, and the work store syncs to all of them. Beside each, a
`MachinePath` record (`task_dir_machine`, `worktree.path_machine`,
`worktree.repo_path_machine`) holds that machine's ID and name and repeats the path it was
written for. `work_store.path_here(item, field)` is the one reader: it returns the path only
on the machine the record names, and elsewhere reports where it is instead. A record from
this machine's earlier identity (a removed `machine.json` gives a new ID under the old name)
also counts as elsewhere; `work task-dir` repairs the task folder record after a reinstall
that creates a new ID. A record whose path differs from the plain field cannot confirm
ownership: older builds can rewrite the field and keep the stale record. Such a path cannot
be shown or relocated anywhere until `work task-dir` repairs the task folder record, or the
worktree is re-added with matching records. With a record but no readable machine identity
here, the path also counts as elsewhere, and relocation leaves its record untouched. With
no record (older items) the path counts as this machine's. Relocation
(`work_item_paths`, `move_work_item_paths`) asks only `path_here`, because after a move the
old path never exists, and records each path it moves as this machine's. Worktree paths
have had no writer but relocation since 0.2.11, and nothing acts on one but display and
relocation, so an unrecorded one follows the same rule as `task_dir`: one rule for all
three, and an old item on its own machine keeps its paths.

`work_store.task_dir_here()` adds the folder test for the task folder, and every reader of
it goes through that (cwd resolution, the item's `task` link, `work show`, `work start`,
`work task-dir`). The folder counts here only when `path_here` returns it and it is a folder
here; otherwise every reader acts exactly as if none were set (0.29's documented contract)
and prints a note naming the remedy. A path not here is never resolved: on macOS `/home`
resolves to `/System/Volumes/Data/home`, a path that names nothing.

Each record is omitted, not null, when unset, so a build without it warns only about items
that have it; a version bump would make 0.28 refuse to change the item at all. 0.29 builds
before `path` wrote `task_dir_machine`'s path as `task_dir` and read only that key, so the record
is read from either key and written with both, until one minor release after the release
that adds `path`.

Work metadata reads tolerate, preserve, and warn about unknown fields. A newer `v`
gets a compatibility marker displayed as `requires-newer-meridian`; it never
collides with the stored status, and mutations validate every located copy before
touching disk. Malformed metadata still projects directory defaults, but always
warns with the file path. Repeated reads warn once per file per command.


### Spawn mutation seam

See [state rules](../AGENTS.md) for locking and published-artifact mutation.
Scope registration refuses terminal rows and cleanup claims, so new targets cannot
appear after cleanup has fixed its snapshot. The spawn repository and scope projection
are persistence leaves: cross-leaf operations belong in `spawn_aggregate.py`.

### Launch ownership

See [state rules](../AGENTS.md) for runner-lifetime lock ownership. Explicit
continue reuses the spawn and its lock. A free launch lock derives terminal; missing
locks leave rows readable with their stored status. No PID-only compatibility path remains.
Cancel and destruction selection use stored status until dead-launch finalization
persists an outcome.

### History discovery and retention

Unsent messages belong to the sending launch (or the sender's project if there is no
launch) and use that owner's retention. The tree scan counts their size but
does not treat changes inside an existing unsent-message directory as activity.

Machine-wide retention has disjoint owners: committed-root scanning rejects
`adhoc.*`, while ad-hoc scanning accepts only that prefix. Ad-hoc activity is the
latest tree mtime under `projects/<id>/` or `context/<id>/`, including
`origin.json`, plus persisted spawn/session start and finish times. Pruning
rechecks eligibility under the exclusive project-lifetime gate and removes
`projects/<id>/` with `context/<id>/`.
`state.adhoc_retention_days` is user-config/environment-only; cwd project config
must never control a machine-wide scan.

See [history.md](history.md) for discovery and projection contracts.

### Reconciliation: repair and cleanup


[State rules](../AGENTS.md) distinguish projected status from authority to
finalize or signal. Scope termination
requires positive runner-death evidence; unknown identity or access errors do not
authorize signals, even when replaying a cleanup claim.

`~/.meridian/machine.json` (`machine_identity.py`) holds this machine's `id` and `name`, written
once on first need through a temp file and `link(2)`: of two racing first calls the loser
reads the winner's file. A file that can't be used is an error naming it, never rewritten:
a new `id` would make every machine that saved this one refuse it. It is read as a JSON
document, like `machines.json`: a `v` above 1 gets "written by a newer Meridian; upgrade this
one" and never advice to remove the file. Only `machine rename` changes the file afterwards:
under `locks/machine.lock` it reads the document again, sets `name` and `was` (the old name
at the front) and writes the same document back, so keys a newer build added survive. `id`
must pass `is_machine_id`, and `name` and every `was` entry `is_machine_name`
(`lib/core/refs.py`), on read. 0.28.0 shipped this reader, so a later build may add keys to
format 1 but must bump `v` for anything a 0.28.0 reader would misread.

`~/.meridian/machines.json` (`saved_machines.py`) lists the machines this one can reach:
`name`, `ssh` target, `id`, `was`. It is read as a JSON document and each entry is checked on
its own, so a bad entry is skipped with a warning and a write keeps skipped entries and keys
this build doesn't know. A file that can't be used (not JSON, not an object, `machines` not a
list, a `v` this build doesn't know) is an error naming it and is never overwritten. Every
write goes through `update_saved_machines`: `locks/machines.lock`, read again, edit, replace
whole; the lock is never held across an SSH call or a question. Writers are `machine add` /
`remove` and the rename correction inside an ordinary call to a machine that renamed itself;
the second never fails the call. `cache/machines/<machine id>.json` holds the absolute path of
`meridian` on that machine; it is rediscovered when missing or wrong and never needed for
correctness.

`~/.meridian/machine/bin/meridian` (`cli/machine_run.py`) is a symlink to the `meridian`
script of the build that last answered a call from another machine. The directory holds
nothing else and goes first on the `PATH` of the command that call runs, so an
`inbox.received` hook row finds `meridian` without the install's `python3` shadowing the
system's. `machine run` rewrites the link when it points elsewhere, as a temp name in the
same directory and a `rename`; a call that can't write it puts the install's whole script
directory first and warns. With two installs sharing a home the link names whichever
answered last, so a row started by one build's call can run the other's `meridian`.

### Native chat identity


A chat's native binding is immutable apart from a store relocation; callers
must use the accepted binding, not a rejected candidate. A later accepted start
projects earlier unstopped generations as stopped: the chat lifetime lock proves
the previous owner has released it. Fork and context-source ancestry belong to
the chat, not its latest generation.

### Chat→spawn link

A session start names the spawn running that generation. Ownership lookup does not
scan for a fallback, so a missing link leaves spawn commands unable to resolve the
chat. A child that never started has no session of its own and cannot be continued;
legacy placeholder rows need the same treatment. A generation belongs to a spawn
only when its `spawn_id` matches and its `history_id` is absent or matches: `/clear`
creates a chat with its own history. See the KB's `launch/session-references.md`
for why ownership starts with the session.

## Related .context/

- [../../harness/.context/CONTEXT.md](../../harness/.context/CONTEXT.md) — `SpawnExtractor` contract and harness-owned native evidence
- [../../launch/.context/CONTEXT.md](../../launch/.context/CONTEXT.md) — launch pipeline that writes spawn state via `SpawnStore`; composition seam, prepare/bind split
- [../../platform/.context/CONTEXT.md](../../platform/.context/CONTEXT.md) — `lock_file()`
  implementation details, Windows/POSIX branching
