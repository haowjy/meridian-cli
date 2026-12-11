"""Process cleanup policy and action layer.

Owns all process termination decisions. Resolves scope snapshots to terminate
vs preserve, delegates to platform-specific backends, logs results.
"""

from __future__ import annotations

import os
import time
from collections.abc import Collection
from pathlib import Path

import psutil
import structlog

from meridian.lib.platform.process_scope.base import (
    PROCESS_BIRTH_UNKNOWN_EPOCH,
    CleanupResult,
    ProcessScopeSnapshot,
    RootIdentity,
    birth_time_unverified,
    check_root_identity,
)
from meridian.lib.platform.process_scope.dispatch import terminate_scope_sync
from meridian.lib.platform.process_scope.fallback import terminate_tree_sync
from meridian.lib.state.history_index import indexed_spawn_ids_for_chats
from meridian.lib.state.launch_lock import LaunchHandle, try_exclusive
from meridian.lib.state.liveness import is_process_alive, is_process_alive_with_birth
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.process_scope_projection import (
    is_scope_released,
    mark_scope_released,
    read_scope_projection,
    read_scopes_from_disk,
)
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import (
    SpawnStateQuarantined,
    iter_spawn_ids,
    read_state,
)
from meridian.lib.state.spawn_store import SpawnScan

logger = structlog.get_logger(__name__)


def _wait_for_scope_exit(scope: ProcessScopeSnapshot, *, timeout: float) -> None:

    deadline = time.monotonic() + max(0.0, timeout)
    while True:
        if birth_time_unverified(scope.root_created_at_epoch):
            alive = is_process_alive(scope.root_pid)
        else:
            alive = is_process_alive_with_birth(
                scope.root_pid,
                scope.root_created_at_epoch,
            )
        if not alive:
            return
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return
        time.sleep(min(0.05, remaining))


def terminate_recorded_spawn_scopes(
    runtime_root: Path,
    spawn_record: SpawnRecord,
    *,
    reason: str,
    grace_seconds: float = 5.0,
) -> list[CleanupResult]:

    launch = LaunchPaths.for_row(runtime_root, spawn_record)
    scopes = read_scopes_from_disk(launch)
    return _terminate_recorded_spawn_scopes(
        runtime_root,
        spawn_record,
        scopes,
        reason=reason,
        grace_seconds=grace_seconds,
    )


def terminate_legacy_worker_fallback(
    spawn_record: SpawnRecord,
    *,
    reason: str,
    grace_seconds: float = 5.0,
) -> CleanupResult | None:

    if spawn_record.worker_pid is None or spawn_record.worker_pid <= 0:
        return None
    return _terminate_legacy_worker_pid(
        spawn_record,
        reason=reason,
        grace_seconds=grace_seconds,
    )


def terminate_spawn_scopes(
    runtime_root: Path,
    spawn_record: SpawnRecord,
    *,
    reason: str,
    grace_seconds: float = 5.0,
) -> list[CleanupResult]:

    launch = LaunchPaths.for_row(runtime_root, spawn_record)
    scopes = read_scopes_from_disk(launch)
    if scopes:
        return _terminate_recorded_spawn_scopes(
            runtime_root,
            spawn_record,
            scopes,
            reason=reason,
            grace_seconds=grace_seconds,
        )

    legacy_result = terminate_legacy_worker_fallback(
        spawn_record,
        reason=reason,
        grace_seconds=grace_seconds,
    )
    if legacy_result is None:
        return []
    return [legacy_result]


def _terminate_recorded_spawn_scopes(
    runtime_root: Path,
    spawn_record: SpawnRecord,
    scopes: list[ProcessScopeSnapshot],
    *,
    reason: str,
    grace_seconds: float,
) -> list[CleanupResult]:
    results: list[CleanupResult] = []
    launch = LaunchPaths.for_row(runtime_root, spawn_record)

    for scope in scopes:
        if is_scope_released(launch, scope.release_id):
            result = CleanupResult(
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=None,
                reason=reason,
                grace_seconds=0.0,
                kill_escalated=False,
                degraded_fallback=False,
                skip_reason="already_released",
            )
            logger.debug(
                "Skipped already-released process scope.",
                spawn_id=spawn_record.id,
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=None,
                reason=reason,
                grace_seconds=0.0,
                kill_escalated=False,
                degraded_fallback=False,
                skip_reason="already_released",
            )
            results.append(result)
            continue

        if should_skip_cleanup(scope, spawn_record):
            result = CleanupResult(
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=None,
                reason=reason,
                grace_seconds=0.0,
                kill_escalated=False,
                degraded_fallback=False,
                skip_reason="active_session_lease",
            )
            logger.debug(
                "Skipped process scope cleanup — session lease active.",
                spawn_id=spawn_record.id,
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=None,
                reason=reason,
                grace_seconds=0.0,
                kill_escalated=False,
                degraded_fallback=False,
                skip_reason="active_session_lease",
            )
            results.append(result)
            continue

        result = terminate_scope_sync(scope, grace_seconds=grace_seconds, reason=reason)
        if result.resolved:
            mark_scope_released(launch, scope.release_id)
        logger.debug(
            "Terminated process scope.",
            spawn_id=spawn_record.id,
            scope_id=scope.scope_id,
            root_pid=scope.root_pid,
            descendant_count=result.descendant_count,
            reason=reason,
            grace_seconds=grace_seconds,
            kill_escalated=result.kill_escalated,
            degraded_fallback=result.degraded_fallback,
            skip_reason=result.skip_reason,
        )
        results.append(result)

    return results


def should_skip_cleanup(
    scope: ProcessScopeSnapshot,
    spawn_record: SpawnRecord,
) -> bool:
    if scope.owner_policy != "session_owned":
        return False

    # Only a verified live root keeps the scope; anything else is reclaimed (or skipped
    # by the terminate itself when the birth can't be verified).
    if check_root_identity(scope.root_pid, scope.root_created_at_epoch) is RootIdentity.VERIFIED:
        return True
    logger.debug(
        "session_owned scope root not verified live — reclaiming.",
        spawn_id=spawn_record.id,
        scope_id=scope.scope_id,
        root_pid=scope.root_pid,
        skip_reason="session_owned_process_dead",
    )
    return False


def _terminate_legacy_worker_pid(
    spawn_record: SpawnRecord,
    *,
    reason: str,
    grace_seconds: float,
) -> CleanupResult:
    worker_pid = spawn_record.worker_pid
    if worker_pid is None or worker_pid <= 0:
        return CleanupResult(
            scope_id="legacy_worker",
            root_pid=0,
            descendant_count=None,
            reason=reason,
            grace_seconds=0.0,
            kill_escalated=False,
            degraded_fallback=True,
            skip_reason="no_worker_pid",
        )

    result = terminate_tree_sync(
        pid=worker_pid,
        # Legacy rows record no birth, so this is skipped, never signalled.
        created_at_epoch=PROCESS_BIRTH_UNKNOWN_EPOCH,
        grace_secs=grace_seconds,
        reason=reason,
        scope_id="legacy_worker",
    )
    logger.debug(
        "Cleaned up spawn via legacy worker fallback.",
        spawn_id=spawn_record.id,
        affected_spawn_id=spawn_record.id,
        cleanup_target="stale_spawn",
        scope_id=result.scope_id,
        root_pid=worker_pid,
        descendant_count=result.descendant_count,
        reason=reason,
        grace_seconds=grace_seconds,
        kill_escalated=result.kill_escalated,
        degraded_fallback=True,
        skip_reason=result.skip_reason,
    )
    return result


def cancel_managed_primary(
    runtime_root: Path,
    spawn_record: SpawnRecord,
    *,
    grace_seconds: float = 10.0,
) -> list[CleanupResult]:
    """Cancel a managed primary — terminate launcher first, then backend/TUI.

    Sequenced teardown: launcher gets the first signal so any harness-driven
    session shutdown can propagate. After a brief pause, backend and TUI are
    terminated if they are still running.

    Idempotent — already-released scopes are skipped. Safe to call even when
    primary_metadata is not available (falls back to scope records only).
    """
    launch = LaunchPaths.for_row(runtime_root, spawn_record)
    scopes = read_scopes_from_disk(launch)
    results: list[CleanupResult] = []

    for scope in scopes:
        if scope.scope_id == "launcher":
            if is_scope_released(launch, scope.release_id):
                continue
            result = terminate_scope_sync(scope, grace_seconds=grace_seconds, reason="cancel")
            mark_scope_released(launch, scope.release_id)
            logger.debug(
                "Terminated managed primary launcher scope.",
                spawn_id=spawn_record.id,
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=result.descendant_count,
                reason="cancel",
                grace_seconds=grace_seconds,
                kill_escalated=result.kill_escalated,
                degraded_fallback=result.degraded_fallback,
                skip_reason=result.skip_reason,
            )
            results.append(result)

    # 2. Let launcher-driven shutdown propagate, but stop waiting as soon as
    # the launcher scope is actually gone.
    launcher_scope = next((scope for scope in scopes if scope.scope_id == "launcher"), None)
    if results and launcher_scope is not None:
        _wait_for_scope_exit(launcher_scope, timeout=min(1.0, grace_seconds))

    for scope in scopes:
        if scope.scope_id not in {"backend", "tui"}:
            continue
        if is_scope_released(launch, scope.release_id):
            result = CleanupResult(
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=None,
                reason="cancel",
                grace_seconds=0.0,
                kill_escalated=False,
                degraded_fallback=False,
                skip_reason="already_released",
            )
            logger.debug(
                "Skipped already-released managed primary runtime scope.",
                spawn_id=spawn_record.id,
                scope_id=scope.scope_id,
                root_pid=scope.root_pid,
                descendant_count=None,
                reason="cancel",
                grace_seconds=0.0,
                kill_escalated=False,
                degraded_fallback=False,
                skip_reason="already_released",
            )
            results.append(result)
            continue
        result = terminate_scope_sync(scope, grace_seconds=grace_seconds, reason="cancel")
        mark_scope_released(launch, scope.release_id)
        logger.debug(
            "Terminated managed primary runtime scope.",
            spawn_id=spawn_record.id,
            scope_id=scope.scope_id,
            root_pid=scope.root_pid,
            descendant_count=result.descendant_count,
            reason="cancel",
            grace_seconds=grace_seconds,
            kill_escalated=result.kill_escalated,
            degraded_fallback=result.degraded_fallback,
            skip_reason=result.skip_reason,
        )
        results.append(result)

    return results


def reclaim_session_owned_scopes_for_chat(
    runtime_root: Path,
    chat_id: str,
    held: LaunchHandle | None = None,
    *,
    grace_seconds: float = 5.0,
    require_live_root: bool = False,
) -> list[CleanupResult]:
    """Reclaim all session_owned scopes on spawns belonging to a chat.

    Called at session exit. Terminates all unreleased session_owned scopes
    on spawns whose chat_id matches, regardless of which specific
    harness_session_id they reference.

    Crash repair passes ``require_live_root=True`` because it runs after a
    stale lease has been declared terminal; this keeps repair fail-closed when
    the recorded root is gone or the PID has been reused.
    """

    return reclaim_session_owned_scopes_for_chats(
        runtime_root,
        {chat_id},
        held=held,
        grace_seconds=grace_seconds,
        require_live_root=require_live_root,
    )


def reclaim_session_owned_scopes_for_chats(
    runtime_root: Path,
    chat_ids: Collection[str],
    *,
    held: LaunchHandle | None = None,
    grace_seconds: float = 5.0,
    require_live_root: bool = False,
) -> list[CleanupResult]:
    """Reclaim session-owned scopes for selected chats in one streamed spawn pass.

    A spawn's scopes are reclaimed only while holding its launch lock exclusively and without
    waiting: a busy lock means a live runner (or a brief holder) owns them, so the spawn is
    skipped. ``held`` is the runner's own handle, used for its own spawn because a second
    ``acquire`` in the same process would find it Busy and skip its own scopes.
    """

    selected = frozenset(chat_ids)
    if not selected:
        return []
    spawns_dir = runtime_root / "spawns"
    if not spawns_dir.is_dir():
        return []
    indexed_ids = indexed_spawn_ids_for_chats(runtime_root, selected)
    if indexed_ids is not None:
        if held is not None:
            indexed_ids.add(str(held.spawn_id))
        candidate_ids = sorted(indexed_ids)
    else:
        candidate_ids = list(iter_spawn_ids(spawns_dir))
    candidates: list[SpawnRecord] = []
    for stored_spawn_id in candidate_ids:
        try:
            record = read_state(spawns_dir, stored_spawn_id, include_prompt=False)
        except SpawnStateQuarantined:
            continue
        if record is None or record.entry_chat_id not in selected:
            continue
        candidates.append(record)

    results: list[CleanupResult] = []
    for candidate in SpawnScan.ordered(candidates, ()).records:
        # A row from before launch locks (``None``) is acted on, as before: its scopes are
        # read from the top-level directory, which no reopened launch ever uses.
        with try_exclusive(runtime_root, candidate.id, held) as locked:
            if locked is False:
                continue
            # The scan above ran without the lock: a continue may have moved the row's
            # launch or chat since, so judge the row as it is now.
            try:
                record = read_state(spawns_dir, candidate.id, include_prompt=False)
            except SpawnStateQuarantined:
                continue
            if record is None or record.entry_chat_id not in selected:
                continue
            results.extend(
                _reclaim_row_scopes(
                    runtime_root,
                    record,
                    grace_seconds=grace_seconds,
                    require_live_root=require_live_root,
                )
            )
    return results


def _reclaim_row_scopes(
    runtime_root: Path,
    record: SpawnRecord,
    *,
    grace_seconds: float,
    require_live_root: bool,
) -> list[CleanupResult]:
    results: list[CleanupResult] = []
    chat_id = str(record.entry_chat_id)
    launch = LaunchPaths.for_row(runtime_root, record)
    for scope in read_scopes_from_disk(launch):
        if scope.owner_policy != "session_owned":
            continue
        if is_scope_released(launch, scope.release_id):
            continue
        if require_live_root:
            skip_reason = _live_root_skip_reason(scope)
            if skip_reason is not None:
                result = CleanupResult(
                    scope_id=scope.scope_id,
                    root_pid=scope.root_pid,
                    descendant_count=None,
                    reason="session_exit",
                    grace_seconds=0.0,
                    kill_escalated=False,
                    degraded_fallback=False,
                    skip_reason=skip_reason,
                )
                logger.debug(
                    "Skipped session-owned scope reclaim during crash repair.",
                    spawn_id=record.id,
                    scope_id=scope.scope_id,
                    root_pid=scope.root_pid,
                    descendant_count=None,
                    reason="session_exit",
                    grace_seconds=0.0,
                    kill_escalated=False,
                    degraded_fallback=False,
                    skip_reason=skip_reason,
                    chat_id=chat_id,
                )
                results.append(result)
                continue
        result = terminate_scope_sync(scope, grace_seconds=grace_seconds, reason="session_exit")
        if result.resolved:
            mark_scope_released(launch, scope.release_id)
        logger.debug(
            "Reclaimed session-owned scope at session exit.",
            spawn_id=record.id,
            scope_id=scope.scope_id,
            root_pid=scope.root_pid,
            descendant_count=result.descendant_count,
            reason="session_exit",
            grace_seconds=grace_seconds,
            kill_escalated=result.kill_escalated,
            degraded_fallback=result.degraded_fallback,
            skip_reason=result.skip_reason,
            chat_id=chat_id,
        )
        results.append(result)
    return results


def _live_root_skip_reason(scope: ProcessScopeSnapshot) -> str | None:
    identity = check_root_identity(scope.root_pid, scope.root_created_at_epoch)
    if identity is RootIdentity.VERIFIED:
        return None
    return {
        RootIdentity.MISSING: "root_not_alive",
        RootIdentity.REUSED: "pid_reuse_detected",
        RootIdentity.UNKNOWN: "birth_unknown",
    }[identity]


def _unknown_scope_gone(pid: int, pgid: int | None) -> bool:
    # Signal 0 only. Permission errors and zombies are not proof of absence.
    if psutil.pid_exists(pid):
        return False
    return pgid is None or _group_gone(pgid)


def _group_gone(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return True
    except PermissionError:
        return False
    return False


def sweep_unreleased_scopes(launch: LaunchPaths, spawn_id: str) -> None:
    """Stop every scope the last launch left, or refuse: containment needs proof, not a guess."""
    projection = read_scope_projection(launch)
    for scope in projection.scopes:
        if scope.release_id in projection.released_ids:
            continue
        if birth_time_unverified(scope.root_created_at_epoch):
            if not _unknown_scope_gone(scope.root_pid, scope.pgid):
                raise ValueError(
                    f"Cannot safely sweep PID {scope.root_pid} with unknown birth; "
                    f"use --fork {spawn_id} to branch without touching it"
                )
        else:
            result = terminate_scope_sync(scope, grace_seconds=5.0, reason="continue_sweep")
            if not result.resolved:
                raise ValueError(
                    f"Cannot safely sweep PID {scope.root_pid}: {result.skip_reason}; "
                    f"use --fork {spawn_id}"
                )
            # A PID cannot be reused while it is still a process-group ID.
            # Other groups need their own absence proof; never signal them.
            if (
                result.skip_reason == "pid_reuse_detected"
                and scope.pgid not in (None, scope.root_pid)
                and not _group_gone(scope.pgid)
            ):
                raise ValueError(
                    f"Cannot safely sweep live group {scope.pgid}; use --fork {spawn_id}"
                )
        mark_scope_released(launch, scope.release_id)


__all__ = [
    "cancel_managed_primary",
    "reclaim_session_owned_scopes_for_chat",
    "reclaim_session_owned_scopes_for_chats",
    "should_skip_cleanup",
    "sweep_unreleased_scopes",
    "terminate_legacy_worker_fallback",
    "terminate_recorded_spawn_scopes",
    "terminate_spawn_scopes",
]
