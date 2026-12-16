"""Remove history index namespaces that only older builds use.

Each index schema and session format owns a namespace (``history_changes.versioned``):
its SQLite file, marker queue, initialization latch and catch-up/database/marker
locks, named by ``HistoryIndex`` and ``HistoryChanges``. An upgrade starts a new
namespace and leaves the old one behind.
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
from meridian.lib.state.history_index import HistoryIndex
from meridian.lib.state.native_search_index import remove_obsolete_native_search_indexes

logger = logging.getLogger(__name__)

# An older build still installed beside this one keeps its index while it is used.
# Its connections last one operation, so between operations it holds nothing; after
# a removal its next query rebuilds the index (seconds, even on a large project).
IDLE_SECONDS = 7 * 24 * 60 * 60


@dataclass(frozen=True)
class HistoryIndexGcStats:
    removed: tuple[HistoryNamespace, ...] = ()
    bytes_freed: int = 0


@dataclass(frozen=True)
class _Files:
    """A namespace's files, named by the classes that create them."""

    database: Path
    stage: Path
    failure: Path
    pending: Path
    # The order the owning build takes them in: catch-up, database, markers.
    locks: tuple[Path, Path, Path]

    @classmethod
    def of(cls, root: Path, namespace: HistoryNamespace) -> _Files:
        index = HistoryIndex(root, namespace)
        changes = index.changes
        return cls(
            database=index.path,
            stage=index.stage,
            failure=index.failure_path,
            pending=changes.directory,
            locks=(index.catchup_lock, index.database_lock, changes.marker_lock),
        )


def _patterns(root: Path) -> dict[Path, list[re.Pattern[str]]]:
    """Per directory, a pattern for each namespaced name, from the current namespace's.

    The session format part is optional: 0.10.x builds named files without it.
    """
    marker = versioned("", CURRENT_NAMESPACE)
    files = _Files.of(root, CURRENT_NAMESPACE)
    patterns: dict[Path, list[re.Pattern[str]]] = {}
    for path in (files.database, files.stage, files.failure, files.pending, *files.locks):
        prefix, suffix = path.name.split(marker)
        # SQLite keeps -wal, -shm and -journal files beside a database.
        sidecar = r"(?:-wal|-shm|-journal)?" if suffix == ".sqlite3" else ""
        pattern = rf"{re.escape(prefix)}-v(\d+)(?:-sessions-v(\d+))?{re.escape(suffix)}{sidecar}"
        patterns.setdefault(path.parent, []).append(re.compile(pattern))
    return patterns


def gc_obsolete_history_indexes(runtime_root: Path) -> HistoryIndexGcStats:
    """Remove each older namespace that is idle and whose locks are all free."""
    found: set[HistoryNamespace] = set()
    for directory, patterns in _patterns(runtime_root).items():
        try:
            names = os.listdir(directory)
        except OSError:
            continue
        for name in names:
            for pattern in patterns:
                if match := pattern.fullmatch(name):
                    found.add((int(match[1]), int(match[2] or 0)))
    removed: list[HistoryNamespace] = []
    freed = 0
    # A newer namespace belongs to a newer build that may still run after a downgrade.
    for namespace in sorted(found):
        if namespace >= CURRENT_NAMESPACE:
            continue
        try:
            size = _remove_namespace(_Files.of(runtime_root, namespace))
        except OSError as exc:
            logger.warning("Could not remove history index %s: %s", versioned("", namespace), exc)
            continue
        if size is not None:
            removed.append(namespace)
            freed += size
    freed += remove_obsolete_native_search_indexes(runtime_root / "history-index")
    return HistoryIndexGcStats(tuple(removed), freed)


def _remove_namespace(files: _Files) -> int | None:
    """Return bytes freed, or None when a build holds or recently used the namespace."""
    database, stage, pending = files.database, files.stage, files.pending
    wal = Path(f"{database}-wal")
    database_files = (database, wal, Path(f"{database}-shm"), Path(f"{database}-journal"))
    stage_files = (stage, Path(f"{stage}-journal"))

    # Before locking: a lock is created by taking it, and a kept namespace may lack one.
    candidates = [*database_files, *stage_files, files.failure, pending]
    if pending.is_dir():
        candidates.extend(pending.iterdir())
    last_used, size = 0.0, 0
    for path in candidates:
        try:
            stat = path.stat()
        except FileNotFoundError:
            continue
        # Every file counts, not the database alone: on noatime only mtimes move, and
        # a read-only snapshot touches just the -wal and -shm. atime is a bonus.
        last_used = max(last_used, stat.st_mtime, stat.st_atime if path == database else 0)
        size += stat.st_size
    if time.time() - last_used < IDLE_SECONDS:
        return None

    with ExitStack() as stack:
        handles: list[IO[bytes]] = []
        for lock in files.locks:
            handle = stack.enter_context(try_lock_file(lock, reentrant=False))
            if handle is None:
                return None
            handles.append(handle)

        # Removal must survive interruption at any step. The latch goes first: left
        # behind without the database, it would stop the old build from rebuilding.
        files.failure.unlink(missing_ok=True)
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
        for lock, handle in zip(files.locks, handles, strict=True):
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
