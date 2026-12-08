from __future__ import annotations

import time
from datetime import UTC, datetime
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, computed_field

from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.formatting import relative_time, tabular
from meridian.lib.core.util import FormatContext
from meridian.lib.harness.plugin_hosted import holds_row
from meridian.lib.idle.deadline import cache_deadline
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.reference_recovery import recover_recorded_chat_harness_session_ids
from meridian.lib.ops.runtime import resolve_roots_for_read
from meridian.lib.ops.session_reentry import (
    Blocked,
    SessionReentryDecision,
    StartFromDecision,
    decide_reentry,
    decide_start_from,
)
from meridian.lib.platform.mux import MuxTerminal
from meridian.lib.state import session_store
from meridian.lib.state.history_index import BrowsePage, HistoryIndex
from meridian.lib.state.idle_store import IdleState, IdleStore
from meridian.lib.state.paths import RuntimePaths
from meridian.lib.state.spawn.model import SpawnRecord


class SessionListInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    project_root: str | None = None
    limit: int = Field(default=50, gt=0)
    status: Literal["active", "archived"] = "active"
    sort: Literal["updated", "created"] = "updated"
    # Address specific chats (lineage nodes); overrides ``status``.
    chat_ids: tuple[str, ...] | None = None
    # Case-insensitive substring over chat id, mux terminal, work, agent, model and cwd; applied
    # before ``limit`` so ``total_count`` is the matching scope.
    query: str = ""


class SessionListRow(BaseModel):
    model_config = ConfigDict(frozen=True, arbitrary_types_allowed=True)

    chat_id: str
    session_generation: str = ""
    archived: bool = False
    created_at: str = ""
    harness: str = ""
    mux_terminal: MuxTerminal | None = None
    last_turn_at: str = ""
    cache_deadline: float | None = None
    activity_at: str
    reentry: SessionReentryDecision
    # The third re-entry action, independent of ``reentry``: `--from` reads recorded state only.
    start_from: StartFromDecision
    agent: str
    model: str
    work_label: str
    task_cwd: str

    @computed_field
    @property
    def tmux_target(self) -> str | None:
        """Deprecated JSON field: the tmux ``session:window``; read ``mux_terminal``."""

        term = self.mux_terminal
        return (term.name or None) if term is not None and term.kind == "tmux" else None

    @property
    def term_label(self) -> str:
        return self.mux_terminal.label if self.mux_terminal is not None else ""

    @property
    def stale(self) -> bool:
        return self.cache_deadline is not None and time.time() > self.cache_deadline

    def agent_label(self, *, with_model: bool = True) -> str:

        if self.agent and self.model and with_model:
            return f"{self.agent} ({self.model})"
        return self.agent or self.model


class SessionListOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    rows: tuple[SessionListRow, ...] = ()
    total_count: int = 0

    @property
    def older_count(self) -> int:
        return max(0, self.total_count - len(self.rows))

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        if not self.rows:
            return "no primary sessions"

        rows = [["STALE", "TERM", "AGENT", "IDLE", "WORK"]]
        rows.extend(
            [
                "⚠" if row.stale else "",
                row.term_label,
                row.agent_label(),
                relative_time(row.last_turn_at or row.activity_at).removesuffix(" ago"),
                row.work_label,
            ]
            for row in self.rows
        )
        output = tabular(rows)
        if self.older_count:
            output += f"\n({len(self.rows)} of {self.total_count} shown — use --limit to see more)"
        return output


def _turn_metadata(
    harness: str,
    fallback: str,
    live: bool,
    idle: IdleState | None,
) -> tuple[str, float | None]:
    idle_at = idle.idle_since_ms / 1000 if idle and idle.idle_since_ms else None
    last_turn = datetime.fromtimestamp(idle_at, UTC).isoformat() if live and idle_at else fallback
    if not fallback:
        return last_turn, None
    if idle_at is None and live:
        # No sensor data for a running session: staleness is unknown, not "since it started".
        return last_turn, None
    anchor = idle_at if idle_at is not None else datetime.fromisoformat(fallback).timestamp()
    deadline = cache_deadline(harness, anchor, idle)
    return last_turn, deadline[0] if deadline else None


def _epoch(iso: str) -> float:
    try:
        parsed = datetime.fromisoformat(iso.strip().replace("Z", "+00:00"))
    except ValueError:
        return 0.0
    return (parsed if parsed.tzinfo else parsed.replace(tzinfo=UTC)).timestamp()


def _chat_number(chat_id: str) -> int:
    digits = chat_id.removeprefix("c")
    return int(digits) if digits.isdigit() else 0


def _recent_by_last_turn(
    index: HistoryIndex,
    limit: int,
    live_chat_ids: set[str],
    idle_store: IdleStore,
    idle_states: dict[tuple[str, str], IdleState | None],
    query: str,
) -> BrowsePage:
    """Active sessions by last activity before LIMIT.

    The index orders stopped sessions by stop time. A running session's indexed activity is
    its start, which would sink it below recently stopped ones, so the (few) running
    sessions are fetched whole, placed by their last turn from the idle file, and merged.
    """

    stopped = index.recent_sessions(
        limit=limit, status="active", exclude_chat_ids=live_chat_ids, query=query
    )
    running = (
        index.recent_sessions(limit=len(live_chat_ids), chat_ids=live_chat_ids, query=query).records
        if live_chat_ids
        else []
    )
    keyed: list[tuple[float, int, session_store.SessionRecord | SpawnRecord]] = []
    for record in running:
        if isinstance(record, SpawnRecord):
            continue
        key = (record.harness, record.harness_session_id or "")
        if record.harness and record.harness_session_id and key not in idle_states:
            idle_states[key] = idle_store.read(*key)
        last_turn, _ = _turn_metadata(
            record.harness, record.stopped_at or record.started_at, True, idle_states.get(key)
        )
        keyed.append((_epoch(last_turn), _chat_number(record.chat_id), record))
    for record in stopped.records:
        if isinstance(record, SpawnRecord):
            activity = record.terminal.finished_at if record.terminal else record.started_at
            keyed.append((_epoch(activity or ""), 0, record))
        else:
            keyed.append(
                (
                    _epoch(record.stopped_at or record.started_at),
                    _chat_number(record.chat_id),
                    record,
                )
            )
    keyed.sort(key=lambda item: (item[0], item[1]), reverse=True)
    return BrowsePage(
        [record for _, _, record in keyed[:limit]],
        stopped.total + len(running),
        stopped.archived,
    )


def session_list_sync(
    payload: SessionListInput,
    ctx: RuntimeContext | None = None,
) -> SessionListOutput:
    """Materialize recent primary rows without opening transcripts."""

    _ = ctx
    roots = resolve_roots_for_read(payload.project_root)
    if roots is None:
        return SessionListOutput()

    sessions_dir = RuntimePaths.from_root_dir(roots.runtime_root).sessions_dir
    live_chat_ids = {
        path.name.removesuffix(".lease.json")
        for path in sessions_dir.glob("*.lease.json")
        if session_store.is_session_lease_owner_alive(
            roots.runtime_root, path.name.removesuffix(".lease.json")
        )
    }
    index = HistoryIndex(roots.runtime_root)
    idle_store = IdleStore()
    idle_states: dict[tuple[str, str], IdleState | None] = {}
    if payload.chat_ids is None and payload.status == "active" and payload.sort == "updated":
        page = _recent_by_last_turn(
            index, payload.limit, live_chat_ids, idle_store, idle_states, payload.query
        )
    else:
        page = index.recent_sessions(
            limit=payload.limit,
            status=payload.status,
            sort=payload.sort,
            chat_ids=set(payload.chat_ids) if payload.chat_ids is not None else None,
            query=payload.query,
        )
    visible_records, archived_metadata = page.records, page.archived
    identities: set[tuple[str, str]] = {
        (record.harness, record.harness_session_id)
        for record in visible_records
        if record.harness and record.harness_session_id
    }
    identities.update(
        (record.harness, record.harness_session_id)
        for record in archived_metadata.values()
        if record.harness_session_id
    )
    models = index.last_executed_models(identities)
    for key in identities - idle_states.keys():
        idle_states[key] = idle_store.read(*key)

    recorded_harness_sessions = recover_recorded_chat_harness_session_ids(
        roots.runtime_root,
        [record for record in visible_records if isinstance(record, session_store.SessionRecord)],
    )

    rows: list[SessionListRow] = []
    for record in visible_records:
        if isinstance(record, SpawnRecord):
            ref = str(record.history_id)
            metadata = archived_metadata.get(ref)
            harness = metadata.harness if metadata else record.harness or ""
            native_id = metadata.harness_session_id if metadata else record.harness_session_id
            fallback = (
                (metadata.stopped_at or metadata.started_at)
                if metadata
                else record.terminal.finished_at
                if record.terminal
                else record.started_at or ""
            )
            last_turn, cache_deadline = _turn_metadata(
                harness,
                fallback,
                False,
                idle_states.get((harness, native_id or "")),
            )
            archived = (
                f"archived history; read with {command_for_reader(f'meridian session log {ref}')}"
            )
            rows.append(
                SessionListRow(
                    chat_id=ref,
                    session_generation=record.session_instance_id or "",
                    archived=True,
                    last_turn_at=last_turn,
                    cache_deadline=cache_deadline,
                    created_at=(metadata.created_at or metadata.started_at)
                    if metadata
                    else record.started_at or "",
                    mux_terminal=metadata.mux_terminal if metadata else None,
                    harness=harness,
                    activity_at=record.terminal.finished_at
                    if record.terminal
                    else record.started_at or "",
                    reentry=Blocked(archived),
                    start_from=Blocked(archived),
                    agent=record.agent or "",
                    model=models.get((harness, native_id or ""), record.model or ""),
                    work_label=record.work_id or "",
                    task_cwd=record.task_cwd or record.execution_cwd or "",
                )
            )
            continue
        live = record.chat_id in live_chat_ids
        idle = idle_states.get((record.harness, record.harness_session_id or ""))
        fallback = record.stopped_at or record.started_at
        last_turn, cache_deadline = _turn_metadata(record.harness, fallback, live, idle)

        row_model = models.get((record.harness, record.harness_session_id or ""), record.model)
        rows.append(
            SessionListRow(
                chat_id=record.chat_id,
                session_generation=record.session_instance_id
                or record.harness_session_id
                or record.started_at,
                created_at=record.created_at or record.started_at,
                harness=record.harness or "",
                mux_terminal=record.mux_terminal,
                last_turn_at=last_turn,
                cache_deadline=cache_deadline,
                activity_at=record.stopped_at or record.started_at,
                reentry=Blocked("historical record; read-only, cannot resume or fork")
                if record.record_mode == "historical"
                else decide_reentry(
                    chat_id=record.chat_id,
                    live=live,
                    harness=record.harness,
                    plugin_held=holds_row(record),
                    has_harness_session=(
                        record.chat_id in recorded_harness_sessions
                        and record.native_key() is not None
                    ),
                ),
                start_from=decide_start_from(
                    chat_id=record.chat_id,
                    # Not ``recorded_harness_sessions``: that excludes historical records,
                    # which `--from` still reads.
                    has_harness_session=bool((record.harness_session_id or "").strip()),
                ),
                agent=record.agent,
                model=row_model,
                work_label=record.active_work_id or "",
                task_cwd=record.task_cwd or record.execution_cwd or "",
            )
        )

    return SessionListOutput(rows=tuple(rows), total_count=page.total)


__all__ = [
    "SessionListInput",
    "SessionListOutput",
    "SessionListRow",
    "session_list_sync",
]
