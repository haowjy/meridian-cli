from __future__ import annotations

import errno
import os
import time
from collections.abc import Collection, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

import structlog
from pydantic import BaseModel, ConfigDict

from meridian.lib.bootstrap.services import RuntimeReadContext
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.domain import is_terminal_spawn_status
from meridian.lib.core.logging import warn_once
from meridian.lib.harness.command_ports import consumed_launches
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read, runtime_context
from meridian.lib.state import history_index
from meridian.lib.state.history_index import HistoryIndexBusy
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import SpawnStateQuarantined
from meridian.lib.state.spawn_observations import (
    LaunchKey,
    delivered_launches,
    leased_launches,
)
from meridian.lib.state.spawn_observations import record as record_spawn_observation
from meridian.lib.state.spawn_ownership import (
    is_live_chat_primary,
    is_owed_child,
    owed_launches,
    owned_parent_ids,
)
from meridian.lib.state.spawn_status import read_derived, read_launch

from .models import SpawnDetailOutput, bound_delivery_reports, render_delivery
from .query import detail_from_row

_COLLECT_POLL_INTERVAL_SECS = 1.0
_DELIVERY_MAX_MEMBERS = 32
_OBSERVATION_LOCK_TIMEOUT_SECS = 1.0
logger = structlog.get_logger(__name__)


class SpawnCollectInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    exclude: tuple[str, ...] = ()
    project_root: str | None = None


class SpawnCollectOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    kind: Literal["delivery", "empty"]
    ids: tuple[str, ...]
    text: str

    def to_wire(self) -> dict[str, object]:
        return {"kind": self.kind, "ids": list(self.ids), "text": self.text}


class SpawnAckInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    spawn_ids: tuple[str, ...]
    project_root: str | None = None


class SpawnAckOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    acked: tuple[str, ...]
    not_consumed: tuple[str, ...] = ()

    def to_wire(self) -> dict[str, object]:
        wire: dict[str, object] = {"acked": list(self.acked)}
        if self.not_consumed:
            wire["not_consumed"] = list(self.not_consumed)
        return wire


_EMPTY = SpawnCollectOutput(kind="empty", ids=(), text="")


@dataclass(frozen=True)
class OwedSpawnScope:
    """Fixed launch candidates and the parents whose observations consume them."""

    parent_ids: tuple[str, ...]
    candidates: tuple[LaunchKey, ...]


@dataclass(frozen=True)
class OwedSnapshot:
    """Readable, unleased owed rows plus candidates that cannot settle yet.

    A row is one launch's: the spawn's current row, or the archive of a launch a continue
    moved past.
    """

    rows: tuple[SpawnRecord, ...]
    pending_keys: tuple[LaunchKey, ...]
    unavailable_keys: tuple[LaunchKey, ...]

    @property
    def finished_rows(self) -> tuple[SpawnRecord, ...]:
        return tuple(row for row in self.rows if is_terminal_spawn_status(row.status))


def delivery_details(
    *,
    project_root: Path,
    runtime_root: Path,
    rows: Sequence[SpawnRecord],
    inline_reports: bool = False,
) -> tuple[SpawnDetailOutput, ...]:
    """Rows' details for ``render_delivery``, with inline reports sharing one byte budget.

    Once a continue starts the next launch, ``spawn show`` and ``spawn report show`` describe
    that one, so a delivered earlier launch carries its own report.
    """

    details: list[SpawnDetailOutput] = []
    for row in rows:
        include_report = inline_reports or (
            (current := read_derived(runtime_root, row.id)) is not None
            and current.launch_number != row.launch_number
        )
        detail = detail_from_row(
            project_root=project_root,
            row=row,
            include_report_body=include_report,
            runtime_root=runtime_root,
        )
        if include_report and detail.report_body is None:
            detail = detail.model_copy(update={"report_body": "(no report was written)"})
        details.append(detail)
    return bound_delivery_reports(details)


def select_delivery_rows(rows: Sequence[SpawnRecord]) -> tuple[SpawnRecord, ...]:
    """Take one oldest-first delivery batch under the shared member bound."""

    return tuple(rows[:_DELIVERY_MAX_MEMBERS])


def _roots(
    project_root: str | None,
    prepared: RuntimeReadContext | None,
) -> tuple[Path, Path | None]:
    if prepared is not None:
        return prepared.project_root, prepared.runtime_root
    authority = resolve_runtime_authority_for_read(project_root)
    return authority.project_root, authority.runtime_root


def owed_consumed_ids(runtime_root: Path, parent_ids: Sequence[str]) -> frozenset[str]:
    """Return every result-consumption source honored by CLI and Pi delivery, as launch keys.

    The one union reader: its TS twin is ``readConsumption`` in the spawn-watch extension.
    """

    consumed: set[str] = set()

    def diagnose(file: Path, error: str | None) -> None:
        if error is not None:
            warn_once(
                ("pi_consumption_source_skipped", file, error),
                lambda: logger.warning(
                    "pi_consumption_source_skipped", path=str(file), error=error
                ),
            )

    for parent_id in set(parent_ids):
        consumed.update(consumed_launches(runtime_root, parent_id, on_read=diagnose))
    return frozenset(consumed)


def discover_owed_scope(
    *,
    runtime_root: Path,
    chat_id: str,
    caller_spawn_id: str,
    parent_ids: tuple[str, ...] | None = None,
    excluded: frozenset[str] = frozenset(),
    require_primary: bool = False,
    deadline: float | None = None,
    snapshot: history_index.HistorySnapshot | None = None,
) -> OwedSpawnScope:
    """Discover one caller's fixed set of potentially owed background launches.

    Candidates are the parents' current background children plus the launches a continue
    moved past while still owed (the index's ``owed_launches`` side table), whichever parent
    the spawn belongs to now. ``excluded`` holds spawn IDs: every launch of one is excluded.

    A primary owns direct children across every primary generation of its chat; a
    nested caller owns only its own direct children (see
    :func:`meridian.lib.state.spawn_ownership.owned_parent_ids`). Authority
    revalidation and live lease subtraction happen in :func:`read_owed_snapshot`.
    A caller that already computed ``parent_ids`` passes them so both share one root set.
    """

    current = read_derived(runtime_root, caller_spawn_id)
    if require_primary and not is_live_chat_primary(current, chat_id=chat_id):
        raise ValueError("Spawn collection caller is not this chat's primary")
    if parent_ids is not None:
        if not parent_ids:
            return OwedSpawnScope(parent_ids=(), candidates=())
    elif current is None or (
        current.kind == "primary" and not is_live_chat_primary(current, chat_id=chat_id)
    ):
        return OwedSpawnScope(parent_ids=(), candidates=())

    def _read_from(
        snap: history_index.HistorySnapshot,
    ) -> tuple[tuple[str, ...], tuple[LaunchKey, ...]]:
        resolved_parents = (
            parent_ids
            if parent_ids is not None
            else owned_parent_ids(
                runtime_root,
                current,
                chat_id=chat_id,
                caller_spawn_id=caller_spawn_id,
                snapshot=snap,
            )
        )
        if not resolved_parents:
            return (), ()
        return resolved_parents, owed_launches(snap, resolved_parents)

    if snapshot is not None:
        resolved_parents, owed = _read_from(snapshot)
    else:
        with history_index.HistoryIndex(runtime_root).snapshot(deadline=deadline) as snap:
            resolved_parents, owed = _read_from(snap)
    if not resolved_parents:
        return OwedSpawnScope(parent_ids=(), candidates=())

    consumed = owed_consumed_ids(runtime_root, resolved_parents)
    candidates = tuple(
        key for key in owed if str(key) not in consumed and key.spawn_id not in excluded
    )
    return OwedSpawnScope(parent_ids=resolved_parents, candidates=candidates)


def read_owed_snapshot(
    *,
    runtime_root: Path,
    scope: OwedSpawnScope,
) -> OwedSnapshot:
    """Re-read one fixed candidate set and subtract consumption and live leases."""

    consumed = owed_consumed_ids(runtime_root, scope.parent_ids)
    owed = tuple(key for key in scope.candidates if str(key) not in consumed)
    if not owed:
        return OwedSnapshot(rows=(), pending_keys=(), unavailable_keys=())
    leased = leased_launches(runtime_root, scope.parent_ids)
    rows: list[SpawnRecord] = []
    pending: list[LaunchKey] = []
    unavailable: list[LaunchKey] = []
    for key in owed:
        if str(key) in leased:
            pending.append(key)
            continue
        try:
            row = read_launch(runtime_root, *key)
        except (OSError, SpawnStateQuarantined):
            pending.append(key)
            unavailable.append(key)
            continue
        if row is None:
            continue
        if row.parent_id not in scope.parent_ids or not is_owed_child(row):
            continue
        rows.append(row)
        if not is_terminal_spawn_status(row.status):
            pending.append(key)
    return OwedSnapshot(
        rows=tuple(rows),
        pending_keys=tuple(pending),
        unavailable_keys=tuple(unavailable),
    )


def resolve_owed_finished_rows(
    *,
    runtime_root: Path,
    chat_id: str,
    caller_spawn_id: str,
    parent_ids: tuple[str, ...],
    excluded_refs: Collection[LaunchKey],
    deadline: float | None = None,
    snapshot: history_index.HistorySnapshot | None = None,
) -> tuple[SpawnRecord, ...]:
    """Resolve every finished owed row for no-argument wait, oldest first, uncapped."""

    scope = discover_owed_scope(
        runtime_root=runtime_root,
        chat_id=chat_id,
        caller_spawn_id=caller_spawn_id,
        parent_ids=parent_ids,
        deadline=deadline,
        snapshot=snapshot,
    )
    owed_snapshot = read_owed_snapshot(runtime_root=runtime_root, scope=scope)
    return tuple(
        row
        for row in owed_snapshot.rows
        if LaunchKey.of(row) not in excluded_refs and is_terminal_spawn_status(row.status)
    )


def collect_owed_sync(
    payload: SpawnCollectInput,
    ctx: RuntimeContext | None = None,
    *,
    prepared: RuntimeReadContext | None = None,
) -> SpawnCollectOutput:
    """Block for the next owed delivery without consuming any result."""

    resolved_context = runtime_context(ctx)
    chat_id = (resolved_context.chat_id or "").strip()
    if not chat_id:
        raise ValueError("Spawn collection requires MERIDIAN_CHAT_ID")
    current_spawn_id = str(resolved_context.spawn_id) if resolved_context.spawn_id else None
    if current_spawn_id is None:
        raise ValueError("Spawn collection requires MERIDIAN_SPAWN_ID")
    project_root, runtime_root = _roots(payload.project_root, prepared)
    if runtime_root is None:
        return _EMPTY

    excluded = frozenset(spawn_id.strip() for spawn_id in payload.exclude if spawn_id.strip())
    parent_pid = os.getppid()
    scope: OwedSpawnScope | None = None
    while os.getppid() == parent_pid:
        try:
            scope = discover_owed_scope(
                runtime_root=runtime_root,
                chat_id=chat_id,
                caller_spawn_id=current_spawn_id,
                excluded=excluded,
                require_primary=True,
                deadline=time.monotonic() + _COLLECT_POLL_INTERVAL_SECS,
            )
            break
        except (HistoryIndexBusy, OSError, SpawnStateQuarantined):
            time.sleep(_COLLECT_POLL_INTERVAL_SECS)
    if scope is None:
        return _EMPTY

    # Set from the first snapshot: when nothing was finished yet, wait for the
    # whole owed batch instead of delivering the first child to finish.
    wait_for_batch: bool | None = None
    while os.getppid() == parent_pid:
        snapshot = read_owed_snapshot(runtime_root=runtime_root, scope=scope)
        if snapshot.unavailable_keys:
            time.sleep(_COLLECT_POLL_INTERVAL_SECS)
            continue
        if not snapshot.rows and not snapshot.pending_keys:
            return _EMPTY
        terminal = snapshot.finished_rows
        if wait_for_batch is None:
            wait_for_batch = not terminal
        if terminal and not (wait_for_batch and snapshot.pending_keys):
            delivery = deliver_owed_results(
                project_root=project_root,
                runtime_root=runtime_root,
                caller_spawn_id=current_spawn_id,
                parent_ids=scope.parent_ids,
                rows=terminal,
            )
            if delivery is not None:
                return delivery
        time.sleep(_COLLECT_POLL_INTERVAL_SECS)
    return _EMPTY


def deliver_owed_results(
    *,
    project_root: Path,
    runtime_root: Path,
    caller_spawn_id: str,
    parent_ids: tuple[str, ...],
    rows: Sequence[SpawnRecord],
    lock_timeout: float = _OBSERVATION_LOCK_TIMEOUT_SECS,
    inline_reports: bool = False,
) -> SpawnCollectOutput | None:
    """Render and record a finished batch for acknowledgement. None means retry later."""

    delivered_rows = select_delivery_rows(rows)
    text = render_delivery(
        delivery_details(
            project_root=project_root,
            runtime_root=runtime_root,
            rows=delivered_rows,
            inline_reports=inline_reports,
        ),
        inline_reports=inline_reports,
    )
    # An explicit wait or ack may have taken a result meanwhile.
    taken = owed_consumed_ids(runtime_root, parent_ids) | leased_launches(runtime_root, parent_ids)
    delivered: dict[str, list[int]] = {}
    for row in delivered_rows:
        key = LaunchKey.of(row)
        if str(key) in taken:
            return None
        delivered.setdefault(key.spawn_id, []).append(key.n)
    # An ack must be able to read the delivered launch numbers.
    if not _record_best_effort(
        runtime_root, caller_spawn_id, lock_timeout=lock_timeout, delivered_set=delivered
    ):
        return None
    return SpawnCollectOutput(kind="delivery", ids=tuple(delivered), text=text)


def _record_best_effort(
    runtime_root: Path,
    caller_spawn_id: str | None,
    *,
    lock_timeout: float = _OBSERVATION_LOCK_TIMEOUT_SECS,
    **changes: Any,
) -> bool:
    """Write to the caller's ledger; whether it was written.

    Consumption writes may fail: that costs a repeated delivery, never a lost one. The
    delivery record may not: ``collect`` retries until it is written.
    """

    try:
        recorded = record_spawn_observation(
            runtime_root=runtime_root,
            parent_spawn_id=caller_spawn_id,
            lock_timeout=lock_timeout,
            **changes,
        )
    except OSError as exc:
        log = (
            logger.debug
            if isinstance(exc, PermissionError) or exc.errno == errno.EROFS
            else logger.warning
        )
        log(
            "spawn_result_consumption_failed",
            caller_spawn_id=caller_spawn_id,
            error_type=type(exc).__name__,
            error=str(exc),
        )
        return False
    if not recorded:
        logger.warning("spawn_result_consumption_not_recorded", caller_spawn_id=caller_spawn_id)
    return recorded


def record_result_shown_to_caller(
    *,
    runtime_root: Path | None,
    caller: RuntimeContext,
    spawn_id: str,
    launch_number: int,
) -> None:
    """Best-effort consumption for a launch's result shown to a calling spawn."""

    observer = caller.caller_in(runtime_root)
    if runtime_root is None or observer is None:
        return
    _record_best_effort(
        runtime_root,
        str(observer),
        observed_add=(str(LaunchKey(spawn_id, launch_number)),),
    )


def consume_result_if_shown(
    *,
    observe: bool,
    runtime_root: Path | None,
    caller: RuntimeContext,
    spawn_id: str,
    launch_number: int,
    status: str,
    body: str | None,
) -> None:
    """Consume a non-empty terminal result returned to an observing caller."""

    if observe and is_terminal_spawn_status(status) and (body or "").strip():
        record_result_shown_to_caller(
            runtime_root=runtime_root,
            caller=caller,
            spawn_id=spawn_id,
            launch_number=launch_number,
        )


def _finished_owed_keys(
    runtime_root: Path, context: RuntimeContext, caller_spawn_id: str, spawn_ids: Collection[str]
) -> tuple[str, ...]:
    """Ledger keys of the owed, unconsumed launches of ``spawn_ids`` that have finished.

    A launch still running is never included: acking it would consume a result nobody saw.
    """

    if not spawn_ids:
        return ()
    chat_id = (context.chat_id or "").strip()
    caller = read_derived(runtime_root, caller_spawn_id)
    if not chat_id and caller is not None and caller.kind == "primary":
        raise ValueError("Spawn acknowledgement requires MERIDIAN_CHAT_ID")
    scope = discover_owed_scope(
        runtime_root=runtime_root,
        chat_id=chat_id,
        caller_spawn_id=caller_spawn_id,
    )
    finished: list[str] = []
    for key in scope.candidates:
        if key.spawn_id not in spawn_ids:
            continue
        row = read_launch(runtime_root, *key)
        if row is not None and is_terminal_spawn_status(row.status):
            finished.append(str(key))
    return tuple(finished)


def ack_owed_sync(
    payload: SpawnAckInput,
    ctx: RuntimeContext | None = None,
    *,
    prepared: RuntimeReadContext | None = None,
) -> SpawnAckOutput:
    """Durably consume delivered launches under the caller's primary generation.

    IDs are the spawn IDs ``spawn collect`` returned. Each consumes exactly the launches that
    delivery recorded; with no record (a person running ``spawn ack``), the spawn's finished,
    owed, unconsumed launches. Never a launch still running.
    """

    resolved_context = runtime_context(ctx)
    parent_spawn_id = str(resolved_context.spawn_id) if resolved_context.spawn_id else None
    if parent_spawn_id is None:
        raise ValueError("Spawn acknowledgement requires MERIDIAN_SPAWN_ID")
    _, runtime_root = _roots(payload.project_root, prepared)
    if runtime_root is None:
        raise ValueError("Project has no runtime state")
    acked = tuple(
        dict.fromkeys(spawn_id.strip() for spawn_id in payload.spawn_ids if spawn_id.strip())
    )
    recorded_ids = {
        spawn_id for spawn_id, ns in delivered_launches(runtime_root, parent_spawn_id).items() if ns
    }
    unrecorded = frozenset(acked) - recorded_ids
    fallback = _finished_owed_keys(runtime_root, resolved_context, parent_spawn_id, unrecorded)
    recorded = record_spawn_observation(
        runtime_root=runtime_root,
        parent_spawn_id=parent_spawn_id,
        observed_add=fallback,
        ack_delivered=acked,
    )
    if not recorded:
        raise ValueError(f"Spawn acknowledgement: spawn '{parent_spawn_id}' is not published")
    consumed = recorded_ids | {key.partition(":")[0] for key in fallback}
    return SpawnAckOutput(
        acked=tuple(spawn_id for spawn_id in acked if spawn_id in consumed),
        not_consumed=tuple(spawn_id for spawn_id in acked if spawn_id not in consumed),
    )


__all__ = [
    "SpawnAckInput",
    "SpawnAckOutput",
    "SpawnCollectInput",
    "SpawnCollectOutput",
    "ack_owed_sync",
    "collect_owed_sync",
    "consume_result_if_shown",
    "deliver_owed_results",
    "delivery_details",
    "discover_owed_scope",
    "owed_consumed_ids",
    "read_owed_snapshot",
    "record_result_shown_to_caller",
    "resolve_owed_finished_rows",
    "select_delivery_rows",
]
