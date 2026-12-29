# History and derived discovery

Files own history; SQLite is disposable. Lifecycle and control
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

`session_lineage` has one row per child chat, kind (`fork`, `from` or `moved`) and parent chat, for
primaries and spawns, from `SessionRecord.lineage`. It answers two questions: `lineage_edges` for `session browse`, which shows
only `fork` and `from` between two primaries, and `HistorySnapshot.continuations` for `meridian message`, which
follows all three kinds forward. Each link is recorded on the newer session only. A link to a chat
in another project is stored when that chat has a machine-wide ID (an older ID may also name a chat
here), but found only from the newer session's project.

## Removing older namespaces

`history_index_gc.py` removes a namespace older than this build's, run with the lock GC at
primary launch (after crash recovery) and in doctor. Newer ones stay: a newer build may run after
a downgrade. Locks cannot show an installed build that will query again, so the namespace must
also be idle a week, judged by the newest mtime across all its files. A query rewrites the
database's mtime, but a read-only snapshot touches only its `-wal` and `-shm`, and on `noatime`
mounts atime never moves, so checking the database alone would remove a
namespace still read through snapshots; atime is used only on mounts that record it. An older build that
queries after removal rebuilds its index (~6–7 s cold on a 2,500-spawn project). Removal holds
the namespace's catch-up, database and marker locks, unlinked last, and runs in an order that is
safe to stop at any step: the initialization latch first (left alone it would block the rebuild),
a non-empty WAL folded in before the database goes (a stale WAL would be replayed into a rebuilt
file), then the marker queue.

The cleanup names files only through `HistoryIndex`, `HistoryChanges`, and
`native_search_index_path` built with the older version, and finds versions on disk by the current
version's names with the version parts made variable, so a new versioned file is defined once, in
those modules. Older `native-search-v<N>.sqlite3` files follow the same one-week idle rule and
WAL-checkpoint-before-unlink sequence through `_remove_version`, rather than deleting on open, so
two Meridian builds side by side keep their own search indexes. A search index keeps no WAL or
SHM between operations (the last connection deletes them), so on `noatime` a read-only search
leaves no trace and "used" means "written". A build in use writes often enough: each search
re-indexes the sessions changed since its last one. A search index has no locks, so a build that
opens it in the moment between the idle check and the unlinks can lose it; that needs a week
idle first, and the index is a projection the build can rebuild. Namespace `(N, 0)` is a 0.10.x
build's, whose names had no `-sessions-v<M>` part (`history-v10.sqlite3`).

## Initialization and read budgets

Cold builds have a separate initialization budget and latch an exhausted build;
contention is not a persistent failure. Reads cannot treat incomplete index coverage
as a negative result. Streaming retries temporarily unavailable descendant evidence;
selected loose rows still require authoritative lifecycle reads.

## Discovering unmarked spawns

Spawns written by a build on another schema never mark this schema's queue. Catch-up
finds them by listing `spawns/`, gated by that directory's modification time, kept in the
`spawns-dir` cursor row (nanoseconds in `extent`). Publishing a spawn renames its staged
directory into `spawns/`, which changes the time, so a reserved ID is found when it is
published, whatever its number; nothing reads `spawn-id-counter`. The time is read before
listing. The `spawns-dir` cursor is not updated when a spawn's lock was busy, or when it is within two
seconds of the read (coarse-timestamp file systems), so the next catch-up lists again.
Each projected spawn row also stores `state_stamp` (`ino:mtime_ns:size` of `state.json`): catch-up
rereads any projected terminal row whose `state.json` stamp changed on disk (such as a reopen
written by an older build on another schema), and `spawn_ids_for_chats()` excludes a terminal row
only when its current disk stamp still matches. Recognized unsupported or retired spawn formats
(`SpawnStateNewer`, `SpawnStateObsolete`, `SpawnStateHistorical`) are skipped during projection so
they stay quarantined on direct reads without blocking healthy records.
Discovery projects only `p<digits>` names: a stray `p1.bak` with a `state.json` would
otherwise fail every catch-up. The full rebuild's `scan_spawn_ids` accepts any directory
with a `state.json`, so explicit non-`p` IDs are indexed by a rebuild but not found by
discovery; markers cover them for same-schema writers.

Builds on the same schema share the index file and ignore each other's cursor rows. An
older build's `spawns` counter row is neither read nor written here, and a rebuild
removes it. A v0.27.10 build that finds no `spawns` row returns from its walk and relies
on markers; this build's next catch-up projects anything it missed.
