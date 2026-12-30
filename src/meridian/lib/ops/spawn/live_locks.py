"""Fast lock-based live-session checks without opening or building ``HistoryIndex``."""

from __future__ import annotations

import os
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.ops.spawn.idle import row_idle
from meridian.lib.platform.locking import try_lock_file
from meridian.lib.state.launch_lock import shared_try
from meridian.lib.state.machine_ids import recent_claim_roots
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import SpawnStateQuarantined, read_state
from meridian.lib.state.user_paths import project_lifetime_lock_path

# Window during which a brand-new spawn may report running before taking the project lifetime lock.
NEW_CLAIM_WINDOW_SECONDS = 120.0


@dataclass(frozen=True)
class OpenSession:
    """One live session observed via its ``launch.lock`` and idle estimate."""

    label: str
    harness: str
    warm: bool = True


def project_lifetime_lock_held(runtime_root: Path) -> bool:
    """Whether *runtime_root*'s project lifetime lock exists and is currently held shared."""

    lock_path = project_lifetime_lock_path(runtime_root)
    if not lock_path.exists():
        return False
    try:
        with try_lock_file(lock_path, reentrant=False, read_only_existing=True) as handle:
            return handle is None
    except OSError:
        return True


def _has_recent_claim(runtime_root: Path) -> bool:
    try:
        resolved = runtime_root.resolve()
        return any(
            root.resolve() == resolved for root in recent_claim_roots(NEW_CLAIM_WINDOW_SECONDS)
        )
    except OSError:
        return True


def _project_has_no_live_sessions(runtime_root: Path) -> bool:
    """O(1) empty fast path; returns True only when the lifetime lock exists, is unheld,
    and no recent claim falls in the startup window."""

    if not project_lifetime_lock_path(runtime_root).exists():
        return False
    if project_lifetime_lock_held(runtime_root):
        return False
    return not _has_recent_claim(runtime_root)


def _session_cache_cold(runtime_root: Path, row: SpawnRecord, now: datetime) -> bool:
    """Return True only when ``row_idle`` explicitly estimates *row*'s cache as cold.

    Active turns, missing idle records, missing TTLs, and read errors all return False so the
    session is treated as warm.
    """

    try:
        idle = row_idle(runtime_root, row)
    except (OSError, ValueError):
        return False
    if idle is None or idle.warm_until is None:
        return False
    try:
        warm_until = datetime.fromisoformat(idle.warm_until.replace("Z", "+00:00"))
    except ValueError:
        return False
    return now >= warm_until


def open_sessions_in_project(project_root: Path) -> tuple[OpenSession, ...]:
    """Live sessions currently open in *project_root*, without opening or building SQLite.

    Uses the project lifetime lock for an O(1) empty fast path and scans per-spawn
    ``launch.lock`` files directly, reading ``state.json`` and idle state only for exclusively
    held runners.
    """

    try:
        runtime_root = resolve_runtime_authority_for_read(project_root).runtime_root
    except (OSError, ValueError):
        return ()
    if runtime_root is None or not runtime_root.is_dir():
        return ()
    spawns_dir = runtime_root / "spawns"
    if not spawns_dir.is_dir():
        return ()
    if _project_has_no_live_sessions(runtime_root):
        return ()

    now = datetime.now(UTC)
    by_label: dict[str, OpenSession] = {}
    try:
        with os.scandir(spawns_dir) as entries:
            for entry in entries:
                if entry.name.startswith(".") or not entry.is_dir():
                    continue
                try:
                    if shared_try(Path(entry.path) / "launch.lock") is not False:
                        continue
                    row = read_state(spawns_dir, entry.name, include_prompt=False)
                except SpawnStateQuarantined as exc:
                    label = (exc.report.current_chat_id or exc.report.chat_id or entry.name).strip()
                    if label:
                        existing = by_label.get(label)
                        by_label[label] = OpenSession(
                            label=label,
                            harness=existing.harness if existing else "",
                            warm=True,
                        )
                    continue
                except OSError:
                    continue
                if row is None or not is_active_spawn_status(row.status):
                    continue
                label = (row.continue_chat_id or row.id).strip()
                if not label:
                    continue
                harness = (row.harness or "").strip().lower()
                warm = not _session_cache_cold(runtime_root, row, now)
                existing = by_label.get(label)
                if existing is not None:
                    by_label[label] = OpenSession(
                        label=label,
                        harness=existing.harness or harness,
                        warm=existing.warm or warm,
                    )
                else:
                    by_label[label] = OpenSession(label=label, harness=harness, warm=warm)
    except OSError:
        return ()

    return tuple(by_label.values())


__all__ = [
    "NEW_CLAIM_WINDOW_SECONDS",
    "OpenSession",
    "open_sessions_in_project",
    "project_lifetime_lock_held",
]
