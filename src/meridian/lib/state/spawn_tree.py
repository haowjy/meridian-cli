from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping, Sequence
from pathlib import Path

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.types import SpawnId
from meridian.lib.state import spawn_store
from meridian.lib.state.spawn.model import SpawnRecord


def iter_descendant_ids(root_id: str, children: Mapping[str, Sequence[str]]) -> Iterator[str]:
    """Every spawn below *root_id*, depth first; *children* maps a parent ID to its children."""

    # Persisted parent links may contain cycles, including one back to the root.
    visited = {root_id}
    stack = [root_id]
    while stack:
        for child_id in children.get(stack.pop(), ()):
            if child_id in visited:
                continue
            visited.add(child_id)
            yield child_id
            stack.append(child_id)


def iter_ancestor_ids(spawn_id: str, parent_of: Callable[[str], str | None]) -> Iterator[str]:
    """The spawns above *spawn_id*, nearest first."""

    seen = {spawn_id}
    parent_id = parent_of(spawn_id)
    while parent_id and parent_id not in seen:
        seen.add(parent_id)
        yield parent_id
        parent_id = parent_of(parent_id)


def _descendants(root_id: str, rows: Sequence[SpawnRecord]) -> list[SpawnRecord]:
    by_id = {row.id: row for row in rows}
    children: dict[str, list[str]] = {}
    for row in rows:
        if row.parent_id:
            children.setdefault(row.parent_id, []).append(row.id)
    return [by_id[spawn_id] for spawn_id in iter_descendant_ids(root_id, children)]


def collect_descendants(root_id: str, rows: Sequence[SpawnRecord]) -> list[SpawnRecord]:

    root = [row for row in rows if row.id == root_id][:1]
    return [*root, *_descendants(root_id, rows)]


def descendant_id_set(root_id: str, rows: Sequence[SpawnRecord]) -> set[str]:

    return {row.id for row in _descendants(root_id, rows)}


def active_descendants(
    runtime_root: Path,
    root_id: str | SpawnId,
) -> list[SpawnRecord]:
    """Selection for convergence uses stored status; liveness questions use read_derived."""

    rows = spawn_store.list_spawns(runtime_root).records
    return [
        child for child in _descendants(str(root_id), rows) if is_active_spawn_status(child.status)
    ]


__all__ = [
    "active_descendants",
    "collect_descendants",
    "descendant_id_set",
    "iter_ancestor_ids",
    "iter_descendant_ids",
]
