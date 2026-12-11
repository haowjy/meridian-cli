from __future__ import annotations

from pathlib import Path

from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, is_active_spawn_status
from meridian.lib.state import session_store
from meridian.lib.state.history_index import (
    HistoryIndex,
    HistorySnapshot,
    indexed_session_records,
)
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import overlay_derived
from meridian.lib.state.spawn_store import SpawnScan


def active_session_work_ids(runtime_root: Path) -> dict[str, str]:
    """Map each active chat to its work item through the history index."""
    attached: dict[str, str] = {}
    for record in indexed_session_records(
        runtime_root, set(session_store.list_active_sessions(runtime_root))
    ):
        active_work_id = (record.active_work_id or "").strip()
        if active_work_id:
            attached[record.chat_id] = active_work_id
    return attached


def recorded_work_id(kind: str, work_id: str | None) -> str | None:
    """The work item a non-primary spawn belongs to: the one its record names.

    A primary's work item is its session's, which its record doesn't carry.
    """
    if kind == "primary":
        return None
    return (work_id or "").strip() or None


def spawn_work_id(spawn: SpawnRecord, active_work_ids: dict[str, str]) -> str | None:
    """Return the work item a spawn belongs to, or None.

    A primary spawn's attachment is its session's, so it belongs to a work item only
    while the spawn is active. Any other spawn belongs to its recorded `work_id`.
    """
    if spawn.kind == "primary":
        chat_id = (spawn.chat_id or "").strip()
        if not chat_id or not is_active_spawn_status(spawn.status):
            return None
        return active_work_ids.get(chat_id)
    return recorded_work_id(spawn.kind, spawn.work_id)


def active_spawns(runtime_root: Path) -> list[SpawnRecord]:
    """Every spawn currently active, with derived status applied."""
    rows = HistoryIndex(runtime_root).spawns(status=set(ACTIVE_SPAWN_STATUSES))
    overlaid = overlay_derived(runtime_root, SpawnScan.ordered(rows, ()).records)
    return [row for row in overlaid if is_active_spawn_status(row.status)]


def _work_spawns_on(
    runtime_root: Path,
    work_id: str,
    snap: HistorySnapshot,
) -> list[SpawnRecord]:
    candidates = {row.id: row for row in snap.spawns(work_id=work_id)}
    candidates.update(
        (row.id, row) for row in snap.spawns(kind="primary", status=set(ACTIVE_SPAWN_STATUSES))
    )
    rows = overlay_derived(runtime_root, SpawnScan.ordered(tuple(candidates.values()), ()).records)
    has_active_primary = any(
        row.kind == "primary" and is_active_spawn_status(row.status) for row in rows
    )
    active_work_ids: dict[str, str] = {}
    if has_active_primary:
        active_chats = set(session_store.list_active_sessions(runtime_root))
        for record in snap.sessions(chat_ids=active_chats):
            active_work_id = (record.active_work_id or "").strip()
            if active_work_id:
                active_work_ids[record.chat_id] = active_work_id
    return [row for row in rows if spawn_work_id(row, active_work_ids) == work_id]


def work_spawns(
    runtime_root: Path,
    work_id: str,
    *,
    snapshot: HistorySnapshot | None = None,
) -> list[SpawnRecord]:
    """Every spawn associated with a work item, with derived status applied.

    A non-primary spawn is indexed by its recorded work id. An active primary is
    attached through its session, so it comes from the active set instead; the
    membership rule decides which candidates actually belong to the item.
    """
    if snapshot is not None:
        return _work_spawns_on(runtime_root, work_id, snapshot)
    with HistoryIndex(runtime_root).snapshot() as snap:
        return _work_spawns_on(runtime_root, work_id, snap)
