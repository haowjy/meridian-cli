"""`meridian spawn trace`: a work item's spawns as Markdown for a pull request comment.

A trace line never carries prompt text: a prompt's first line can name a private
project or path, and the pull request is public. Only ``--goal`` or ``--desc``, which the
spawner wrote as a label, is printed.
"""

from __future__ import annotations

import re
from collections.abc import Iterable
from pathlib import Path

from pydantic import BaseModel, ConfigDict

from meridian.lib.bootstrap.services import RuntimeReadContext
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.sink import OutputSink
from meridian.lib.core.util import FormatContext
from meridian.lib.ops.locate import resolve_spawn_targets
from meridian.lib.ops.work_attachment import resolve_work_id_argument
from meridian.lib.state.caller import same_runtime_root
from meridian.lib.state.spawn.model import SpawnRecord

from .links import Branch, SpawnLinks, group_spawns
from .roots import resolve_spawn_read_authority

TRACE_MARKER = "<!-- meridian:spawn-trace"


class SpawnTraceInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_ids: tuple[str, ...] = ()
    work: str | None = None
    checkout: str | None = None
    project_root: str | None = None


class TracePrimary(BaseModel):
    model_config = ConfigDict(frozen=True)

    chat_id: str | None
    spawn_id: str
    agent: str | None
    model: str | None


class TraceSpawn(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    agent: str | None
    model: str | None
    status: str
    label: str | None
    """The spawn's ``--goal``, else its ``--desc``; never its prompt."""
    children: tuple[TraceSpawn, ...] = ()


class TraceGroup(BaseModel):
    model_config = ConfigDict(frozen=True)

    primary: TracePrimary | None
    spawns: tuple[TraceSpawn, ...]


class SpawnTraceOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work_id: str | None
    spawn_count: int
    groups: tuple[TraceGroup, ...]
    markdown: str

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        return self.markdown


def _label(row: SpawnRecord) -> str | None:
    return (row.goal or row.desc or "").strip() or None


def _trace_spawn(branch: Branch) -> TraceSpawn:
    row = branch.row
    return TraceSpawn(
        spawn_id=row.id,
        agent=row.agent or None,
        model=row.model,
        status=row.status,
        label=_label(row),
        children=tuple(_trace_spawn(child) for child in branch.children),
    )


def _who(agent: str | None, model: str | None) -> str:
    return f"{agent or '-'}" + (f" ({model})" if model else "")


# GitHub notifies `@name` (a user or `@org/team`) anywhere but in code.
_MENTION = re.compile(r"(?<![\w`])@[\w/-]+")
_CODE_SPAN = re.compile(r"(`[^`]*`)")


def _quiet(label: str) -> str:
    # Quoting a mention inside an existing code span would end the span early
    # and put the mention back in plain text, where GitHub notifies.
    # An unpaired backtick would pair with one we add, so it is dropped.
    text = " ".join(label.split())
    if text.count("`") % 2:
        head, _, tail = text.rpartition("`")
        text = head + tail
    parts = _CODE_SPAN.split(text)
    return "".join(
        part if index % 2 else _MENTION.sub(lambda match: f"`{match.group()}`", part)
        for index, part in enumerate(parts)
    )


def _spawn_lines(spawn: TraceSpawn, depth: int) -> Iterable[str]:
    status = "" if spawn.status == "succeeded" else f" [{spawn.status}]"
    label = f": {_quiet(spawn.label)}" if spawn.label else ""
    yield f"{'  ' * depth}- {spawn.spawn_id} {_who(spawn.agent, spawn.model)}{status}{label}"
    for child in spawn.children:
        yield from _spawn_lines(child, depth + 1)


def _count(spawns: Iterable[TraceSpawn]) -> int:
    return sum(1 + _count(spawn.children) for spawn in spawns)


def render_trace(work_id: str | None, groups: tuple[TraceGroup, ...]) -> str:
    count = sum(_count(group.spawns) for group in groups)
    noun = "spawn" if count == 1 else "spawns"
    scope = f", work item `{work_id}`" if work_id else ""
    lines = [
        f"{TRACE_MARKER}{' ' + work_id if work_id else ''} -->",
        f"**Spawn trace**{scope}: {count} {noun}",
    ]
    if groups:
        lines.append("")
    for group in groups:
        primary = group.primary
        if primary is None:
            lines.append("- (no primary)")
        else:
            lines.append(
                f"- {primary.chat_id or primary.spawn_id} {_who(primary.agent, primary.model)}"
            )
        for spawn in group.spawns:
            lines.extend(_spawn_lines(spawn, 1))
    return "\n".join(lines)


def _inside(row: SpawnRecord, checkout: Path) -> bool:
    where = row.task_cwd or row.control_root
    return bool(where) and Path(where).resolve().is_relative_to(checkout)


def _named_scope(
    project_root: Path, runtime_root: Path | None, refs: tuple[str, ...]
) -> tuple[Path, list[str]]:
    targets = resolve_spawn_targets(project_root, refs, runtime_root=runtime_root)
    first = targets[0].runtime_root
    if any(not same_runtime_root(target.runtime_root, first) for target in targets):
        raise ValueError("The named spawns belong to different projects; name one project's.")
    return first, [str(target.spawn_id) for target in targets]


def spawn_trace_sync(
    payload: SpawnTraceInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnTraceOutput:
    _ = (ctx, sink)
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root, prepared=prepared
    )
    refs = tuple(ref.strip() for ref in payload.spawn_ids if ref.strip())
    named_ids: list[str] = []
    work_id: str | None = None  # set only when a work item is the scope
    if refs:
        if (payload.work or "").strip():
            raise ValueError("Pass spawn IDs or --work, not both: the IDs replace the work item.")
        runtime_root, named_ids = _named_scope(project_root, runtime_root, refs)
    else:
        work_id = resolve_work_id_argument(
            payload.work,
            usage="meridian spawn trace --work <work-id>",
            project_root=project_root,
            runtime_root=runtime_root,
        )
    if runtime_root is None:
        return SpawnTraceOutput(
            work_id=work_id, spawn_count=0, groups=(), markdown=render_trace(work_id, ())
        )

    links = SpawnLinks(runtime_root)
    seeds = (
        links.of_work(work_id)
        if work_id is not None
        else [spawn_id for spawn_id in named_ids if spawn_id in links]
    )
    selected = {*seeds, *(below for seed in seeds for below in links.descendants(seed))}
    if payload.checkout is not None:
        checkout = Path(payload.checkout).expanduser().resolve()
        selected = {
            spawn_id for spawn_id, row in links.records(selected).items() if _inside(row, checkout)
        }

    groups = tuple(
        TraceGroup(
            primary=(
                TracePrimary(
                    chat_id=group.heading.chat_id,
                    spawn_id=group.heading.id,
                    agent=group.heading.agent or None,
                    model=group.heading.model,
                )
                if group.heading is not None
                else None
            ),
            spawns=tuple(_trace_spawn(branch) for branch in group.branches),
        )
        for group in group_spawns(links, selected, links.primary_above)
    )
    return SpawnTraceOutput(
        work_id=work_id,
        spawn_count=sum(_count(group.spawns) for group in groups),
        groups=groups,
        markdown=render_trace(work_id, groups),
    )


__all__ = [
    "TRACE_MARKER",
    "SpawnTraceInput",
    "SpawnTraceOutput",
    "TraceGroup",
    "TracePrimary",
    "TraceSpawn",
    "spawn_trace_sync",
]
