"""Read-only spawn operations: list, children, stats, show, status, subagents."""

from collections.abc import Callable, Sequence
from datetime import UTC, datetime
from pathlib import Path

from meridian.lib.bootstrap.services import (
    RuntimeReadContext,
)
from meridian.lib.catalog.agent import DEFAULT_BUILTIN_SUBAGENTS
from meridian.lib.config.loader import load_config
from meridian.lib.context.resolved import IndexedContextBackend, LocalFilesystemBackend
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.caller_boundary import launcher_may_spawn
from meridian.lib.core.domain import (
    ACTIVE_SPAWN_STATUSES,
    ALL_SPAWN_STATUSES,
    is_active_spawn_status,
)
from meridian.lib.core.refs import RefNotFound
from meridian.lib.core.sink import OutputSink
from meridian.lib.core.spawn_start import resolve_spawn_display_label
from meridian.lib.launch.policy_snapshot import recorded_agent_profile
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.message.reply import can_receive_reply
from meridian.lib.ops.locate import (
    locate_chat,
    resolve_spawn_target,
)
from meridian.lib.ops.mars import mars_agent_inventory, mars_agent_view
from meridian.lib.ops.runtime import (
    runtime_context,
)
from meridian.lib.ops.spawn.idle import spawn_idle
from meridian.lib.ops.work_attachment import resolve_current_work_alias
from meridian.lib.ops.work_membership import work_spawns
from meridian.lib.platform.locking import try_lock_file
from meridian.lib.state import history_index
from meridian.lib.state.caller import caller_in, same_runtime_root
from meridian.lib.state.history_index import (
    HistoryIndex,
    HistorySnapshot,
    indexed_chat_record,
    indexed_spawn_scan,
)
from meridian.lib.state.machine_identity import machine_identity_or_none
from meridian.lib.state.machine_ids import recent_claim_roots
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.primary_meta import (
    PrimarySurfaceMetadata,
    read_primary_surface_metadata,
)
from meridian.lib.state.project_identity import ADHOC_PROJECT_ID_PREFIX, ProjectNames
from meridian.lib.state.runtime_root import runtime_root_project_id
from meridian.lib.state.session_fold import SessionRecord
from meridian.lib.state.session_identity import get_row_launch_policy
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import (
    overlay_derived,
)
from meridian.lib.state.spawn_store import SpawnScan
from meridian.lib.state.spawn_tree import collect_descendants, iter_descendant_ids
from meridian.lib.state.user_paths import get_user_home, project_lifetime_lock_path

from .display import elapsed_secs
from .models import (
    ModelStats,
    PrimaryFacts,
    SpawnChildrenInput,
    SpawnDetailOutput,
    SpawnListEntry,
    SpawnListInput,
    SpawnListOutput,
    SpawnLocation,
    SpawnShowInput,
    SpawnStatsChild,
    SpawnStatsInput,
    SpawnStatsOutput,
    SpawnStatusInput,
    SpawnSubagentEntry,
    SpawnSubagentOutput,
    SpawnSubagentsInput,
    SpawnSubagentsOutput,
)
from .owed import (
    consume_result_if_shown,
)
from .query import (
    denied_requests,
    detail_from_row,
    read_spawn_row,
)
from .roots import resolve_caller_spawn_id, resolve_spawn_read_authority


def _surface_primary_activity(status: str, activity: str | None) -> str | None:
    """A running primary's activity; ``unknown`` while its harness has reported none."""

    if not is_active_spawn_status(status):
        return None
    return (activity or "").strip() or "unknown"


class _SnapshotContextBackend(LocalFilesystemBackend):
    """Resolve current-work attachments against an already-open ``HistorySnapshot``."""

    def __init__(self, runtime_root: Path, snapshot: HistorySnapshot) -> None:
        self._runtime_root = runtime_root.resolve()
        self._snapshot = snapshot

    def get_session_active_work_id(self, runtime_root: Path, chat_id: str) -> str | None:
        if runtime_root.resolve() == self._runtime_root:
            records = self._snapshot.sessions(chat_ids={chat_id})
            return records[0].active_work_id if records else None
        return IndexedContextBackend().get_session_active_work_id(runtime_root, chat_id)


def _chat_records(
    rows: Sequence[SpawnRecord],
    *,
    snapshot: HistorySnapshot,
) -> dict[str, SessionRecord]:
    """Each row's entry chat's session record, from the history index.

    The record holds the chat's current work item, as `spawn show` reports it (the row keeps
    the launch-time one), and where a primary's terminal is. The index, not a replay of
    ``sessions.jsonl``: that file holds every chat the project ever had, and replaying it
    cost a busy project 300 ms per list.
    """

    chat_ids = {row.entry_chat_id for row in rows if row.entry_chat_id}
    if not chat_ids:
        return {}
    return {record.chat_id: record for record in snapshot.sessions(chat_ids=chat_ids)}


def _active_children(rows: Sequence[SpawnRecord]) -> Callable[[str], int]:
    """Counts the running spawns under a spawn, at any depth.

    Only running rows are needed: closing a spawn cancels the spawns under it, so a running
    spawn's ancestors are running too.
    """

    children: dict[str, list[str]] = {}
    for row in rows:
        if row.parent_id and is_active_spawn_status(row.status):
            children.setdefault(row.parent_id, []).append(row.id)
    return lambda spawn_id: sum(1 for _ in iter_descendant_ids(spawn_id, children))


def _primary_facts(
    runtime_root: Path,
    row: SpawnRecord,
    session: SessionRecord | None,
    metadata: PrimarySurfaceMetadata,
    *,
    active_children: Callable[[str], int],
    caller: str | None,
) -> PrimaryFacts:
    return PrimaryFacts(
        reachable=can_receive_reply(row, runtime_root),
        active_children=active_children(row.id),
        is_caller=row.id == caller,
        mux_terminal=session.mux_terminal if session is not None else None,
        harness=row.harness or None,
        cwd=metadata.launch_cwd or row.execution_cwd or row.task_cwd or None,
    )


def _spawn_display_label(row: SpawnRecord) -> str | None:
    return resolve_spawn_display_label(row.goal, row.desc, row.display_label)


def _wanted_statuses(payload: SpawnListInput) -> set[str]:
    """The statuses ``payload`` names; empty for every one."""

    if payload.statuses:
        return set(map(str, payload.statuses))
    return {str(payload.status)} if payload.status is not None else set()


def _filter_listed(payload: SpawnListInput, spawns: list[SpawnRecord]) -> list[SpawnRecord]:
    """Apply the list's status, model, profile and primary filters."""

    if wanted := _wanted_statuses(payload):
        spawns = [row for row in spawns if row.status in wanted]
    if payload.failed:
        spawns = [row for row in spawns if row.status == "failed"]
    if payload.model is not None and payload.model.strip():
        wanted_model = payload.model.strip()
        spawns = [row for row in spawns if row.model == wanted_model]
    if payload.profile is not None and payload.profile.strip():
        wanted_profile = payload.profile.strip()
        spawns = [row for row in spawns if row.agent == wanted_profile]
    if payload.primary:
        spawns = [row for row in spawns if row.kind == "primary"]
    return spawns


def _listed_rows(
    runtime_root: Path,
    payload: SpawnListInput,
    *,
    snapshot: HistorySnapshot,
) -> list[SpawnRecord]:
    """The rows ``payload`` can list, oldest first, from the index.

    Unless the list is of every status, the index is asked for the stored-active rows and
    the wanted statuses only, as ``locate_run`` asks for the active ones: reading a project's
    whole history to show a handful of live rows costs seconds on a busy project.
    ``overlay_derived`` moves a stored-active row to a terminal status and no other way, so
    the stored-active rows hold every row that can be listed as running.
    """

    wanted = _wanted_statuses(payload)
    stored = {*ACTIVE_SPAWN_STATUSES, *wanted} if wanted else None
    scan = SpawnScan.ordered(snapshot.spawns(status=stored), ())
    return overlay_derived(runtime_root, scan.records)


def _list_entries(
    runtime_root: Path,
    rows: Sequence[SpawnRecord],
    *,
    machine: str | None,
    names: ProjectNames,
    snapshot: HistorySnapshot,
    active_rows: Sequence[SpawnRecord] | None = None,
) -> list[SpawnListEntry]:
    if not rows:
        return []
    chats = _chat_records(rows, snapshot=snapshot)
    project_id = runtime_root_project_id(runtime_root)
    # An ad-hoc project's rows show no ID, but its name needs it to tell its folder's own.
    name_id = (
        runtime_root.name
        if project_id is None and runtime_root.name.startswith(ADHOC_PROJECT_ID_PREFIX)
        else project_id
    )
    has_primary = any((row.kind or "").strip() == "primary" for row in rows)
    active_children: Callable[[str], int] | None = None
    if has_primary:
        descendant_rows = (
            active_rows
            if active_rows is not None
            else overlay_derived(
                runtime_root,
                SpawnScan.ordered(snapshot.spawns(status=set(ACTIVE_SPAWN_STATUSES)), ()).records,
            )
        )
        active_children = _active_children(descendant_rows)
    caller = caller_in(runtime_root)
    now = datetime.now(UTC)
    entries: list[SpawnListEntry] = []
    for row in rows:
        kind = "primary" if (row.kind or "").strip() == "primary" else None
        managed_backend = False
        activity: str | None = None
        primary: PrimaryFacts | None = None
        session_id = row.harness_session_id
        chat = chats.get(row.entry_chat_id or "")
        if kind == "primary" and active_children is not None:
            metadata = read_primary_surface_metadata(LaunchPaths.for_row(runtime_root, row))
            managed_backend = metadata.managed_backend
            activity = metadata.activity
            session_id = metadata.harness_session_id or session_id
            primary = _primary_facts(
                runtime_root,
                row,
                chat,
                metadata,
                active_children=active_children,
                caller=caller,
            )
        entries.append(
            SpawnListEntry(
                spawn_id=row.id,
                chat_id=row.continue_chat_id,
                status=row.status,
                model=row.model or "",
                agent=row.agent or None,
                desc=_spawn_display_label(row),
                work_id=chat.active_work_id if chat is not None else None,
                idle=spawn_idle(row, session_id, activity),
                kind=kind,
                activity=(
                    _surface_primary_activity(row.status, activity) if primary is not None else None
                ),
                managed_backend=managed_backend,
                duration_secs=row.total_usage.duration_secs,
                elapsed_secs=elapsed_secs(row, now),
                cost_usd=row.total_usage.total_cost_usd,
                located=SpawnLocation(
                    project_root=row.control_root,
                    project_id=project_id,
                    project_name=names.of(
                        name_id, Path(row.control_root) if row.control_root else None
                    ),
                    machine=machine,
                ),
                primary=primary,
            )
        )
    return entries


def _machine_name() -> str | None:
    identity = machine_identity_or_none()
    return identity.name if identity is not None else None


_NEW_CLAIM_WINDOW_SECONDS = 120.0


def _live_project_roots() -> list[Path]:
    """Runtime roots with a running session: the ones whose lifetime lock is held.

    A session holds its project's lifetime lock shared for as long as it runs, so a lock
    that can be taken exclusively, or that does not exist, means no live session. The
    lock is only tried and released at once; no project's rows are opened to find out.
    """

    projects = get_user_home() / "projects"
    try:
        roots = sorted(path for path in projects.iterdir() if path.is_dir())
    except FileNotFoundError:
        return []
    live: list[Path] = []
    for root in roots:
        lock_path = project_lifetime_lock_path(root)
        if not lock_path.exists():
            continue
        with try_lock_file(lock_path, reentrant=False, read_only_existing=True) as handle:
            if handle is None:
                live.append(root)
    return live


def _search_global() -> str:
    return command_for_reader("meridian session search --global")


def _spawn_list_all_projects(payload: SpawnListInput) -> SpawnListOutput:
    """Running sessions in every project on this machine."""

    if payload.statuses == ():
        raise ValueError(
            "--global lists running sessions only: listing every status would scan every "
            f"project's history. Use `{_search_global()}` to search it."
        )
    wanted = _wanted_statuses(payload)
    if payload.failed or payload.work or not all(is_active_spawn_status(item) for item in wanted):
        raise ValueError(
            "--global lists running sessions only; it takes no --status, --view, --failed or "
            "--work for finished or per-project history. "
            f"Use `{_search_global()}` to search it."
        )
    if not wanted:
        payload = payload.model_copy(update={"statuses": tuple(ACTIVE_SPAWN_STATUSES)})
    machine, names = _machine_name(), ProjectNames()
    found: list[tuple[SpawnRecord, SpawnListEntry]] = []
    # A spawn reports running before its runner takes the lifetime lock, so the roots of
    # claims from the last two minutes are opened too.
    # The lock scan and a claim can spell one root two ways (``/tmp`` and ``/private/tmp``).
    roots = {
        root.resolve(): root
        for root in (*_live_project_roots(), *recent_claim_roots(_NEW_CLAIM_WINDOW_SECONDS))
    }
    for root in sorted(roots.values()):
        if not root.is_dir():  # a claim's root that was pruned
            continue
        # A project pruned or rebuilt while the list is built reads as empty, whichever of
        # its reads failed: its rows and their entries are read as one.
        try:
            with HistoryIndex(root).snapshot() as snap:
                listed = _listed_rows(root, payload, snapshot=snap)
                rows = _filter_listed(payload, listed)
                entries = _list_entries(
                    root,
                    rows,
                    machine=machine,
                    names=names,
                    snapshot=snap,
                    active_rows=listed,
                )
        except (history_index.HistoryIndexIncomplete, OSError):
            continue
        found.extend(zip(rows, entries, strict=True))
    found.sort(key=lambda item: item[0].started_at or "", reverse=True)
    selected = found[: payload.limit]
    return SpawnListOutput(
        spawns=tuple(entry for _, entry in selected),
        total_count=len(found) if len(found) > len(selected) else None,
        truncated=len(found) > len(selected),
        show_project=True,
    )


def spawn_list_sync(
    payload: SpawnListInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnListOutput:
    _ = (ctx, sink)
    if payload.all_projects:
        return _spawn_list_all_projects(payload)
    if prepared is not None and prepared.runtime_root is None:
        return SpawnListOutput(spawns=())
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root,
        prepared=prepared,
    )
    if runtime_root is None:
        return SpawnListOutput(spawns=())

    with HistoryIndex(runtime_root).snapshot() as snap:
        work_id = resolve_current_work_alias(
            payload.work,
            usage="meridian spawn list --work <work-id>",
            project_root=project_root,
            runtime_root=runtime_root,
            backend=_SnapshotContextBackend(runtime_root, snap),
        )
        if work_id is not None:
            spawns = list(reversed(work_spawns(runtime_root, work_id, snapshot=snap)))
            spawns = _filter_listed(payload, spawns)
            active_rows: Sequence[SpawnRecord] | None = None
        else:
            listed = _listed_rows(runtime_root, payload, snapshot=snap)
            active_rows = listed
            spawns = _filter_listed(payload, list(reversed(listed)))

        total_count = len(spawns)
        # Running spawns first, newest first in each half: an old one is what a limit must
        # not hide behind recently finished ones.
        spawns.sort(key=lambda row: not is_active_spawn_status(row.status))
        selected = spawns[: payload.limit]
        truncated = total_count > len(selected)
        entries = tuple(
            _list_entries(
                runtime_root,
                selected,
                machine=_machine_name(),
                names=ProjectNames(),
                snapshot=snap,
                active_rows=active_rows,
            )
        )
    return SpawnListOutput(
        spawns=entries,
        total_count=total_count if truncated else None,
        truncated=truncated,
    )


def spawn_children_sync(
    payload: SpawnChildrenInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnListOutput:
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root,
        prepared=prepared,
    )
    caller_ref = resolve_caller_spawn_id(payload.spawn_id, ctx)
    try:
        target = resolve_spawn_target(project_root, caller_ref, runtime_root=runtime_root)
    except RefNotFound:
        if runtime_root is not None:
            raise
        return SpawnListOutput(spawns=(), text_view="children")
    runtime_root = target.runtime_root

    with HistoryIndex(runtime_root).snapshot() as snap:
        children = list(
            reversed(
                overlay_derived(
                    runtime_root,
                    SpawnScan.ordered(snap.spawns(parent_id=target.spawn_id), ()).records,
                )
            )
        )
        chats = _chat_records(children, snapshot=snap)
    entries = tuple(
        SpawnListEntry(
            spawn_id=row.id,
            chat_id=row.continue_chat_id,
            status=row.status,
            model=row.model or "",
            agent=row.agent or None,
            work_id=(chat.active_work_id if (chat := chats.get(row.entry_chat_id or "")) else None),
            idle=spawn_idle(row, row.harness_session_id, None),
            desc=_spawn_display_label(row),
            duration_secs=row.total_usage.duration_secs,
            cost_usd=row.total_usage.total_cost_usd,
        )
        for row in children
    )
    return SpawnListOutput(spawns=entries, text_view="children")


def spawn_stats_sync(
    payload: SpawnStatsInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnStatsOutput:
    _ = (ctx, sink)
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root,
        prepared=prepared,
    )
    # Each reference reads the project it names; the two must name the same one.
    spawn_ref = (payload.spawn_id or "").strip()
    session_ref = (payload.session or "").strip()
    target = (
        resolve_spawn_target(project_root, spawn_ref, runtime_root=runtime_root)
        if spawn_ref
        else None
    )
    chat = (
        locate_chat(project_root, session_ref, runtime_root=runtime_root) if session_ref else None
    )
    if (
        target is not None
        and chat is not None
        and not same_runtime_root(target.runtime_root, chat.runtime_root)
    ):
        raise ValueError(
            f"{spawn_ref} and --session {session_ref} belong to different projects; "
            "name references from one project."
        )
    if target is not None:
        runtime_root = target.runtime_root
    elif chat is not None:
        runtime_root = chat.runtime_root
    all_spawns = (
        []
        if runtime_root is None
        else overlay_derived(runtime_root, indexed_spawn_scan(runtime_root).records)
    )

    if chat is not None:
        from meridian.lib.state.session_identity import spawn_matches_exact_session

        all_spawns = [row for row in all_spawns if spawn_matches_exact_session(row, chat.chat_id)]

    if target is not None:
        if payload.flat:
            spawns = [s for s in all_spawns if s.id == target.spawn_id]
        else:
            spawns = collect_descendants(target.spawn_id, all_spawns)
    else:
        spawns = all_spawns

    model_accum: dict[str, dict[str, int | float]] = {}
    total_duration_secs = 0.0
    total_cost_usd = 0.0
    succeeded = 0
    failed = 0
    cancelled = 0
    timed_out = 0
    running = 0
    finalizing = 0

    for row in spawns:
        if row.status == "succeeded":
            succeeded += 1
        elif row.status == "failed":
            failed += 1
        elif row.status == "cancelled":
            cancelled += 1
        elif row.status == "timed_out":
            timed_out += 1
        elif row.status == "running":
            running += 1
        elif row.status == "finalizing":
            finalizing += 1

        model_key = row.model or ""
        acc = model_accum.setdefault(
            model_key,
            {
                "total": 0,
                "succeeded": 0,
                "failed": 0,
                "cancelled": 0,
                "timed_out": 0,
                "running": 0,
                "finalizing": 0,
                "cost_usd": 0.0,
            },
        )
        acc["total"] = int(acc["total"]) + 1
        if row.status in ALL_SPAWN_STATUSES:
            acc[row.status] = int(acc[row.status]) + 1
        cost = row.total_cost_usd
        if cost is not None:
            acc["cost_usd"] = float(acc["cost_usd"]) + cost
            total_cost_usd += cost
        duration = row.total_duration_secs
        if duration is not None:
            total_duration_secs += duration

    models: dict[str, ModelStats] = {
        k: ModelStats(
            total=int(v["total"]),
            succeeded=int(v["succeeded"]),
            failed=int(v["failed"]),
            cancelled=int(v["cancelled"]),
            timed_out=int(v["timed_out"]),
            running=int(v["running"]),
            finalizing=int(v["finalizing"]),
            cost_usd=float(v["cost_usd"]),
        )
        for k, v in model_accum.items()
    }

    # Build per-child breakdown when scoped to a specific spawn
    children: tuple[SpawnStatsChild, ...] = ()
    if target is not None and not payload.flat:
        children = tuple(
            SpawnStatsChild(
                spawn_id=s.id,
                status=s.status,
                model=s.model or "",
                duration_secs=s.total_usage.duration_secs,
                cost_usd=s.total_usage.total_cost_usd,
                input_tokens=s.total_usage.input_tokens,
                output_tokens=s.total_usage.output_tokens,
            )
            for s in spawns
        )

    return SpawnStatsOutput(
        total_runs=len(spawns),
        succeeded=succeeded,
        failed=failed,
        cancelled=cancelled,
        timed_out=timed_out,
        running=running,
        finalizing=finalizing,
        total_duration_secs=total_duration_secs,
        total_cost_usd=total_cost_usd,
        models=models,
        children=children,
    )


def spawn_show_sync(
    payload: SpawnShowInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnDetailOutput:
    resolved_context = runtime_context(ctx)
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root,
        prepared=prepared,
    )
    target = resolve_spawn_target(project_root, payload.spawn_id, runtime_root=runtime_root)
    spawn_id = target.spawn_id
    runtime_root = target.runtime_root
    row = read_spawn_row(project_root, spawn_id, runtime_root=runtime_root)
    if row is None:
        raise RefNotFound(spawn_id, "spawn")
    kind = "primary" if (row.kind or "").strip() == "primary" else None
    managed_backend = False
    activity: str | None = None
    backend_pid: int | None = None
    tui_pid: int | None = None
    backend_port: int | None = None
    harness_session_id: str | None = None
    if kind == "primary":
        metadata = read_primary_surface_metadata(LaunchPaths.for_row(runtime_root, row))
        managed_backend = metadata.managed_backend
        activity = metadata.activity
        backend_pid = metadata.backend_pid
        tui_pid = metadata.tui_pid
        backend_port = metadata.backend_port
        harness_session_id = metadata.harness_session_id

    detail = detail_from_row(
        project_root=project_root,
        row=row,
        include_report_body=payload.include_report_body,
        runtime_root=runtime_root,
    )
    surfaced_activity = (
        _surface_primary_activity(row.status, activity) if kind == "primary" else None
    )
    # The chat's current item, which `work start`/`switch` may have changed since launch.
    chat_record = indexed_chat_record(runtime_root, row.entry_chat_id)
    current_work = chat_record.active_work_id if chat_record else None
    result = detail.model_copy(
        update={
            "work_id": current_work,
            "denied_requests": denied_requests(LaunchPaths.for_row(runtime_root, row)),
            "kind": kind,
            "activity": surfaced_activity,
            "managed_backend": managed_backend,
            "backend_pid": backend_pid,
            "tui_pid": tui_pid,
            "backend_port": backend_port,
            "harness_session_id": harness_session_id or detail.harness_session_id,
        }
    )
    consume_result_if_shown(
        observe=payload.observe,
        runtime_root=runtime_root,
        caller=resolved_context,
        spawn_id=result.spawn_id,
        launch_number=row.launch_number,
        status=result.status,
        body=result.report_body,
    )
    return result


def spawn_status_sync(
    payload: SpawnStatusInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnDetailOutput:
    return spawn_show_sync(
        SpawnShowInput(
            spawn_id=payload.spawn_id,
            include_report_body=payload.include_report_body,
            observe=payload.observe,
            project_root=payload.project_root,
        ),
        ctx=ctx,
        sink=sink,
        prepared=prepared,
    )


def _warn_all(sink: OutputSink | None, warnings: tuple[str, ...]) -> None:
    if sink is not None:
        for warning in warnings:
            sink.warning(warning)


def spawn_subagents_sync(
    payload: SpawnSubagentsInput,
    ctx: RuntimeContext | None = None,
    *,
    sink: OutputSink | None = None,
    prepared: RuntimeReadContext | None = None,
) -> SpawnSubagentsOutput | SpawnSubagentOutput:
    project_root, runtime_root = resolve_spawn_read_authority(
        project_root=payload.project_root,
        prepared=prepared,
    )
    if payload.name is not None and payload.all:
        raise ValueError("Pass `--all` or an agent NAME, not both.")
    if payload.name is None and not payload.all and not launcher_may_spawn():
        return SpawnSubagentsOutput(empty="cannot_spawn", project_root=project_root)

    spawn_id = str(runtime_context(ctx).spawn_id or "").strip() or None
    spawner_row = (
        read_spawn_row(project_root, spawn_id, runtime_root=runtime_root)
        if spawn_id is not None and runtime_root is not None
        else None
    )
    spawner_model = ((spawner_row.model or "").strip() or None) if spawner_row is not None else None

    # The caller's denied harnesses, as a launch passes them: the view agrees with a spawn.
    excluded = load_config(project_root).deny_headless_harnesses
    if payload.name is not None:
        view = mars_agent_view(project_root, payload.name, excluded, spawner_model=spawner_model)
        _warn_all(sink, view.warnings)
        row = view.row
        return SpawnSubagentOutput.model_validate(
            {
                "name": row.get("name", payload.name),
                "mode": row.get("mode", "subagent"),
                "selected": row["selected"],
                "models": row["models"],
                "cross_family": row.get("cross-family", ()),
                "spawn_selected": view.spawn_selected,
                "spawner_model_known": spawner_model is not None,
                "skipped_harnesses": excluded,
                "project_root": project_root,
            }
        )
    agent = ((spawner_row.agent or "").strip() or None) if spawner_row is not None else None
    harness = (spawner_row.harness or "").strip() if spawner_row is not None else ""

    inventory = mars_agent_inventory(project_root, excluded, spawner_model=spawner_model)
    _warn_all(sink, inventory.warnings)
    catalog = inventory.agents
    by_name = {entry.name: entry for entry in catalog}
    caller = by_name.get(agent) if agent is not None else None
    declared = frozenset(caller.subagents) if caller is not None else frozenset[str]()
    if spawner_row is not None and runtime_root is not None:
        # A session keeps the list it started with; the catalog's is for one that recorded none.
        snapshot = get_row_launch_policy(runtime_root, spawner_row)
        started_with = recorded_agent_profile(snapshot)
        if started_with is not None:
            declared = frozenset(started_with.subagents) | (
                frozenset(snapshot.subagents) if snapshot is not None else frozenset[str]()
            )
        elif snapshot is not None and snapshot.subagents:
            declared = frozenset(snapshot.subagents)
    if payload.all:
        entries = catalog
    elif declared:
        entries = tuple(
            entry for entry in catalog if entry.name in declared and entry.model_invocable
        )
    else:
        entries = tuple(
            by_name[name]
            for name in DEFAULT_BUILTIN_SUBAGENTS
            if name in by_name and by_name[name].model_invocable
        )
    agents = tuple(
        SpawnSubagentEntry(
            name=entry.name,
            scope=entry.scope,
            description=entry.description,
            mode=entry.mode,
            model_invocable=entry.model_invocable,
            native=harness in entry.native_harnesses,
            declared=not declared or entry.name in declared,
            default=entry.default,
            models=entry.models,
        )
        for entry in entries
    )
    if payload.all:
        return SpawnSubagentsOutput(agents=agents, project_root=project_root)
    if not agents:
        return SpawnSubagentsOutput(
            empty="no_declared_agents" if declared else "no_current_agent",
            project_root=project_root,
        )
    return SpawnSubagentsOutput(
        agents=agents,
        source="declared" if declared else "builtin",
        project_root=project_root,
    )
