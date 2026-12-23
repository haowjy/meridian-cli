"""Work items as the dashboard shows them: what needs Jimmy across projects, one item's
sessions, its work directory's files and its spawns' reports.

Each function returns the model the dashboard sends as JSON. The rules about what state
means (what counts as working, the order that puts what needs Jimmy on top) live here, so
the page only renders.
"""

from __future__ import annotations

import contextlib
import json
import os
import re
import stat
import time
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict

from meridian.lib.catalog.model_aliases import AliasEntry, load_mars_aliases
from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, is_active_spawn_status
from meridian.lib.core.refs import is_project_id_form
from meridian.lib.core.spawn_start import resolve_spawn_display_label
from meridian.lib.machines.caller import command_for_reader, machine_label
from meridian.lib.markdown.types import MarkdownText
from meridian.lib.ops.live import PrimaryState, primary_status
from meridian.lib.ops.runtime import ResolvedRoots, resolve_roots_for_read
from meridian.lib.ops.spawn.models import SpawnIdle, SpawnListEntry, SpawnListOutput
from meridian.lib.ops.spawn.owed import resolve_owed_finished_rows
from meridian.lib.ops.work_membership import recorded_work_id
from meridian.lib.platform.mux import MuxTerminal, attach_command
from meridian.lib.state import work_store
from meridian.lib.state.history_index import (
    HistoryIndex,
    HistoryIndexIncomplete,
    indexed_spawn_scan,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.project_identity import (
    ADHOC_PROJECT_ID_PREFIX,
    ProjectNames,
    project_folder,
    resolve_project_identity,
)
from meridian.lib.state.runtime_root import runtime_root_project_id
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_ownership import owned_parent_ids
from meridian.lib.state.spawn_status import overlay_derived, read_derived
from meridian.lib.state.spawn_tree import iter_ancestor_ids
from meridian.lib.state.user_paths import get_project_home, get_user_home
from meridian.lib.state.work_state import validate_work_slug

# "All projects" reads the most recently active ones until either bound is reached: reading
# every project's history took 5.26 s for 346 projects.
_OVERVIEW_MAX_PROJECTS = 25
_OVERVIEW_DEADLINE_SECS = 1.5
_RECENT_SESSIONS = 20
_MAX_LISTED_FILES = 1000
_MAX_FILE_BYTES = 2 * 1024 * 1024
_MAX_CATCH_UP_BYTES = 10 * 1024 * 1024
_CATCH_UP_MEDIA_TYPES: dict[str, str] = {
    ".html": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "application/javascript; charset=utf-8",
    ".json": "application/json; charset=utf-8",
    ".svg": "image/svg+xml",
    ".png": "image/png",
    ".jpg": "image/jpeg",
    ".jpeg": "image/jpeg",
    ".webp": "image/webp",
    ".gif": "image/gif",
    ".woff2": "font/woff2",
    ".txt": "text/plain; charset=utf-8",
    ".md": "text/markdown; charset=utf-8",
}
_MAX_REPORTS = 40
_MAX_REPORT_BYTES = 256 * 1024
_MARKDOWN_SUFFIXES = frozenset({".md", ".markdown"})


class ProjectRef(BaseModel):
    model_config = ConfigDict(frozen=True)

    id: str
    name: str
    folder: str


@dataclass(frozen=True)
class _Project:
    ref: ProjectRef
    roots: ResolvedRoots


def _project_dirs() -> list[tuple[str, Path]]:
    """Each project's ID and runtime root, most recently active first.

    Activity is the newest of the session log's and the spawn directory's times: a stat
    each, no project's rows are read.
    """

    def activity(root: Path) -> float:
        newest = 0.0
        for name in ("sessions.jsonl", "spawns"):
            with contextlib.suppress(OSError):
                newest = max(newest, (root / name).stat().st_mtime)
        return newest

    try:
        roots = [
            path
            for path in (get_user_home() / "projects").iterdir()
            if path.is_dir() and not path.name.startswith(".")
        ]
    except FileNotFoundError:
        return []
    roots.sort(key=activity, reverse=True)
    return [(runtime_root_project_id(root) or root.name, root) for root in roots]


def _is_project_id(project_id: str) -> bool:
    return is_project_id_form(project_id) or (
        project_id.startswith(ADHOC_PROJECT_ID_PREFIX)
        and "/" not in project_id
        and project_id.isprintable()
    )


def _open_project(
    project_id: str, names: ProjectNames, folder: Path | None = None
) -> _Project | None:
    """The project and its roots, read through ``folder`` or else its one folder on this
    machine; ``None`` when there is no such folder."""

    if not _is_project_id(project_id) or not get_project_home(project_id).is_dir():
        return None
    folder = folder or project_folder(project_id)
    roots = resolve_roots_for_read(folder.as_posix()) if folder is not None else None
    if folder is None or roots is None:
        return None
    return _Project(
        ProjectRef(id=project_id, name=names.of(project_id, folder), folder=folder.as_posix()),
        roots,
    )


def _project(project_id: str) -> _Project:
    project = _open_project(project_id, ProjectNames())
    if project is None:
        raise LookupError(f"No project {project_id!r} with a folder on {machine_label()}.")
    return project


def project_ref(project_id: str, work_id: str | None = None) -> ProjectRef:
    """The project ``project_id`` names, holding work item ``work_id`` when one is given.

    ``LookupError`` when this machine has no folder of the project or it has no such item.
    """

    project = _project(project_id)
    if work_id is not None:
        _work_item(project, work_id)
    return project.ref


class ProjectsView(BaseModel):
    model_config = ConfigDict(frozen=True)

    projects: tuple[ProjectRef, ...]
    """Every project with a folder on this machine, most recently active first."""


def recent_projects() -> ProjectsView:
    names = ProjectNames()
    opened = (_open_project(project_id, names) for project_id, _ in _project_dirs())
    return ProjectsView(projects=tuple(project.ref for project in opened if project is not None))


class ModelAliasesView(BaseModel):
    model_config = ConfigDict(frozen=True)

    aliases: dict[str, str]
    """Lowercased resolved model IDs (full and provider-stripped) mapped to their Mars alias."""


def model_aliases_view() -> ModelAliasesView:
    """Resolved model ID -> Mars alias across recent projects and user config, offline."""

    entries: list[AliasEntry] = []
    deadline = time.monotonic() + _OVERVIEW_DEADLINE_SECS
    checked = 0
    for project in recent_projects().projects:
        if checked >= _OVERVIEW_MAX_PROJECTS or time.monotonic() >= deadline:
            break
        folder = Path(project.folder)
        if not (folder / "mars.toml").is_file():
            continue
        checked += 1
        entries.extend(load_mars_aliases(folder, no_refresh_models=True))
    entries.extend(load_mars_aliases(None, no_refresh_models=True))

    aliases: dict[str, str] = {}
    for item in entries:
        aliases.setdefault(item.model_id.lower(), item.alias)
    for item in entries:
        bare = item.model_id.rsplit("/", 1)[-1].lower()
        aliases.setdefault(bare, item.alias)
    return ModelAliasesView(aliases=aliases)


# Live primaries


def _entry_project_id(entry: SpawnListEntry) -> str | None:
    """The project a listed row runs in, ad-hoc ones included.

    `meridian live` prints no ID for an ad-hoc project (it names no project off this
    machine), so its ID is derived again from the row's folder.
    """

    located = entry.located
    if located is None or located.project_id is not None:
        return located.project_id if located is not None else None
    if not located.project_root:
        return None
    return resolve_project_identity(Path(located.project_root)).id


def _primaries_by_project(listing: SpawnListOutput) -> dict[str, dict[str, SpawnListEntry]]:
    """The listing's primaries, by project ID and then spawn ID."""

    found: dict[str, dict[str, SpawnListEntry]] = {}
    for entry in listing.spawns:
        project_id = _entry_project_id(entry) if entry.primary is not None else None
        if project_id is not None:
            found.setdefault(project_id, {})[entry.spawn_id] = entry
    return found


def _running_by_work(runtime_root: Path) -> dict[str, set[str]]:
    """For each work item, the primaries with a running spawn recorded on it.

    A running spawn's ancestors are running too (closing a spawn cancels those under it), so
    only running rows are read.
    """

    rows = overlay_derived(
        runtime_root, indexed_spawn_scan(runtime_root, statuses=set(ACTIVE_SPAWN_STATUSES)).records
    )
    running = {row.id: row for row in rows if is_active_spawn_status(row.status)}

    def parent_of(spawn_id: str) -> str | None:
        row = running.get(spawn_id)
        return row.parent_id if row is not None else None

    found: dict[str, set[str]] = {}
    for row in running.values():
        work_id = recorded_work_id(row.kind, row.work_id)
        if work_id is None:
            continue
        primary = next(
            (up for up in iter_ancestor_ids(row.id, parent_of) if running[up].kind == "primary"),
            None,
        )
        if primary is not None:
            found.setdefault(work_id, set()).add(primary)
    return found


def _unread(runtime_root: Path, entry: SpawnListEntry) -> int:
    """Finished background children the primary has not been shown yet."""

    chat_id = entry.primary.chat_id if entry.primary is not None else None
    if not chat_id:
        return 0
    parents = owned_parent_ids(
        runtime_root,
        read_derived(runtime_root, entry.spawn_id),
        chat_id=chat_id,
        caller_spawn_id=entry.spawn_id,
    )
    if not parents:
        return 0
    return len(
        resolve_owed_finished_rows(
            runtime_root=runtime_root,
            chat_id=chat_id,
            caller_spawn_id=entry.spawn_id,
            parent_ids=parents,
            excluded_refs=(),
        )
    )


LiveBucket = Literal["needs_you", "working", "idle"]
DisplayState = Literal["waiting", "unread", "working", "warm", "cold", "closed", "failed", "done"]


def live_display_state(
    state: PrimaryState, *, unread: int, active_children: int, warm: bool
) -> DisplayState:
    """Single source of truth for how List and Graph color and classify a live primary."""

    if state == "waiting":
        return "waiting"
    if unread > 0:
        return "unread"
    if state == "working" or active_children > 0:
        return "working"
    return "warm" if warm else "cold"


class LiveSession(BaseModel):
    """A running primary, with the row fields `meridian live --json` uses for the same facts."""

    model_config = ConfigDict(frozen=True)

    chat_id: str | None
    spawn_id: str
    agent: str | None
    model: str
    harness: str | None
    work_id: str | None
    idle: SpawnIdle | None
    reachable: bool
    active_children: int
    mux_terminal: MuxTerminal | None
    state: PrimaryState
    warm: bool
    display_state: DisplayState
    """Unified semantic state shared by List and Graph."""
    state_words: str
    """What `meridian live` prints in its STATE column for it."""
    unread: int
    bucket: LiveBucket
    """Which landing triage section holds it: ``needs_you``, ``working`` or ``idle``."""
    now_on: str | None = None
    """Its current work item, when it is listed under another for the spawns it runs there."""
    attach_command: str | None
    message_command: str | None


def _live_bucket(state: PrimaryState, *, unread: int, active_children: int) -> LiveBucket:
    if state == "waiting" or unread > 0:
        return "needs_you"
    if state == "working" or active_children > 0:
        return "working"
    return "idle"


def _live_session(
    project: _Project, entry: SpawnListEntry, *, now: datetime, now_on: str | None = None
) -> LiveSession:
    primary = entry.primary
    assert primary is not None
    term = primary.mux_terminal
    status = primary_status(entry, now)
    unread = _unread(project.roots.runtime_root, entry)
    return LiveSession(
        chat_id=primary.chat_id,
        spawn_id=entry.spawn_id,
        agent=entry.agent,
        model=entry.model,
        harness=primary.harness,
        work_id=entry.work_id,
        idle=entry.idle,
        reachable=status.reachable,
        active_children=primary.active_children,
        mux_terminal=term,
        state=status.state,
        warm=status.warm,
        display_state=live_display_state(
            status.state,
            unread=unread,
            active_children=primary.active_children,
            warm=status.warm,
        ),
        state_words=status.words,
        unread=unread,
        bucket=_live_bucket(status.state, unread=unread, active_children=primary.active_children),
        now_on=now_on,
        attach_command=attach_command(term, os.environ) if term is not None else None,
        message_command=(
            command_for_reader(
                f'meridian message {primary.chat_id} "..."',
                project=Path(project.ref.folder),
                ref=primary.chat_id,
            )
            if primary.chat_id and status.reachable
            else None
        ),
    )


_BUCKET_ORDER: dict[LiveBucket, int] = {"needs_you": 0, "working": 1, "idle": 2}
_STATE_ORDER: dict[PrimaryState, int] = {"waiting": 0, "working": 1, "idle": 2}


def _by_attention[T](rows: Iterable[T], session: Callable[[T], LiveSession]) -> tuple[T, ...]:
    """Needs-you (waiting, then unread) first, then working and idle ones running spawns;
    then warm before COLD, the most recently idle first."""

    def since(row: T) -> str:
        idle = session(row).idle
        return idle.since if idle else ""

    ordered = sorted(rows, key=since, reverse=True)
    ordered.sort(
        key=lambda row: (
            _BUCKET_ORDER[session(row).bucket],
            _STATE_ORDER[session(row).state],
            not session(row).active_children,
            not session(row).warm,
        )
    )
    return tuple(ordered)


class LivePrimary(BaseModel):
    model_config = ConfigDict(frozen=True)

    project: ProjectRef
    session: LiveSession


class LivePrimaries(BaseModel):
    """Every live primary on this machine, what needs Jimmy first."""

    model_config = ConfigDict(frozen=True)

    primaries: tuple[LivePrimary, ...]


def live_primaries(listing: SpawnListOutput) -> LivePrimaries:
    """``listing``'s primaries, each with its project.

    A project with several folders on this machine is read through the row's own folder.
    """

    now = datetime.now(UTC)
    names = ProjectNames()
    rows: list[LivePrimary] = []
    for project_id, entries in _primaries_by_project(listing).items():
        for entry in entries.values():
            located = entry.located
            folder = Path(located.project_root) if located and located.project_root else None
            project = _open_project(project_id, names) or (
                _open_project(project_id, names, folder) if folder else None
            )
            if project is None:
                continue
            try:
                session = _live_session(project, entry, now=now)
            except (HistoryIndexIncomplete, OSError):
                # Its index broke since the shared listing read it; the next listing skips it.
                continue
            rows.append(LivePrimary(project=project.ref, session=session))
    return LivePrimaries(primaries=_by_attention(rows, lambda row: row.session))


# The overview


Attention = Literal["waiting", "working", "spawns", "unread", "warm", "cold", "quiet"]
_ATTENTION_ORDER: tuple[Attention, ...] = (
    "waiting",
    "working",
    "spawns",
    "unread",
    "warm",
    "cold",
    "quiet",
)


class WorkOverviewItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    project: ProjectRef
    name: str
    headline: str | None
    """The item's goal, else its description."""
    status: str
    attention: Attention
    """What its live primaries say, the most pressing first; ``quiet`` when none runs."""
    waiting: int
    working: int
    idle: int
    unread: int
    last_active: str | None
    """When the newest spawn recorded on it started, else when the item was made."""


class UnattachedSessions(BaseModel):
    """A project's live primaries on no work item."""

    model_config = ConfigDict(frozen=True)

    project: ProjectRef
    attention: Attention
    online: int


class WorkOverview(BaseModel):
    model_config = ConfigDict(frozen=True)

    items: tuple[WorkOverviewItem, ...]
    """Open work items, what needs Jimmy first."""
    unattached: tuple[UnattachedSessions, ...]
    omitted_projects: int = 0
    """Projects "all" left unread to stay within its bounds."""


def _attention(sessions: Sequence[LiveSession]) -> Attention:
    states = {session.state for session in sessions}
    if "waiting" in states:
        return "waiting"
    if "working" in states:
        return "working"
    if any(session.active_children for session in sessions if session.state == "idle"):
        return "spawns"
    if any(session.unread for session in sessions):
        return "unread"
    if any(session.warm for session in sessions if session.state == "idle"):
        return "warm"
    return "cold" if sessions else "quiet"


def _overview_of(
    project: _Project, entries: dict[str, SpawnListEntry], now: datetime
) -> tuple[list[WorkOverviewItem], UnattachedSessions | None]:
    """``project``'s work items, given its live primaries ``entries``."""

    root = project.roots.runtime_root
    sessions = {
        spawn_id: _live_session(project, entry, now=now) for spawn_id, entry in entries.items()
    }
    members: dict[str, set[str]] = {}
    for spawn_id, entry in entries.items():
        if entry.work_id:
            members.setdefault(entry.work_id, set()).add(spawn_id)
    for work_id, primaries in _running_by_work(root).items():
        members.setdefault(work_id, set()).update(primaries & sessions.keys())
    last_spawn: dict[str, str] = {}
    for link in HistoryIndex(root).spawn_links():
        work_id = recorded_work_id(link.kind, link.work_id)
        if work_id is not None and link.started > last_spawn.get(work_id, ""):
            last_spawn[work_id] = link.started
    work_items, _warnings = work_store.list_work_items(project.roots.project_state_dir)
    items: list[WorkOverviewItem] = []
    for item in work_items:
        live = [sessions[spawn_id] for spawn_id in members.get(item.name, ())]
        states = [session.state for session in live]
        items.append(
            WorkOverviewItem(
                project=project.ref,
                name=item.name,
                headline=(item.goal or "").strip() or item.description.strip() or None,
                status=item.display_status,
                attention=_attention(live),
                waiting=states.count("waiting"),
                working=states.count("working"),
                idle=states.count("idle"),
                unread=sum(session.unread for session in live),
                last_active=last_spawn.get(item.name) or item.created_at or None,
            )
        )
    loose = [session for session in sessions.values() if not session.work_id]
    unattached = (
        UnattachedSessions(project=project.ref, attention=_attention(loose), online=len(loose))
        if loose
        else None
    )
    return items, unattached


def work_overview(project_id: str | None, listing: SpawnListOutput) -> WorkOverview:
    """One project's open work items, or with ``None`` those of the most recently active
    projects (every project with a live primary first).

    ``listing`` is `meridian live`'s, shared so several readers cost one read of it.
    """

    now = datetime.now(UTC)
    primaries = _primaries_by_project(listing)
    if project_id is not None:
        project = _project(project_id)
        items, unattached = _overview_of(project, primaries.get(project_id, {}), now)
        return WorkOverview(
            items=_sorted_items(items), unattached=(unattached,) if unattached else ()
        )

    dirs = _project_dirs()
    dirs.sort(key=lambda pair: pair[0] not in primaries)  # stable: live first, then by activity
    deadline = time.monotonic() + _OVERVIEW_DEADLINE_SECS
    names = ProjectNames()
    items: list[WorkOverviewItem] = []
    loose: list[UnattachedSessions] = []
    read = 0
    for index, (project_id_, _root) in enumerate(dirs):
        is_live = project_id_ in primaries
        if not is_live and (read >= _OVERVIEW_MAX_PROJECTS or time.monotonic() > deadline):
            rest = dirs[index:]
            omitted = sum(1 for pid, _ in rest if project_folder(pid) is not None)
            return _overview(items, loose, omitted=omitted)
        project = _open_project(project_id_, names)
        if project is None:
            continue
        try:
            found, unattached = _overview_of(project, primaries.get(project_id_, {}), now)
        except (HistoryIndexIncomplete, OSError):
            continue
        read += 1
        items.extend(found)
        if unattached is not None:
            loose.append(unattached)
    return _overview(items, loose, omitted=0)


def _overview(
    items: list[WorkOverviewItem], loose: list[UnattachedSessions], *, omitted: int
) -> WorkOverview:
    loose.sort(key=lambda row: (_ATTENTION_ORDER.index(row.attention), -row.online))
    return WorkOverview(
        items=_sorted_items(items), unattached=tuple(loose), omitted_projects=omitted
    )


def _sorted_items(items: list[WorkOverviewItem]) -> tuple[WorkOverviewItem, ...]:
    """What needs Jimmy first; the most recently active first within each kind."""

    rows = sorted(items, key=lambda item: item.last_active or "", reverse=True)
    rows.sort(key=lambda item: _ATTENTION_ORDER.index(item.attention))
    return tuple(rows)


# One work item's sessions


class WorkHeader(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    goal: str | None
    description: str
    status: str
    created_at: str
    work_dir: str


class RecentSession(BaseModel):
    model_config = ConfigDict(frozen=True)

    chat_id: str
    agent: str
    model: str
    harness: str
    started_at: str
    stopped_at: str | None
    mux_terminal: MuxTerminal | None


class WorkSessionsView(BaseModel):
    """A work item's primaries, or with no item those on none: working, idle and recent."""

    model_config = ConfigDict(frozen=True)

    project: ProjectRef
    work: WorkHeader | None
    working: tuple[LiveSession, ...]
    idle: tuple[LiveSession, ...]
    recent: tuple[RecentSession, ...]
    """Primaries no longer running, newest first."""
    file_count: int
    report_count: int
    has_catch_up: bool = False
    catch_up_open: int = 0
    catch_up_url: str | None = None


def _work_item(project: _Project, work_id: str) -> work_store.WorkItem:
    validate_work_slug(work_id)
    item = work_store.get_work_item(project.roots.project_state_dir, work_id)
    if item is None:
        raise LookupError(f"No work item {work_id!r} in {project.ref.name}.")
    return item


def _work_dir(project: _Project, work_id: str) -> Path:
    return work_store.work_scratch_dir(project.roots.project_state_dir, work_id)


def _recent(
    index: HistoryIndex, chat_ids: set[str] | None, live: set[str]
) -> tuple[RecentSession, ...]:
    if chat_ids is not None:
        page = index.recent_sessions(limit=_RECENT_SESSIONS + len(live), chat_ids=chat_ids)
    else:
        # Sessions on no work item: read further back, most recent ones are on items.
        page = index.recent_sessions(limit=_RECENT_SESSIONS * 4)
    rows: list[RecentSession] = []
    for record in page.records:
        if record.chat_id in live:
            continue
        if chat_ids is None and (record.active_work_id or "").strip():
            continue
        rows.append(
            RecentSession(
                chat_id=record.chat_id,
                agent=record.agent,
                model=record.model,
                harness=record.harness,
                started_at=record.started_at,
                stopped_at=record.stopped_at,
                mux_terminal=record.mux_terminal,
            )
        )
    return tuple(rows[:_RECENT_SESSIONS])


def work_sessions_view(
    project_id: str, work_id: str | None, listing: SpawnListOutput
) -> WorkSessionsView:
    """``work_id``'s primaries; with ``None``, the project's primaries on no work item.

    A live primary that runs spawns on the item but has since switched to another stays
    listed, marked with the item it is on now. Child chats are not the item's sessions: they
    show in the spawn tree.
    """

    project = _project(project_id)
    item = _work_item(project, work_id) if work_id is not None else None
    root = project.roots.runtime_root
    now = datetime.now(UTC)
    entries = _primaries_by_project(listing).get(project_id, {})
    live: list[LiveSession] = []
    for entry in entries.values():
        if (entry.work_id or None) == work_id:
            live.append(_live_session(project, entry, now=now))
    if work_id is not None:
        listed = {session.spawn_id for session in live}
        for spawn_id in sorted(_running_by_work(root).get(work_id, set()) - listed):
            entry = entries.get(spawn_id)
            if entry is not None:
                live.append(_live_session(project, entry, now=now, now_on=entry.work_id))
    index = HistoryIndex(root)
    chats = index.work_chat_ids(work_id) if work_id is not None else None
    live_chats = {session.chat_id for session in live if session.chat_id}
    ordered = _by_attention(live, lambda s: s)
    work_dir = _work_dir(project, item.name) if item is not None else None
    has_catch_up, catch_up_open, catch_up_url = (
        _catch_up_meta(work_dir) if work_dir is not None else (False, 0, None)
    )
    return WorkSessionsView(
        project=project.ref,
        work=(
            WorkHeader(
                name=item.name,
                goal=item.goal,
                description=item.description,
                status=item.display_status,
                created_at=item.created_at,
                work_dir=work_dir.as_posix(),
            )
            if item is not None and work_dir is not None
            else None
        ),
        working=tuple(s for s in ordered if s.state in ("waiting", "working")),
        idle=tuple(s for s in ordered if s.state == "idle"),
        recent=_recent(index, chats, live_chats),
        file_count=len(_list_files(work_dir)[0]) if work_dir is not None else 0,
        report_count=len(_work_spawn_ids(root, item.name)) if item else 0,
        has_catch_up=has_catch_up,
        catch_up_open=catch_up_open,
        catch_up_url=catch_up_url,
    )


# Files


class WorkFile(BaseModel):
    model_config = ConfigDict(frozen=True)

    path: str
    """Relative to the work directory, with ``/``."""
    size: int
    modified: str


class WorkFiles(BaseModel):
    model_config = ConfigDict(frozen=True)

    work_dir: str
    files: tuple[WorkFile, ...]
    """Newest first."""
    truncated: bool


class WorkFileContent(BaseModel):
    """One work file: ``markdown`` for a Markdown file, else ``text``."""

    model_config = ConfigDict(frozen=True)

    path: str
    size: int
    modified: str
    markdown: MarkdownText | None = None
    text: str | None = None


def _iso(seconds: float) -> str:
    return datetime.fromtimestamp(seconds, UTC).isoformat().replace("+00:00", "Z")


def _list_files(work_dir: Path) -> tuple[list[WorkFile], bool]:
    """The work directory's regular files, dot-names left out, symlinks not followed."""

    files: list[WorkFile] = []
    if not work_dir.is_dir():
        return files, False
    for current, dirs, names in os.walk(work_dir):
        dirs[:] = sorted(name for name in dirs if not name.startswith("."))
        for name in names:
            if name.startswith("."):
                continue
            path = Path(current, name)
            try:
                info = path.lstat()
            except OSError:
                continue
            if not stat.S_ISREG(info.st_mode):
                continue
            files.append(
                WorkFile(
                    path=path.relative_to(work_dir).as_posix(),
                    size=info.st_size,
                    modified=_iso(info.st_mtime),
                )
            )
            if len(files) >= _MAX_LISTED_FILES:
                return files, True
    return files, False


def work_files(project_id: str, work_id: str) -> WorkFiles:
    project = _project(project_id)
    _work_item(project, work_id)
    work_dir = _work_dir(project, work_id)
    files, truncated = _list_files(work_dir)
    files.sort(key=lambda file: file.modified, reverse=True)
    return WorkFiles(work_dir=work_dir.as_posix(), files=tuple(files), truncated=truncated)


def _resolve_contained_file(base: Path, path: str, *, label: str) -> Path:
    parts = Path(path).parts
    if not path or "\0" in path or Path(path).is_absolute():
        raise ValueError(f"Name a file inside {label}.")
    if ".." in parts:
        raise ValueError(f"{path!r} leads outside {label}.")
    if any(part.startswith(".") for part in parts):
        raise ValueError(f"Dot-names in {label} are not shown.")
    resolved_base = base.resolve()
    try:
        target = (resolved_base / path).resolve(strict=True)
    except (OSError, RuntimeError) as exc:
        raise LookupError(f"No file {path!r} in {label}.") from exc
    if target != resolved_base / path:
        raise ValueError(f"{path!r} goes through a symlink; the dashboard follows none.")
    return target


_CATCH_UP_ITEM_RE = re.compile(r"<div\b[^>]*\bclass=[\"'][^\"']*\bitem\b[^\"']*[\"'][^>]*>")
_DATA_ID_RE = re.compile(r"\bdata-id=[\"']([^\"']+)[\"']")
_DATA_DONE_RE = re.compile(r"\bdata-done=")


def _catch_up_meta(work_dir: Path) -> tuple[bool, int, str | None]:
    try:
        index_path = _resolve_contained_file(
            work_dir, "catch-up/index.html", label="the work directory"
        )
        info = index_path.lstat()
    except (LookupError, ValueError, OSError):
        return False, 0, None
    if not stat.S_ISREG(info.st_mode):
        return False, 0, None

    answered: set[str] = set()
    try:
        ans_path = _resolve_contained_file(
            work_dir, "catch-up/answers.json", label="the work directory"
        )
        raw_ans: object = json.loads(ans_path.read_text(encoding="utf-8"))
        if isinstance(raw_ans, dict):
            answered = {
                str(k)
                for k in raw_ans  # pyright: ignore[reportUnknownVariableType]
                if isinstance(k, str)
            }
    except (LookupError, ValueError, OSError):
        answered = set()

    open_count = 0
    try:
        html = index_path.read_text(encoding="utf-8", errors="replace")
        for tag in _CATCH_UP_ITEM_RE.findall(html):
            if _DATA_DONE_RE.search(tag):
                continue
            m = _DATA_ID_RE.search(tag)
            if m and m.group(1) in answered:
                continue
            open_count += 1
    except OSError:
        open_count = 0

    url: str | None = None
    try:
        artifact = _resolve_contained_file(
            work_dir, "catch-up/artifact.json", label="the work directory"
        )
        raw: object = json.loads(artifact.read_text(encoding="utf-8"))
        if isinstance(raw, dict):
            candidate: object = raw.get("url")  # pyright: ignore[reportUnknownMemberType,reportUnknownVariableType]
            if isinstance(candidate, str) and candidate.startswith("https://"):
                url = candidate
    except (LookupError, ValueError, OSError):
        url = None
    return True, open_count, url


def work_catch_up_file(project_id: str, work_id: str, path: str) -> tuple[Path, str]:
    """Resolve one static asset inside ``<work-dir>/catch-up/`` for sandboxed iframe serving."""

    project = _project(project_id)
    _work_item(project, work_id)
    rel = path.lstrip("/") or "index.html"
    work_dir = _work_dir(project, work_id)
    target = _resolve_contained_file(work_dir, f"catch-up/{rel}", label="the catch-up directory")
    media_type = _CATCH_UP_MEDIA_TYPES.get(target.suffix.lower())
    if media_type is None:
        raise ValueError(f"{rel!r} is not a supported catch-up page asset.")
    try:
        info = target.lstat()
    except OSError as exc:
        raise LookupError(f"No file {rel!r} in the catch-up directory.") from exc
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"{rel!r} is not a file.")
    if info.st_size > _MAX_CATCH_UP_BYTES:
        raise ValueError(f"{rel!r} is over 10 MB.")
    return target, media_type


def work_file(project_id: str, work_id: str, path: str) -> WorkFileContent:
    """One file of the work directory, read in place.

    Refused, as the file list leaves them out: a path that leaves the directory (``..``, an
    absolute path), a dot-name, a symlink anywhere on the path, anything but a regular file,
    a file over 2 MB, a binary file.
    """

    project = _project(project_id)
    _work_item(project, work_id)
    base = _work_dir(project, work_id)
    target = _resolve_contained_file(base, path, label="the work directory")
    resolved_base = base.resolve()
    try:
        # Non-blocking, or opening a FIFO waits for a writer.
        fd = os.open(target, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as exc:
        raise LookupError(f"No file {path!r} in the work directory.") from exc
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode) or info.st_size > _MAX_FILE_BYTES:
        os.close(fd)
        if stat.S_ISREG(info.st_mode):
            raise ValueError(f"{path!r} is over 2 MB; open it in an editor.")
        raise ValueError(f"{path!r} is not a file.")
    with os.fdopen(fd, "rb") as handle:
        data = handle.read(_MAX_FILE_BYTES + 1)
    if len(data) > _MAX_FILE_BYTES:
        raise ValueError(f"{path!r} is over 2 MB; open it in an editor.")
    try:
        if b"\0" in data[:8192]:
            raise UnicodeDecodeError("utf-8", data, 0, 1, "NUL byte")
        text = data.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"{path!r} is not a text file.") from exc
    shown = target.relative_to(resolved_base).as_posix()
    markdown = target.suffix.lower() in _MARKDOWN_SUFFIXES
    return WorkFileContent(
        path=shown,
        size=info.st_size,
        modified=_iso(info.st_mtime),
        markdown=text if markdown else None,
        text=None if markdown else text,
    )


# Reports


class SpawnReport(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_id: str
    agent: str | None
    model: str | None
    status: str
    started_at: str | None
    duration_secs: float | None
    desc: str | None
    report: MarkdownText | None
    truncated: bool = False


class WorkReportGroup(BaseModel):
    model_config = ConfigDict(frozen=True)

    primary_chat_id: str | None = None
    primary_agent: str | None = None
    primary_model: str | None = None
    reports: tuple[SpawnReport, ...]


class WorkReports(BaseModel):
    model_config = ConfigDict(frozen=True)

    groups: tuple[WorkReportGroup, ...]
    """Grouped by primary session (ordered by each primary's newest spawn), newest report first."""
    omitted: int
    """Older spawns not listed."""


def _work_spawn_ids(runtime_root: Path, work_id: str) -> list[str]:
    """The non-primary spawns recorded on the item, newest first."""

    links = [
        link
        for link in HistoryIndex(runtime_root).spawn_links()
        if recorded_work_id(link.kind, link.work_id) == work_id
    ]
    links.sort(key=lambda link: link.started, reverse=True)
    return [link.spawn_id for link in links]


def _root_primary_id(
    spawn_id: str, parent_by_id: dict[str, str | None], kind_by_id: dict[str, str]
) -> str | None:
    seen: set[str] = set()
    cur: str | None = spawn_id
    while cur is not None and cur not in seen:
        seen.add(cur)
        if kind_by_id.get(cur) == "primary":
            return cur
        cur = parent_by_id.get(cur)
    return None


def _report(runtime_root: Path, row: SpawnRecord) -> tuple[str | None, bool]:
    try:
        with LaunchPaths.for_row(runtime_root, row).report.open("rb") as handle:
            data = handle.read(_MAX_REPORT_BYTES + 1)
    except OSError:
        return None, False
    text = data[:_MAX_REPORT_BYTES].decode("utf-8", errors="replace").strip()
    return text or None, len(data) > _MAX_REPORT_BYTES


def work_reports(project_id: str, work_id: str) -> WorkReports:
    project = _project(project_id)
    _work_item(project, work_id)
    root = project.roots.runtime_root
    idx = HistoryIndex(root)
    all_links = idx.spawn_links()
    parent_by_id = {lnk.spawn_id: lnk.parent_id for lnk in all_links}
    kind_by_id = {lnk.spawn_id: lnk.kind for lnk in all_links}
    work_links = [lnk for lnk in all_links if recorded_work_id(lnk.kind, lnk.work_id) == work_id]
    work_links.sort(key=lambda lnk: lnk.started, reverse=True)
    ids = [lnk.spawn_id for lnk in work_links]
    shown = ids[:_MAX_REPORTS]
    primary_for_spawn = {sid: _root_primary_id(sid, parent_by_id, kind_by_id) for sid in shown}
    needed_ids = set(shown) | {pid for pid in primary_for_spawn.values() if pid is not None}
    rows = {row.id: row for row in overlay_derived(root, idx.spawns(spawn_id=needed_ids))}

    grouped: dict[str, tuple[str | None, str | None, str | None, list[SpawnReport]]] = {}
    for spawn_id in shown:
        row = rows.get(spawn_id)
        if row is None:
            continue
        prim_id = primary_for_spawn.get(spawn_id)
        prim = rows.get(prim_id) if prim_id else None
        prim_chat = (prim.continue_chat_id or prim.id) if prim is not None else None
        report, truncated = _report(root, row)
        item = SpawnReport(
            spawn_id=row.id,
            agent=row.agent or None,
            model=row.model,
            status=row.status,
            started_at=row.started_at,
            duration_secs=row.total_usage.duration_secs,
            desc=resolve_spawn_display_label(row.goal, row.desc, row.display_label),
            report=report,
            truncated=truncated,
        )
        key = prim_chat or ""
        if key not in grouped:
            grouped[key] = (
                prim_chat,
                (prim.agent or None) if prim is not None else None,
                prim.model if prim is not None else None,
                [],
            )
        grouped[key][3].append(item)

    groups = tuple(
        WorkReportGroup(
            primary_chat_id=prim_chat,
            primary_agent=prim_agent,
            primary_model=prim_model,
            reports=tuple(items),
        )
        for prim_chat, prim_agent, prim_model, items in grouped.values()
    )
    return WorkReports(groups=groups, omitted=len(ids) - len(shown))


__all__ = [
    "DisplayState",
    "LivePrimaries",
    "LivePrimary",
    "LiveSession",
    "ModelAliasesView",
    "ProjectRef",
    "ProjectsView",
    "RecentSession",
    "SpawnReport",
    "UnattachedSessions",
    "WorkFile",
    "WorkFileContent",
    "WorkFiles",
    "WorkHeader",
    "WorkOverview",
    "WorkOverviewItem",
    "WorkReportGroup",
    "WorkReports",
    "WorkSessionsView",
    "live_display_state",
    "live_primaries",
    "model_aliases_view",
    "project_ref",
    "recent_projects",
    "work_catch_up_file",
    "work_file",
    "work_files",
    "work_overview",
    "work_reports",
    "work_sessions_view",
]
