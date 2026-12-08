"""Remove history index namespaces that only older builds use.

Each index schema and session format owns a namespace (``history_changes.versioned``):
its SQLite file, marker queue, initialization latch and catch-up/database/marker
locks. An upgrade starts a new namespace and leaves the old one behind.
"""

from __future__ import annotations

import logging
import os
import re
import shutil
import sqlite3
import time
from contextlib import ExitStack, closing
from dataclasses import dataclass
from pathlib import Path
from typing import IO

from meridian.lib.platform.locking import try_lock_file, unlink_validated_lock
from meridian.lib.state.history_changes import CURRENT_NAMESPACE, HistoryNamespace, versioned

logger = logging.getLogger(__name__)

# An older build still installed beside this one keeps its index while it is used.
# Its connections last one operation, so between operations it holds nothing; after
# a removal its next query rebuilds the index, which costs minutes on a large project.
IDLE_SECONDS = 7 * 24 * 60 * 60

_NAMESPACE = re.compile(r"-v(\d+)-sessions-v(\d+)(?:\.|$)")


@dataclass(frozen=True)
class HistoryIndexGcStats:
    removed: tuple[HistoryNamespace, ...] = ()
    bytes_freed: int = 0


def gc_obsolete_history_indexes(runtime_root: Path) -> HistoryIndexGcStats:
    """Remove each older namespace that is idle and whose locks are all free."""
    found: set[HistoryNamespace] = set()
    for directory in (runtime_root, runtime_root / "history-index", runtime_root / "locks"):
        try:
            names = os.listdir(directory)
        except OSError:
            continue
        for name in names:
            if match := _NAMESPACE.search(name):
                found.add((int(match[1]), int(match[2])))
    removed: list[HistoryNamespace] = []
    freed = 0
    # A newer namespace belongs to a newer build that may still run after a downgrade.
    for namespace in sorted(found):
        if namespace >= CURRENT_NAMESPACE:
            continue
        try:
            size = _remove_namespace(runtime_root, namespace)
        except OSError as exc:
            logger.warning("Could not remove history index %s: %s", versioned("", namespace), exc)
            continue
        if size is not None:
            removed.append(namespace)
            freed += size
    return HistoryIndexGcStats(tuple(removed), freed)


def _remove_namespace(root: Path, namespace: HistoryNamespace) -> int | None:
    """Return bytes freed, or None when a build holds or recently used the namespace."""
    index_dir = root / "history-index"
    database = index_dir / f"{versioned('history', namespace)}.sqlite3"
    wal = Path(f"{database}-wal")
    database_files = (database, wal, Path(f"{database}-shm"), Path(f"{database}-journal"))
    stage = index_dir / f".{versioned('build', namespace)}.sqlite3"
    stage_files = (stage, Path(f"{stage}-journal"))
    failure = root / f"{versioned('history-index-init-failure', namespace)}.json"
    pending = index_dir / versioned("pending", namespace)
    # The order the owning build takes them in: catch-up, database, markers.
    locks = tuple(
        root / "locks" / f"{versioned(stem, namespace)}.lock"
        for stem in ("history-catchup", "history-database", "history-markers")
    )

    # Before locking: a lock is created by taking it, and a kept namespace may lack one.
    files = [*database_files, *stage_files, failure, pending]
    if pending.is_dir():
        files.extend(pending.iterdir())
    last_used, size = 0.0, 0
    for path in files:
        try:
            stat = path.stat()
        except FileNotFoundError:
            continue
        # A read changes no mtime; relatime still records it in atime once a day.
        last_used = max(last_used, stat.st_mtime, stat.st_atime if path == database else 0)
        size += stat.st_size
    if time.time() - last_used < IDLE_SECONDS:
        return None

    with ExitStack() as stack:
        handles: list[IO[bytes]] = []
        for lock in locks:
            handle = stack.enter_context(try_lock_file(lock, reentrant=False))
            if handle is None:
                return None
            handles.append(handle)

        # Removal must survive interruption at any step. The latch goes first: left
        # behind without the database, it would stop the old build from rebuilding.
        failure.unlink(missing_ok=True)
        for path in stage_files:
            path.unlink(missing_ok=True)
        # A WAL left without its database would be replayed into a database rebuilt
        # at that path, so fold it in first; then any removal order is safe.
        if database.exists() and wal.exists() and wal.stat().st_size and not _checkpoint(database):
            logger.warning("History index %s has an unfoldable WAL; left in place", database)
            return None
        for path in database_files:
            path.unlink(missing_ok=True)
        if pending.exists():
            shutil.rmtree(pending)
        for lock, handle in zip(locks, handles, strict=True):
            unlink_validated_lock(lock, handle)
    return size


def _checkpoint(database: Path) -> bool:
    try:
        with closing(sqlite3.connect(database, timeout=0)) as db:
            busy, _, _ = db.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
    except sqlite3.Error:
        return False
    return not busy


__all__ = ["HistoryIndexGcStats", "gc_obsolete_history_indexes"]
