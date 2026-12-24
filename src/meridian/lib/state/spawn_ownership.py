from __future__ import annotations

from collections.abc import Collection
from pathlib import Path

from meridian.lib.state import history_index
from meridian.lib.state.session_identity import spawn_owner_chat_id
from meridian.lib.state.spawn.model import BACKGROUND_LAUNCH_MODE, SpawnRecord
from meridian.lib.state.spawn_observations import LaunchKey


def is_owed_child(row: SpawnRecord) -> bool:
    # A foreground launcher already saw the result; Pi mirrors this rule.
    return row.launch_mode == BACKGROUND_LAUNCH_MODE


def is_live_chat_primary(row: SpawnRecord | None, *, chat_id: str) -> bool:

    return row is not None and row.kind == "primary" and spawn_owner_chat_id(row) == chat_id


def owned_parent_ids(
    runtime_root: Path,
    current: SpawnRecord | None,
    *,
    chat_id: str,
    caller_spawn_id: str,
    snapshot: history_index.HistorySnapshot | None = None,
) -> tuple[str, ...]:
    # A resumed primary must deliver background results owed by earlier generations.
    if current is not None and current.kind != "primary":
        return (caller_spawn_id,)
    if not is_live_chat_primary(current, chat_id=chat_id):
        return ()
    if snapshot is not None:
        generations = snapshot.spawns(
            owner_chat_id=chat_id,
            kind="primary",
            oldest_first=True,
        )
    else:
        generations = history_index.HistoryIndex(runtime_root).spawns(
            owner_chat_id=chat_id,
            kind="primary",
            oldest_first=True,
        )
    return tuple(dict.fromkeys((*(row.id for row in generations), caller_spawn_id)))


def owed_launches(
    snapshot: history_index.HistorySnapshot, parent_ids: Collection[str]
) -> tuple[LaunchKey, ...]:
    parents = set(parent_ids)
    if not parents:
        return ()
    moved = snapshot.owed_launches(parents)
    children = snapshot.spawns(parent_id=parents, oldest_first=True)
    return tuple(
        dict.fromkeys(
            (
                *(LaunchKey(*item) for item in moved),
                *(LaunchKey.of(row) for row in children if is_owed_child(row)),
            )
        )
    )


__all__ = ["is_live_chat_primary", "is_owed_child", "owed_launches", "owned_parent_ids"]
