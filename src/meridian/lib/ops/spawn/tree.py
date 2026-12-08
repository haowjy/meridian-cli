"""`meridian spawn tree`: a primary and the spawns under it.

The grouping here, each spawn under its nearest shown ancestor and each top-level spawn
under its primary, is shared with `spawn trace` (`trace.py`).
"""

from __future__ import annotations

from collections import Counter
from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from meridian.lib.bootstrap.services import RuntimeReadContext
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.sink import OutputSink
from meridian.lib.core.spawn_start import resolve_spawn_display_label
from meridian.lib.core.util import FormatContext
from meridian.lib.ops.locate import resolve_spawn_target
from meridian.lib.ops.work_attachment import resolve_current_work_alias
from meridian.lib.state.history_index import HistoryIndex
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import overlay_derived

from .roots import resolve_caller_spawn_id, resolve_spawn_read_authority

# --- Grouping, shared with `spawn trace` ---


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
        # Persisted parent links may contain cycles.
        seen = {spawn_id}
        link = self._links.get(spawn_id)
        while link is not None and link.parent_id and link.parent_id not in seen:
            seen.add(link.parent_id)
            yield link.parent_id
            link = self._links.get(link.parent_id)

    def primary_above(self, spawn_id: str) -> str | None:
        """The primary a spawn runs under, whatever that primary's status or work item."""

        if self.is_primary(spawn_id):
            return spawn_id
        return next((up for up in self.ancestors(spawn_id) if self.is_primary(up)), None)

    def descendants(self, spawn_id: str) -> list[str]:
        found: list[str] = []
        seen = {spawn_id}
        stack = [spawn_id]
        while stack:
            for child in self._children.get(stack.pop(), ()):
                if child not in seen:
                    seen.add(child)
                    found.append(child)
                    stack.append(child)
        return found

    def of_work(self, work_id: str) -> list[str]:
        """The non-primary spawns recorded on a work item (a primary is a heading)."""

        return [
            link.spawn_id
            for link in self._links.values()
            if link.work_id == work_id and link.kind != "primary"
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


def _branch_size(branch: Branch) -> int:
    return 1 + sum(_branch_size(child) for child in branch.children)


# --- `spawn tree` ---


class SpawnTreeInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str | None = None
    work: str | None = None
    depth: int | None = Field(default=1, ge=1)
    """Levels of spawns shown under each heading; ``None`` shows every level."""
    all_skills: bool = False
    project_root: str | None = None


class SpawnTreeNode(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    chat_id: str | None = None
    kind: str
    agent: str | None
    model: str | None
    status: str
    duration_secs: float | None
    launches: int
    requested_skills: tuple[str, ...] | None
    """The skills its spawner named with ``--skills``; ``None`` for a spawn from before
    Meridian recorded them."""
    skills: tuple[str, ...]
    desc: str | None
    nested: int = 0
    """Spawns below this one that ``--depth`` hides."""
    children: tuple[SpawnTreeNode, ...] = ()


class SpawnTreeGroup(BaseModel):
    model_config = ConfigDict(frozen=True)

    primary: SpawnTreeNode | None
    spawns: tuple[SpawnTreeNode, ...]


class SpawnTreeOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work_id: str | None
    groups: tuple[SpawnTreeGroup, ...]
    total: int
    statuses: dict[str, int]
    all_skills: bool = Field(default=False, exclude=True)

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        from meridian.lib.core.formatting import tabular

        lines: list[str] = []
        for group in self.groups:
            lines.append(_heading_line(group.primary))
            rows = [
                row
                for index, node in enumerate(group.spawns)
                for row in _tree_rows(
                    node, "", last=index == len(group.spawns) - 1, all_skills=self.all_skills
                )
            ]
            if rows:
                lines.append(tabular(rows, free_text=(len(rows[0]) - 1,)))
            else:
                lines.append("(no spawns)")
        counts = ", ".join(f"{count} {status}" for status, count in self.statuses.items())
        noun = "spawn" if self.total == 1 else "spawns"
        summary = f"{self.total} {noun}" + (f" ({counts})" if counts else "")
        lines.extend(["", f"{summary} · PR trace: meridian spawn trace"])
        return "\n".join(lines)


def _duration_text(seconds: float | None) -> str:
    if seconds is None:
        return "-"
    total = int(seconds)
    hours, rest = divmod(total, 3600)
    minutes, secs = divmod(rest, 60)
    if hours:
        return f"{hours}h{minutes:02d}m"
    if minutes:
        return f"{minutes}m{secs:02d}s"
    return f"{secs}s"


def _heading_line(node: SpawnTreeNode | None) -> str:
    if node is None:
        return "(no primary)"
    ident = f"{node.chat_id} / {node.spawn_id}" if node.chat_id else node.spawn_id
    model = f" ({node.model})" if node.model else ""
    return f"{ident}  {node.agent or '-'}{model}  [{node.status}]"


def _tree_rows(
    node: SpawnTreeNode, indent: str, *, last: bool, all_skills: bool
) -> list[list[str]]:
    skills = node.skills if all_skills else node.requested_skills
    marks: list[str] = []
    if node.nested:
        marks.append(f"(+{node.nested} nested)")
    if node.launches > 1:
        marks.append(f"({node.launches} launches)")
    row = [
        f"{indent}{'└─' if last else '├─'} {node.spawn_id}",
        node.agent or "-",
        node.model or "-",
        node.status,
        _duration_text(node.duration_secs),
        "-" if skills is None else " ".join(f"+{name}" for name in skills),
        " ".join(marks),
        node.desc or "-",
    ]
    child_indent = f"{indent}{'   ' if last else '│  '}"
    rows = [row]
    for index, child in enumerate(node.children):
        rows.extend(
            _tree_rows(
                child, child_indent, last=index == len(node.children) - 1, all_skills=all_skills
            )
        )
    return rows


class _LaunchRequest(BaseModel):
    """The part of a launch's ``params.json`` the tree reads; older builds omit it."""

    requested_skills: tuple[str, ...] | None = None


def _requested_skills(runtime_root: Path, row: SpawnRecord) -> tuple[str, ...] | None:
    try:
        raw = LaunchPaths.first(runtime_root, row).params.read_bytes()
        return _LaunchRequest.model_validate_json(raw).requested_skills
    except (OSError, ValidationError):
        return None


def _elapsed(row: SpawnRecord, now: datetime) -> float | None:
    finished = row.total_usage.duration_secs
    if finished is not None or not is_active_spawn_status(row.status):
        return finished
    try:
        started = datetime.fromisoformat(row.started_at or "")
    except ValueError:
        return None
    return max((now - started).total_seconds(), 0.0)


def _node(
    runtime_root: Path,
    row: SpawnRecord,
    *,
    children: tuple[SpawnTreeNode, ...] = (),
    nested: int = 0,
    now: datetime,
) -> SpawnTreeNode:
    primary = row.kind == "primary"
    return SpawnTreeNode(
        spawn_id=row.id,
        chat_id=row.chat_id if primary else None,
        kind=row.kind,
        agent=row.agent or None,
        model=row.model,
        status=row.status,
        duration_secs=_elapsed(row, now),
        launches=row.launch_number,
        requested_skills=None if primary else _requested_skills(runtime_root, row),
        skills=row.skills,
        desc=resolve_spawn_display_label(row.goal, row.desc, row.display_label),
        nested=nested,
        children=children,
    )


def _tree_node(
    runtime_root: Path, branch: Branch, *, levels: int | None, now: datetime
) -> SpawnTreeNode:
    if levels is not None and levels <= 1:
        nested = sum(_branch_size(child) for child in branch.children)
        return _node(runtime_root, branch.row, nested=nested, now=now)
    deeper = None if levels is None else levels - 1
    children = tuple(
        _tree_node(runtime_root, child, levels=deeper, now=now) for child in branch.children
    )
    return _node(runtime_root, branch.row, children=children, now=now)


def spawn_tree_sync(
    payload: SpawnTreeInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnTreeOutput:
    _ = sink
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root, prepared=prepared
    )
    work_id = resolve_current_work_alias(
        payload.work,
        usage="meridian spawn tree --work <work-id>",
        project_root=project_root,
        runtime_root=runtime_root,
    )
    named = (payload.ref or "").strip()
    root_id: str | None = None
    if named or work_id is None:
        target = resolve_spawn_target(
            project_root, named or resolve_caller_spawn_id(None, ctx), runtime_root=runtime_root
        )
        runtime_root, root_id = target.runtime_root, str(target.spawn_id)
    if runtime_root is None:
        return SpawnTreeOutput(work_id=work_id, groups=(), total=0, statuses={})

    links = SpawnLinks(runtime_root)
    if root_id is not None:
        if root_id not in links:
            raise ValueError(f"Spawn {root_id} is not in this project's history.")
        if not named:  # the caller's own tree is its primary's
            root_id = links.primary_above(root_id) or root_id
        selected = links.descendants(root_id)
        if work_id is not None:
            selected = list(set(selected) & set(links.of_work(work_id)))
        anchor = root_id
        groups = group_spawns(links, selected, lambda _spawn_id: anchor) or (
            Group(links.records([root_id])[root_id], ()),
        )
    else:
        assert work_id is not None
        groups = group_spawns(links, links.of_work(work_id), links.primary_above)

    now = datetime.now(UTC)
    shown = [branch.row for group in groups for branch in _walk(group.branches)]
    return SpawnTreeOutput(
        work_id=work_id,
        groups=tuple(
            SpawnTreeGroup(
                primary=(
                    _node(runtime_root, group.heading, now=now)
                    if group.heading is not None
                    else None
                ),
                spawns=tuple(
                    _tree_node(runtime_root, branch, levels=payload.depth, now=now)
                    for branch in group.branches
                ),
            )
            for group in groups
        ),
        total=len(shown),
        statuses=dict(Counter(row.status for row in shown).most_common()),
        all_skills=payload.all_skills,
    )


def _walk(branches: Iterable[Branch]) -> Iterable[Branch]:
    for branch in branches:
        yield branch
        yield from _walk(branch.children)


__all__ = [
    "Branch",
    "Group",
    "SpawnLinks",
    "SpawnTreeGroup",
    "SpawnTreeInput",
    "SpawnTreeNode",
    "SpawnTreeOutput",
    "group_spawns",
    "spawn_tree_sync",
]
