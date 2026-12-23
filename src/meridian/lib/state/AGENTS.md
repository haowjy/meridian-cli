# State layer

File-backed authority for runtime state; SQLite is only a rebuildable projection.
Contracts: [.context/CONTEXT.md](.context/CONTEXT.md). `project_identity.py` is the only
identity reader and writer.

## Lock Order

The one statement of cross-store lock order; other docs link here. Outer to inner:

1. history mutation gate (`locks/history-mutation.lock`, shared; index rebuild holds it
   exclusive)
2. `spawns_flock`, only for spawn ID allocation, initial row publication, and staging GC
3. `locks/spawns/<id>.lock` (`write_state_locked()`)
4. `locks/process-scopes/<id>.lock` (process-scope projection)

`locks/machine.lock` (identity rename) and `locks/machines.lock` (saved list) are leaf locks:
nothing else is taken while holding either, and neither is held across an SSH call.

Sessions take gate shared, then `sessions.jsonl.flock`, only through
`session_store.session_writes()`; never take `sessions_flock` alone. `work-store.flock`
and the session pair are never held together, in either order: a command that changes
both runs them as sequential steps, work store first (`ops/work_attachment.attach_executions`).
`inbox.lock` (`lib/inbox/store.py`, the machine inbox) is a
leaf: held with no other lock, for one write, take, release, offer record or prune
deletion at a time, and never unlinked; read the spawn store before taking it. Cross-leaf composition (spawn lock +
projection lock) lives in `spawn_aggregate.py`, not in either leaf repository. Pending
reaper cleanup claims make its published-row deletion seam skip the row until cleanup
completes or the claim is cleared. Per-spawn mutations never take
`spawns_flock`.

**Stable lock inodes.** Lock files are unlinked only by `unlink_validated_lock()` under a
fresh, non-reentrant, validated exclusive acquisition, immediately before release (the
`lock_gc.py` seam and cleaned session locks). Never unlink at ordinary release or inside
a reentrant frame: a lock left held on the orphaned inode lets another contender validate
against a recreated inode (split-brain).

## Rules that prevent corruption

Use the locked spawn mutation seam; a preflight read cannot decide a transition.
Writers that can outlive deletion use `published_artifact_lock()` or
`mutate_published_spawn_artifact()` so they do not recreate a deleted spawn.
A launch's terminal usage must be per-launch: `reopen_spawn` folds it into
`prior_usage`, so cumulative totals would double count.

## Launch lock

`launch_lock.py` owns the non-reentrant runner-lifetime flock (`spawns/<id>/launch.lock`).
The background worker inherits the same open-file description (`dup`/`pass_fds`), then
restores close-on-exec. Release by closing descriptors; never `LOCK_UN`, which unlocks the
worker too. Harnesses never inherit it. `LaunchSlot` creates the lock before ID
allocation; `bind_staged()` returns the `LaunchHandle`. A missing lock leaves the row's
stored status unchanged, never finalized from PID evidence. Low-level seeding without a
`LaunchSlot` leaves the row lockless. For an active lock-backed row, a free lock derives success
from a durable report, cancellation from a cancel intent, or failure otherwise. Details:
[.context/CONTEXT.md](.context/CONTEXT.md).

## Status and reconciliation

- Readers get status only from `spawn_status.py` (`read_derived()`, `overlay_derived()`);
  they may return in-memory terminal status but never persist or terminate processes.
- Cancel and destruction selection use stored status until dead-launch finalization
  persists an outcome. Only a `Claimed` result from `claim_dead_launch()` authorizes
  `SpawnApplicationService.finalize_dead_launch()`, the sole writer of a dead lock-backed
  launch's outcome.
- `reconcile_active_spawn()` (`lib/spawn/reaper.py`; doctor repair, root depth only; see `core/depth.py`) persists
  the outcome first, then terminates claimed, birth-validated scopes. Unknown identity or
  access errors never authorize primary scope termination. Read-only projected status is
  not authorization to terminate.

## History index

Use `history_index.py` for filtered discovery, read-only session lookups, and candidate
narrowing outside `session_writes()` and the history mutation gate
(`locks/history-mutation.lock`):
- `indexed_chat_record` (one chat -> `SessionRecord | None`), `indexed_chat_generations`
  (one chat -> `tuple[SessionRecord, ...]`), `indexed_session_records` (chat IDs ->
  `list[SessionRecord]`), and `indexed_last_executed_model` fall back to `session_store`
  on index or catch-up errors (`HistoryIndexIncomplete`).
- `HistoryIndex.snapshot()` runs one catch-up and holds a single read-only SQLite
  transaction across multiple index queries (`spawns`, `sessions`, `owed_launches`,
  `descendant_projection`) in the same read path.
- `indexed_spawn_ids_for_chats` narrows loose spawn candidates for chat-scoped operations
  (returning `None` on index errors so callers fall back to scanning `spawns/`). Callers
  that mutate, cancel, or reclaim targets still verify each candidate authoritatively on disk.

Never call `HistoryIndex` inside `session_writes()` or the history mutation gate: catch-up
takes `catchup_lock` outside the gate, so calling it inside inverts lock order. Keep
mutations under `session_writes()` on direct `session_store` reads. Indexed writers mark
the source before mutating files; SQLite is never a writer dependency. Never migrate an
index in place: a new `SCHEMA_VERSION` or session event version builds a new file from
`sessions.jsonl` and spawn files. Read [.context/history.md](.context/history.md) before
changing locks, projection, or transcript retry.

## Policies

`policy_store.py` stores resolved `LaunchPolicySnapshot` payloads content-addressed under
`policies/<sha256>.json` and returns the 64-hex digest. Always call `write_policy()` before
persisting a `launch_policy_hash` in `state.json` or `sessions.jsonl`; `write_policy()` repairs
a missing or hash-mismatched blob, and `read_policy()` verifies SHA-256 on every read. Readers
resolve via `get_spawn_launch_policy_snapshot()` / `get_session_launch_policy_snapshot()`; replay
and control callers pass `strict=True` so an unrecoverable `launch_policy_hash` raises
`LaunchPolicyUnavailable` rather than falling back to a default policy. `compact_inline_policies()`
runs in `meridian doctor` (terminal, launch-lock-uncontended spawns and stopped sessions only;
preserving unknown/future/conflicting rows verbatim; staging `sessions.jsonl` mode `0600` via
`atomic_replace`).

## Sessions

A chat keeps one `(harness, native_store, harness_session_id)` binding: absent fields
can be filled, but bound fields cannot be replaced except by a store `relocate` row.
`update_session_harness_id` returns `BindOutcome` from `native_binding.bind`, and callers
mirror its accepted ID. Per-operation session reads and all appends use the keyed seam in
`session_store.py`; multi-chat reads use one `chats_rows` pass. Unsupported-version rows are skipped with a warning; scoped appends
refuse them.

## Work items

The location says whether an item is active; `work_repository.move_work_dir()` is the one
active↔archive move (refuses when both copies exist, never deletes one). All work mutations
go through `work_repository` under `work-store.flock`.

Related: [spawn/AGENTS.md](spawn/AGENTS.md), [../harness/AGENTS.md](../harness/AGENTS.md),
[../launch/AGENTS.md](../launch/AGENTS.md).
