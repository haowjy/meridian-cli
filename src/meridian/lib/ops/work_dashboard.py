from __future__ import annotations

from pathlib import Path

from pydantic import BaseModel, ConfigDict, Field, RootModel

from meridian.lib.context.resolved import IndexedContextBackend
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.formatting import kv_block, tabular
from meridian.lib.core.refs import is_spawn_id
from meridian.lib.core.spawn_start import resolve_spawn_display_label
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.runtime import ResolvedRoots, resolve_roots_for_read
from meridian.lib.ops.work_attachment import (
    CURRENT_WORK_ID,
    resolve_work_id_argument,
    resolve_work_reference,
)
from meridian.lib.state import session_store, work_store
from meridian.lib.state.spawn.model import SpawnRecord

NO_WORK_ITEM_TEXT = "No work item attached; start one with `meridian work start`"


def _display_path(project_root: Path, path: Path) -> str:
    try:
        return path.relative_to(project_root).as_posix()
    except ValueError:
        return path.as_posix()


def _spawn_id_sort_key(spawn_id: str) -> tuple[int, str]:
    if is_spawn_id(spawn_id):
        return (int(spawn_id[1:]), spawn_id)
    return (10**9, spawn_id)


def _spawn_label(spawn: SpawnRecord) -> str:
    """Prefer goal over desc for display — goal is the completion contract."""
    label = resolve_spawn_display_label(spawn.goal, spawn.desc, spawn.display_label)
    if label:
        return " ".join(label.split())
    if spawn.kind == "primary":
        return "(primary)"
    return ""


def _truncated_goal(goal: str | None, *, max_len: int = 80) -> str:
    if goal is None:
        return ""
    normalized = " ".join(goal.split())
    if len(normalized) <= max_len:
        return normalized
    if max_len <= 1:
        return "…"
    return normalized[: max_len - 1].rstrip() + "…"


class WorkDashboardSpawn(BaseModel):
    model_config = ConfigDict(frozen=True)

    id: str
    model: str
    status: str
    desc: str = ""


def _dashboard_spawn(spawn: SpawnRecord) -> WorkDashboardSpawn:
    return WorkDashboardSpawn(
        id=spawn.id,
        model=(spawn.model or "").strip() or "-",
        status=spawn.status,
        desc=_spawn_label(spawn),
    )


def _format_spawn_rows(spawns: tuple[WorkDashboardSpawn, ...], *, indent: str) -> list[str]:
    if not spawns:
        return [f"{indent}(no spawns)"]

    return tabular(
        [[spawn.id, spawn.model, spawn.status, spawn.desc] for spawn in spawns],
        free_text=(3,),
        indent=indent,
    ).splitlines()


class WorkSessionItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    chat_id: str
    harness: str
    harness_session_id: str
    status: str
    model: str
    agent: str


def _format_session_rows(sessions: tuple[WorkSessionItem, ...], *, indent: str) -> list[str]:
    if not sessions:
        return [f"{indent}(no sessions)"]

    rows = [["chat_id", "harness", "status", "model", "harness_session_id"]]
    rows.extend(
        [
            [
                session.chat_id,
                session.harness,
                session.status,
                session.model,
                session.harness_session_id,
            ]
            for session in sessions
        ]
    )
    return [f"{indent}{line}" for line in tabular(rows).splitlines()]


def work_dir_display(project_root: Path, project_state_dir: Path, work_id: str) -> str:
    return _display_path(project_root, work_store.work_scratch_dir(project_state_dir, work_id))


def _display_worktree_path(worktree_path: str, project_root: Path) -> str:
    try:
        wt = Path(worktree_path)
        rel = wt.relative_to(project_root.parent)
        return f"../{rel.as_posix()}"
    except ValueError:
        return worktree_path


class WorkDashboardItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    status: str
    goal: str | None = None
    task_dir: str | None = None
    spawns: tuple[WorkDashboardSpawn, ...] = ()
    worktree_display: str | None = None  # display-friendly path, pre-computed; None = no worktree
    worktree_exists: bool | None = None  # None = no worktree; True/False = exists/missing
    worktree_pending: bool = False  # creation interrupted


class WorkDashboardInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    project_root: str | None = None


class WorkDashboardOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    items: tuple[WorkDashboardItem, ...] = ()
    ungrouped_spawns: tuple[WorkDashboardSpawn, ...] = ()
    warnings: tuple[str, ...] = ()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        lines = ["ACTIVE ACTIVITY"]
        if not self.items and not self.ungrouped_spawns:
            lines.append("  (no active spawns)")
            if self.warnings:
                lines.append("")
                for warning in self.warnings:
                    lines.append(f"warning: {warning}")
            return "\n".join(lines)

        has_spawns = False

        for item in self.items:
            goal = _truncated_goal(item.goal)
            cells = [item.name, item.status] + ([goal] if goal else [])
            lines.append(tabular([cells], free_text=tuple(range(1, len(cells))), indent="  "))
            if item.task_dir is not None:
                lines.append(f"    Task dir: {item.task_dir}")
            lines.extend(_format_spawn_rows(item.spawns, indent="    "))
            if item.spawns:
                has_spawns = True
            lines.append("")

        if self.ungrouped_spawns:
            lines.append("  (no work)")
            lines.extend(_format_spawn_rows(self.ungrouped_spawns, indent="    "))
            has_spawns = True
            lines.append("")

        if lines[-1] == "":
            lines.pop()
        if has_spawns:
            lines.append("")
            lines.append(f"Run `{command_for_reader('meridian spawn show <id>')}` for details.")
        if self.warnings:
            lines.append("")
            for warning in self.warnings:
                lines.append(f"warning: {warning}")
        return "\n".join(lines)


class WorkListItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    status: str
    goal: str | None = None
    description: str
    created_at: str


class WorkListInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    done_only: bool = False
    limit: int = 10
    all_archived: bool = False
    project_root: str | None = None


class WorkListOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    items: tuple[WorkListItem, ...] = ()
    warnings: tuple[str, ...] = ()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        lines: list[str] = []
        if not self.items:
            lines.append("(no work items)")
        else:
            rows = [["name", "status", "created"]]
            rows.extend([[item.name, item.status, item.created_at] for item in self.items])
            lines.append(tabular(rows, free_text=(1,)))
        if self.warnings:
            lines.append("")
            for warning in self.warnings:
                lines.append(f"warning: {warning}")
        return "\n".join(lines)


class WorkShowInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work_id: str = ""
    project_root: str | None = None


class WorkShowOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    status: str
    goal: str | None = None
    description: str
    created_at: str
    work_dir: str
    task_dir: str | None = None
    spawns: tuple[WorkDashboardSpawn, ...] = ()  # active spawns only
    spawn_counts: dict[str, int] = {}  # every associated spawn, by status
    sessions: tuple[WorkSessionItem, ...] = ()
    worktree_path: str | None = None  # full absolute path; None = no worktree
    worktree_exists: bool | None = None  # None = no worktree; True/False = exists/missing
    worktree_pending: bool = False  # creation interrupted
    warning: str | None = None
    # The item's project, for the commands a reader on another machine runs.
    project_root: Path | None = Field(default=None, exclude=True)

    def to_cli_wire(self) -> dict[str, object]:
        wire: dict[str, object] = {
            "name": self.name,
            "status": self.status,
            "description": self.description,
            "created_at": self.created_at,
            "work_dir": self.work_dir,
            "task_dir": self.task_dir,
            "spawns": [
                {
                    "id": spawn.id,
                    "status": spawn.status,
                    "model": spawn.model,
                    "desc": spawn.desc,
                }
                for spawn in self.spawns
            ],
            "spawn_counts": self.spawn_counts,
            "sessions": [
                {
                    "chat_id": session.chat_id,
                    "harness": session.harness,
                    "status": session.status,
                    "model": session.model,
                    "agent": session.agent,
                }
                for session in self.sessions
            ],
        }
        if self.goal is not None:
            wire["goal"] = self.goal
        if self.warning is not None:
            wire["warning"] = self.warning
        return wire

    def to_cli_output(
        self,
        *,
        format: str,
    ) -> object:
        if format != "json":
            return self
        return self.to_cli_wire()

    def key_values(self) -> list[tuple[str, str | None]]:
        """The item's key/value rows, as `work show` prints them above its tables."""

        return [
            ("Work", self.name),
            ("Status", self.status),
            ("Goal", self.goal or "(none)"),
            ("Description", self.description or "(none)"),
            ("Created", self.created_at),
            ("Dir", self.work_dir),
            ("Task dir", self.task_dir or "(project root)"),
        ]

    def spawn_list_command(self) -> str:
        """The command that lists every spawn associated with the item."""

        # `--view all` reserves slots for active rows, so the limit must
        # cover every associated spawn, not only the finished ones.
        hint_limit = sum(self.spawn_counts.values())
        return command_for_reader(
            f"meridian spawn list --work {self.name} --view all --limit {hint_limit}",
            project=self.project_root,
        )

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx

        lines = [kv_block(self.key_values())]
        finished = {
            status: count
            for status, count in self.spawn_counts.items()
            if not is_active_spawn_status(status)
        }
        if self.spawns or finished:
            lines.append("")
            lines.append("Active spawns:")
            if self.spawns:
                lines.extend(_format_spawn_rows(self.spawns, indent="  "))
            else:
                lines.append("  (no active spawns)")
            if finished:
                breakdown = ", ".join(f"{count} {status}" for status, count in finished.items())
                finished_total = sum(finished.values())
                lines.append(
                    f"  {finished_total} finished ({breakdown}): {self.spawn_list_command()}"
                )
        lines.append("")
        lines.append("Sessions:")
        lines.extend(_format_session_rows(self.sessions, indent="  "))
        return "\n".join(lines)


class WorkSessionsInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work_id: str = ""
    all: bool = False
    primary: bool = False
    project_root: str | None = None


class WorkSessionsOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    work_id: str
    sessions: tuple[WorkSessionItem, ...] = ()
    all: bool = False
    primary: bool = False

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        lines = _format_session_rows(self.sessions, indent="")
        if not self.all and not self.primary:
            lines.append("")
            lines.append("Use --all to include historical sessions.")
            lines.append("Use --primary to show only the primary handoff chain.")
        return "\n".join(lines)


def _work_sessions_for_work_id(
    project_root: Path,
    runtime_root: Path,
    work_id: str,
    *,
    include_all: bool,
    primary_only: bool = False,
) -> tuple[WorkSessionItem, ...]:
    from meridian.lib.ops.work_sessions import work_session_chat_ids
    from meridian.lib.state.history_index import indexed_session_records

    active_chat_ids = set(session_store.list_active_sessions(runtime_root))
    chat_ids = work_session_chat_ids(
        project_root,
        runtime_root,
        work_id,
        include_all=include_all,
    )
    records = indexed_session_records(runtime_root, chat_ids)
    if primary_only:
        records = [r for r in records if r.kind == "primary"]
    records.sort(key=lambda record: (record.started_at, record.chat_id))
    return tuple(
        WorkSessionItem(
            chat_id=record.chat_id,
            harness=(record.harness or "").strip() or "-",
            harness_session_id=(record.harness_session_id or "").strip() or "-",
            status="active" if record.chat_id in active_chat_ids else "stopped",
            model=(record.model or "").strip() or "-",
            agent=(record.agent or "").strip() or "-",
        )
        for record in records
    )


def work_dashboard_sync(
    payload: WorkDashboardInput,
    ctx: RuntimeContext | None = None,
) -> WorkDashboardOutput:
    _ = ctx
    roots = resolve_roots_for_read(payload.project_root)
    if roots is None:
        return WorkDashboardOutput()
    project_root = roots.project_root
    project_state_dir = roots.project_state_dir
    runtime_state_root = roots.runtime_root
    from meridian.lib.ops.work_membership import (
        active_session_work_ids,
        active_spawns,
        spawn_work_id,
    )
    from meridian.lib.state.history_index import indexed_session_records

    work_items, work_warnings = work_store.list_work_items(project_state_dir)
    items_by_name = {item.name: item for item in work_items}
    active_work_ids = active_session_work_ids(runtime_state_root, indexed_session_records)
    grouped: dict[str, list[WorkDashboardSpawn]] = {}
    ungrouped: list[WorkDashboardSpawn] = []

    for spawn in active_spawns(runtime_state_root):
        row = _dashboard_spawn(spawn)
        work_id = spawn_work_id(spawn, active_work_ids)
        if work_id:
            grouped.setdefault(work_id, []).append(row)
        else:
            ungrouped.append(row)

    items: list[WorkDashboardItem] = []
    for work_id in sorted(
        grouped,
        key=lambda name: (
            items_by_name[name].created_at if name in items_by_name else "9999",
            name,
        ),
    ):
        item = items_by_name.get(work_id)
        wt_path = work_store.path_here(item, "worktree.path").path if item is not None else None
        wt_pending = item.worktree_pending if item is not None else False
        wt_display: str | None = None
        wt_exists: bool | None = None
        if wt_path is not None:
            wt_display = _display_worktree_path(wt_path, project_root)
            wt_exists = Path(wt_path).is_dir()
        task_dir = work_store.task_dir_here(item).path if item is not None else None
        items.append(
            WorkDashboardItem(
                name=work_id,
                status=item.display_status if item is not None else "missing",
                goal=item.goal if item is not None else None,
                task_dir=task_dir.as_posix() if task_dir is not None else None,
                spawns=tuple(
                    sorted(grouped[work_id], key=lambda spawn: _spawn_id_sort_key(spawn.id))
                ),
                worktree_display=wt_display,
                worktree_exists=wt_exists,
                worktree_pending=wt_pending,
            )
        )

    return WorkDashboardOutput(
        items=tuple(items),
        ungrouped_spawns=tuple(sorted(ungrouped, key=lambda spawn: _spawn_id_sort_key(spawn.id))),
        warnings=tuple(work_warnings),
    )


def work_list_sync(
    payload: WorkListInput,
    ctx: RuntimeContext | None = None,
) -> WorkListOutput:
    _ = ctx
    roots = resolve_roots_for_read(payload.project_root)
    if roots is None:
        return WorkListOutput()
    project_state_dir = roots.project_state_dir
    if payload.done_only:
        items, warnings = work_store.list_archived_work_items(
            project_state_dir,
            limit=payload.limit,
            all_archived=payload.all_archived,
        )
    else:
        items, warnings = work_store.list_work_items(project_state_dir)
    return WorkListOutput(
        items=tuple(
            WorkListItem(
                name=item.name,
                status=item.display_status,
                goal=item.goal,
                description=item.description,
                created_at=item.created_at,
            )
            for item in items
        ),
        warnings=tuple(warnings),
    )


class WorkShowResult(RootModel[WorkShowOutput | None]):
    model_config = ConfigDict(frozen=True)


def work_show_sync(
    payload: WorkShowInput,
    ctx: RuntimeContext | None = None,
) -> WorkShowResult:
    _ = ctx
    roots = resolve_roots_for_read(payload.project_root)
    if roots is None:
        requested = payload.work_id.strip()
        if not requested or requested == CURRENT_WORK_ID:
            return WorkShowResult(root=None)
        raise ValueError(f"Work item '{requested}' not found")
    resolved_work_id = resolve_work_reference(
        payload.work_id,
        project_root=roots.project_root,
        runtime_root=roots.runtime_root,
        backend=IndexedContextBackend(),
    )
    if resolved_work_id is None:
        return WorkShowResult(root=None)
    return WorkShowResult(root=work_show_for(roots, resolved_work_id, include_sessions=True))


def work_show_for(roots: ResolvedRoots, work_id: str, *, include_sessions: bool) -> WorkShowOutput:
    """The item *work_id* names, once the caller has resolved which one.

    Without *include_sessions* the session rows stay empty so callers that never print
    them avoid loading session details.
    """

    from meridian.lib.ops.work_membership import work_spawns

    project_root = roots.project_root
    project_state_dir = roots.project_state_dir
    runtime_state_root = roots.runtime_root
    item = work_store.get_work_item(project_state_dir, work_id)
    if item is None:
        raise ValueError(f"Work item '{work_id}' not found")

    active_rows: list[WorkDashboardSpawn] = []
    spawn_counts: dict[str, int] = {}
    for spawn in work_spawns(runtime_state_root, item.name):
        spawn_counts[spawn.status] = spawn_counts.get(spawn.status, 0) + 1
        if is_active_spawn_status(spawn.status):
            active_rows.append(_dashboard_spawn(spawn))
    active_rows.sort(key=lambda spawn: _spawn_id_sort_key(spawn.id))

    wt_path = work_store.path_here(item, "worktree.path").path
    wt_exists: bool | None = None
    if wt_path is not None:
        wt_exists = Path(wt_path).is_dir()
    task_dir = work_store.task_dir_here(item)

    return WorkShowOutput(
        project_root=project_root,
        name=item.name,
        status=item.display_status,
        goal=item.goal,
        description=item.description,
        created_at=item.created_at,
        work_dir=work_dir_display(project_root, project_state_dir, item.name),
        task_dir=task_dir.path.as_posix() if task_dir.path is not None else None,
        warning=task_dir.note(project_root, project=project_root),
        spawns=tuple(active_rows),
        spawn_counts=dict(sorted(spawn_counts.items())),
        sessions=(
            _work_sessions_for_work_id(
                project_root,
                runtime_state_root,
                item.name,
                include_all=False,
            )
            if include_sessions
            else ()
        ),
        worktree_path=wt_path,
        worktree_exists=wt_exists,
        worktree_pending=item.worktree_pending,
    )


def work_sessions_sync(
    payload: WorkSessionsInput,
    ctx: RuntimeContext | None = None,
) -> WorkSessionsOutput:
    _ = ctx
    roots = resolve_roots_for_read(payload.project_root)
    if roots is None:
        resolved_work_id = payload.work_id.strip()
        if not resolved_work_id:
            raise ValueError("Work ID is required.")
        raise ValueError(f"Work item '{resolved_work_id}' not found")
    project_root = roots.project_root
    project_state_dir = roots.project_state_dir
    runtime_state_root = roots.runtime_root
    resolved_work_id = resolve_work_id_argument(
        payload.work_id,
        usage="meridian work sessions <work_id>",
        project_root=project_root,
        runtime_root=runtime_state_root,
        backend=IndexedContextBackend(),
    )

    item = work_store.get_work_item(project_state_dir, resolved_work_id)
    if item is None:
        raise ValueError(f"Work item '{resolved_work_id}' not found")

    return WorkSessionsOutput(
        work_id=item.name,
        sessions=_work_sessions_for_work_id(
            project_root,
            runtime_state_root,
            item.name,
            include_all=payload.all or payload.primary,
            primary_only=payload.primary,
        ),
        all=payload.all,
        primary=payload.primary,
    )


__all__ = [
    "NO_WORK_ITEM_TEXT",
    "WorkDashboardInput",
    "WorkDashboardItem",
    "WorkDashboardOutput",
    "WorkDashboardSpawn",
    "WorkListInput",
    "WorkListItem",
    "WorkListOutput",
    "WorkSessionItem",
    "WorkSessionsInput",
    "WorkSessionsOutput",
    "WorkShowInput",
    "WorkShowOutput",
    "WorkShowResult",
    "work_dashboard_sync",
    "work_dir_display",
    "work_list_sync",
    "work_sessions_sync",
    "work_show_for",
    "work_show_sync",
]
