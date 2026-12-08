# Portable history and derived discovery

Files and verified ZIPs own history; SQLite is disposable. Lifecycle and control
decisions read authority directly. Indexed writers mark a source before mutation;
failed marking prevents the mutation. Catch-up acknowledges only an unchanged
marker under the source lock, so a concurrent write cannot be lost.

Index lock order is catchup → root mutation → database → source → markers.
The index and coordination namespace changes with schema and session format:
an older runner may still need its own index after an upgrade. Do not migrate or
reset another version's projection in place. Version 15 also separates the reader that
rejects obsolete spawn shapes from older projections that upgraded those rows in memory.
A session row stores the record as its build's model dumps it. Up to 0.35 that dump
dropped fields the build didn't know, so 0.35 strips `mux_terminal` and version 16 exists
to keep it. From version 16 every build carries a start event's unknown fields, and unknown
fields inside `mux_terminal`, through the fold into the row and back (`extra="allow"` on
`SessionStartEvent`, `SessionRecord` and `MuxTerminal`). A new session field is then a
patch with no new version. Don't drop that setting: one stripping build sharing the file
would bring the version bumps back. A new `mux_terminal` kind is different: this build
reads an unknown kind as no terminal, and the row it rewrites loses the value, so a new
kind needs a new version or a `kind` this build already accepts.

## Removing older namespaces

`history_index_gc.py` removes a namespace older than this build's, run with the lock GC at
primary launch (after crash recovery) and in doctor. Newer ones stay: a newer build may run after
a downgrade. Locks cannot show an installed build that will query again, so the namespace must
also be idle a week, judged by the newest mtime across all its files. A query rewrites the
database's mtime, but a read-only snapshot touches only its `-wal` and `-shm`, and on `noatime`
mounts (this machine's) atime never moves, so checking the database alone would remove a
namespace still read through snapshots; atime counts where it is recorded. An older build that
queries after removal rebuilds its index (7.4 s cold on the largest project here). Removal holds
the namespace's catch-up, database and marker locks, unlinked last, and runs in an order that is
safe to stop at any step: the initialization latch first (left alone it would block the rebuild),
a non-empty WAL folded in before the database goes (a stale WAL would be replayed into a rebuilt
file), then the marker queue.

The cleanup names files only through `HistoryIndex` and `HistoryChanges` built with the older
namespace, and finds namespaces on disk by the current namespace's names with the version parts
made variable, so a new namespaced file is defined once, in those classes. Namespace `(N, 0)` is
a 0.10.x build's, whose names had no `-sessions-v<M>` part (`history-v10.sqlite3`).

## Initialization and read budgets

Cold builds have a separate initialization budget and latch an exhausted build;
contention is not a persistent failure. Reads cannot treat incomplete index coverage
as a negative result. Streaming retries temporarily unavailable descendant evidence;
selected loose rows still require authoritative lifecycle reads. Archived rows serve as
ancestry edges, not lifecycle authority.

## Retention and restore

Hash stored record JSON as stored, not after parsing through current models: new
model defaults would invalidate an older archive's digest. Checks comparing
unchanged facts pass both sides through current models.

Capture hashes under shared ownership, then revalidates membership and change
time under the exclusive gate. Witnesses detect changes after hashing; they do
not replace checksums. Publication does not delete sources. Reclaim receipts
precede removal, and cleanup follows release of root, spawn and scope locks.

Restore publishes inert historical records. Its generation prefix is checked
at append, not replay: an older accepted restore must remain readable. A live
binding whose native transcript is missing does not fall back to a retained
snapshot. Imported or restored records can read their own sealed snapshot.

KB `state/portable-history.md` covers the full design.

## Discovering unmarked spawns

Spawns written by a build on another schema never mark this schema's queue. Catch-up
finds them by listing `spawns/`, gated by that directory's modification time, kept in the
`spawns-dir` cursor row (nanoseconds in `extent`). Publishing a spawn renames its staged
directory into `spawns/`, which changes the time, so a reserved ID is found when it is
published, whatever its number; nothing reads `spawn-id-counter`. The time is read before
listing. It is not remembered when a spawn's lock was busy, or when it is within two
seconds of the read (coarse-timestamp file systems), so the next catch-up lists again.
Discovery projects only `p<digits>` names: a stray `p1.bak` with a `state.json` would
otherwise fail every catch-up. The full rebuild's `scan_spawn_ids` accepts any directory
with a `state.json`, so explicit non-`p` IDs are indexed by a rebuild but not found by
discovery; markers cover them for same-schema writers.

Builds on the same schema share the index file and ignore each other's cursor rows. An
older build's `spawns` counter row is neither read nor written here, and a rebuild
removes it. A v0.27.10 build that finds no `spawns` row returns from its walk and relies
on markers; this build's next catch-up projects anything it missed.
