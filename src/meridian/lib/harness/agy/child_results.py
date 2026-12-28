"""Project owed results to a sandbox-readable wake stamp, then deliver through the hook."""

from __future__ import annotations

import asyncio
import json
import logging
import time
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.core.logging import warn_once
from meridian.lib.harness.agy.state import busy_since, child_stamp_path, read_json, row_path
from meridian.lib.harness.agy.steps import split_step_text
from meridian.lib.harness.agy.watch import POLL_SECONDS, watcher_running
from meridian.lib.ops.spawn.owed import (
    OwedSpawnScope,
    deliver_owed_results,
    discover_owed_scope,
    read_owed_snapshot,
    select_delivery_rows,
)
from meridian.lib.platform.atomic import atomic_write_text
from meridian.lib.state.history_changes import HistoryChanges
from meridian.lib.state.history_index import HistoryIndexBusy
from meridian.lib.state.paths import observed_launches_path
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_observations import LaunchKey

if TYPE_CHECKING:
    from meridian.lib.harness.agy.holds import HeldRow

# Synchronous hook reads must not hold a model call open.
_HOOK_READ_SECONDS = 0.1
# Lease expiry and writes by another index version do not touch our marker queue.
_RECHECK_SECONDS = 30.0
logger = logging.getLogger(__name__)


def _ready(
    runtime_root: Path,
    spawn_id: str,
    *,
    deadline: float | None = None,
) -> tuple[OwedSpawnScope, tuple[SpawnRecord, ...]] | None:
    scope = discover_owed_scope(
        runtime_root=runtime_root,
        caller_spawn_id=spawn_id,
        require_primary=True,
        deadline=deadline,
    )
    snapshot = read_owed_snapshot(runtime_root=runtime_root, scope=scope)
    if snapshot.unavailable_keys:
        return None
    return scope, snapshot.finished_rows


async def watch_children(proc_dir: Path, conversation: str, row: HeldRow) -> None:
    """Signal only new results, not the same batch at each watcher re-arm."""

    stamp = child_stamp_path(proc_dir, conversation)
    signaled: frozenset[LaunchKey] = frozenset()
    pending = HistoryChanges(row.runtime_root).directory
    observations = observed_launches_path(row.runtime_root, row.spawn_id)
    last_pending: int | None = None
    last_observations: int | None = None
    recheck_at = 0.0

    def mtime(path: Path) -> int | None:
        try:
            return path.stat().st_mtime_ns
        except FileNotFoundError:
            return None

    def update() -> bool:
        nonlocal signaled
        try:
            ready = _ready(row.runtime_root, row.spawn_id)
        except ValueError:
            return False
        if ready is None or busy_since(proc_dir, conversation) is not None:
            return False
        keys = frozenset(LaunchKey.of(child) for child in select_delivery_rows(ready[1]))
        if not keys:
            stamp.unlink(missing_ok=True)
        elif keys - signaled:
            stamp.parent.mkdir(parents=True, exist_ok=True)
            atomic_write_text(stamp, "", durable=False)
        signaled = keys
        return True

    while True:
        try:
            if busy_since(proc_dir, conversation) is None and watcher_running(
                proc_dir, conversation, create=False
            ):
                # Read the write-ahead marker directory before catching up, so
                # a concurrent publish cannot be mistaken for a covered change.
                pending_change = mtime(pending)
                observation_change = mtime(observations)
                if (
                    pending_change != last_pending
                    # An acknowledgement can expose another batch. Otherwise
                    # the ledger's wait-lease renewals need not wake this poll.
                    or (signaled and observation_change != last_observations)
                    or time.monotonic() >= recheck_at
                ) and await asyncio.to_thread(update):
                    last_pending = pending_change
                    last_observations = observation_change
                    recheck_at = time.monotonic() + _RECHECK_SECONDS
        except HistoryIndexBusy:
            # Transient contention; the next poll tries again quietly.
            pass
        except Exception as exc:
            warn_once(
                ("agy_watch_children_error", conversation, type(exc).__qualname__),
                lambda error=exc: logger.warning(
                    "agy conversation %s child-result poll failed; polling continues",
                    conversation,
                    exc_info=error,
                ),
            )
        await asyncio.sleep(POLL_SECONDS)


def collect_for_turn(proc_dir: Path, conversation: str) -> list[str]:
    """Use the hook's own conversation identity and never wait for a child to finish."""

    stamp = child_stamp_path(proc_dir, conversation)
    if not stamp.exists() or (row := read_json(row_path(proc_dir, conversation))) is None:
        return []
    runtime_root = Path(row["runtime_root"])
    ready = _ready(
        runtime_root,
        row["spawn_id"],
        deadline=time.monotonic() + _HOOK_READ_SECONDS,
    )
    if ready is None:
        return []
    scope, rows = ready
    if not rows:
        stamp.unlink(missing_ok=True)
        return []
    delivery = deliver_owed_results(
        project_root=Path(row["project_root"]),
        runtime_root=runtime_root,
        caller_spawn_id=row["spawn_id"],
        parent_ids=scope.parent_ids,
        rows=rows,
        lock_timeout=_HOOK_READ_SECONDS,
        inline_reports=True,
    )
    if delivery is None:
        return []
    stamp.unlink(missing_ok=True)
    ack = json.dumps(["spawn", "ack", *delivery.ids])
    # Split reports under agy's per-step ceiling and place the ack instruction in its own
    # step so a large batch (up to DELIVERY_MAX_BYTES = 64 KiB) can never lose the ack.
    return [
        *(split_step_text(delivery.text) if delivery.text else ()),
        (
            "Acknowledge these delivered results via `mcp_meridian_meridian` with "
            f"`args: {ack}`. Do not wait for spawns still running."
        ),
    ]
