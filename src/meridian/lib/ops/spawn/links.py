"""Parent links and the grouping `spawn tree` and `spawn trace` share: each spawn under
its nearest shown ancestor, and each top-level spawn under a heading (usually its primary).
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from pathlib import Path

from meridian.lib.ops.work_membership import recorded_work_id
from meridian.lib.state.history_index import HistoryIndex
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import overlay_derived
from meridian.lib.state.spawn_tree import iter_ancestor_ids, iter_descendant_ids


@dataclass(frozen=True)
class Branch:
    row: SpawnRecord
    children: tuple[Branch, ...]


@dataclass(frozen=True)
class Group:
    """Spawns under one heading: a primary, a named root, or ``None`` for no primary."""

    heading: SpawnRecord | None
    branches: tuple[Branch, ...]


class SpawnLinks:
    """A project's parent links, read from the history index columns.

    A whole project's links cost a fraction of validating every record, so records are
    loaded only for the spawns a view shows.
    """

    def __init__(self, runtime_root: Path) -> None:
        self.runtime_root = runtime_root
        self._links = {link.spawn_id: link for link in HistoryIndex(runtime_root).spawn_links()}
        self._children: dict[str, list[str]] = {}
        for link in self._links.values():
            if link.parent_id:
                self._children.setdefault(link.parent_id, []).append(link.spawn_id)

    def __contains__(self, spawn_id: str) -> bool:
        return spawn_id in self._links

    def ancestors(self, spawn_id: str) -> Iterator[str]:
        return iter_ancestor_ids(spawn_id, self._parent_of)

    def _parent_of(self, spawn_id: str) -> str | None:
        link = self._links.get(spawn_id)
        return link.parent_id if link is not None else None

    def primary_above(self, spawn_id: str) -> str | None:
        """The primary a spawn runs under, whatever that primary's status or work item."""

        if self.is_primary(spawn_id):
            return spawn_id
        return next((up for up in self.ancestors(spawn_id) if self.is_primary(up)), None)

    def descendants(self, spawn_id: str) -> list[str]:
        return list(iter_descendant_ids(spawn_id, self._children))

    def of_work(self, work_id: str) -> list[str]:
        """The non-primary spawns recorded on a work item (a primary is a heading)."""

        return [
            link.spawn_id
            for link in self._links.values()
            if recorded_work_id(link.kind, link.work_id) == work_id
        ]

    def is_primary(self, spawn_id: str) -> bool:
        link = self._links.get(spawn_id)
        return link is not None and link.kind == "primary"

    def started(self, spawn_id: str) -> str:
        link = self._links.get(spawn_id)
        return link.started if link is not None else ""

    def records(self, spawn_ids: Iterable[str]) -> dict[str, SpawnRecord]:
        """The records of these spawns, with derived status."""

        wanted = set(spawn_ids)
        if not wanted:
            return {}
        rows = HistoryIndex(self.runtime_root).spawns(spawn_id=wanted)
        return {row.id: row for row in overlay_derived(self.runtime_root, rows)}


def group_spawns(
    links: SpawnLinks,
    selected: Iterable[str],
    heading_of: Callable[[str], str | None],
) -> tuple[Group, ...]:
    """Nest each spawn under its nearest selected ancestor; the rest go under a heading.

    Primaries are headings, never rows. Groups run oldest primary first, then
    ``(no primary)``; spawns oldest first.
    """

    ids = sorted(
        {spawn_id for spawn_id in selected if not links.is_primary(spawn_id)}, key=links.started
    )
    chosen = set(ids)
    children: dict[str, list[str]] = {}
    grouped: dict[str | None, list[str]] = {}
    for spawn_id in ids:
        holder = next((up for up in links.ancestors(spawn_id) if up in chosen), None)
        if holder is None:
            grouped.setdefault(heading_of(spawn_id), []).append(spawn_id)
        else:
            children.setdefault(holder, []).append(spawn_id)
    rows = links.records([*ids, *(heading for heading in grouped if heading is not None)])

    def branch(spawn_id: str) -> Branch:
        return Branch(rows[spawn_id], tuple(branch(child) for child in children.get(spawn_id, ())))

    order = sorted((heading for heading in grouped if heading is not None), key=links.started)
    groups = [Group(rows[heading], tuple(map(branch, grouped[heading]))) for heading in order]
    if None in grouped:
        groups.append(Group(None, tuple(map(branch, grouped[None]))))
    return tuple(groups)


__all__ = ["Branch", "Group", "SpawnLinks", "group_spawns"]
