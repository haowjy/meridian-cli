from __future__ import annotations

from pathlib import Path

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.state.history_index import HistoryIndex, indexed_spawn_scan
from meridian.lib.state.spawn_status import overlay_derived


def work_session_chat_ids(
    project_root: Path,
    runtime_root: Path,
    work_id: str,
    *,
    include_all: bool,
    deadline: float | None = None,
) -> set[str]:
    """Resolve chat IDs associated with a work item.

    ``include_all=True`` includes historical session attachments and stopped
    child spawns. ``include_all=False`` mirrors "active now" semantics.
    """

    normalized_work_id = work_id.strip()
    if not normalized_work_id:
        return set()

    chat_ids: set[str] = set()
    index = HistoryIndex(runtime_root)
    candidate_chats = index.work_chat_ids(normalized_work_id, deadline=deadline)
    if include_all:
        return candidate_chats

    for record in index.sessions(chat_ids=candidate_chats, deadline=deadline):
        if record.stopped_at is not None or record.record_mode == "historical":
            continue
        if record.active_work_id == normalized_work_id:
            chat_ids.add(record.chat_id)
    for spawn in overlay_derived(
        runtime_root,
        indexed_spawn_scan(runtime_root, work_id=normalized_work_id).records,
    ):
        if spawn.kind == "primary":
            continue
        if not is_active_spawn_status(spawn.status):
            continue
        if (spawn.work_id or "").strip() != normalized_work_id:
            continue
        chat_id = (spawn.chat_id or "").strip()
        if chat_id:
            chat_ids.add(chat_id)
    return chat_ids


__all__ = ["work_session_chat_ids"]
