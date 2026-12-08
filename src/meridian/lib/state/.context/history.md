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
A session row stores the record as its build's model dumps it, so a field an older build
drops needs a new version: version 16 keeps `mux_terminal`, which 0.35 strips.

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
