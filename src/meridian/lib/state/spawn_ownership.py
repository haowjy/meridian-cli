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


def owned_parent_ids(
    runtime_root: Path,
    current: SpawnRecord | None,
    *,
    snapshot: history_index.HistorySnapshot | None = None,
) -> tuple[str, ...]:
    """The parents whose children the session running ``current`` is owed.

    Read from its own row, never ``MERIDIAN_CHAT_ID``: that names the conversation that
    launched a child, and a child started outside any session has none.
    """

    if current is None:
        return ()
    chat_id = spawn_owner_chat_id(current)
    if current.kind != "primary" or chat_id is None:
        return (current.id,)
    # A resumed primary must deliver background results owed by earlier generations.
    index = snapshot if snapshot is not None else history_index.HistoryIndex(runtime_root)
    generations = index.spawns(owner_chat_id=chat_id, kind="primary", oldest_first=True)
    return tuple(dict.fromkeys((*(row.id for row in generations), current.id)))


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


__all__ = ["is_owed_child", "owed_launches", "owned_parent_ids"]
