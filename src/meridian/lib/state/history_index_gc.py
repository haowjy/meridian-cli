"""Remove history and native search index versions that only older builds use.

Each history index schema and session format owns a namespace (``history_changes.versioned``):
its SQLite file, marker queue, initialization latch and catch-up/database/marker
locks, named by ``HistoryIndex`` and ``HistoryChanges``. Each native search index schema owns
its SQLite file (``native_search_index_path``). An upgrade starts a new version and leaves the
old one behind until no build has used it for a week.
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
from meridian.lib.state.native_search_index import (
    SCHEMA_VERSION as SEARCH_SCHEMA_VERSION,
)
from meridian.lib.state.native_search_index import (
    native_search_index_path,
)

logger = logging.getLogger(__name__)

# An older build still installed beside this one keeps its index while it is used.
# Its connections last one operation, so between operations it holds nothing; after
# a removal its next query rebuilds the index (seconds for history, about a minute for
# search on a large project).
IDLE_SECONDS = 7 * 24 * 60 * 60


@dataclass(frozen=True)
class _Files:
    """An index version's files, named by the classes that create them."""

    database: Path
    stage: Path | None = None
    failure: Path | None = None
    pending: Path | None = None
    # The order the owning build takes them in: catch-up, database, markers.
    locks: tuple[Path, ...] = ()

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

    @classmethod
    def of_search(cls, root: Path, schema_version: int) -> _Files:
        return cls(database=native_search_index_path(root, schema_version=schema_version))


def _patterns(root: Path) -> dict[Path, list[re.Pattern[str]]]:
    """Per directory, a pattern for each namespaced name, from the current namespace's.

    The session format part is optional: 0.10.x builds named files without it.
    """
    marker = versioned("", CURRENT_NAMESPACE)
    files = _Files.of(root, CURRENT_NAMESPACE)
    patterns: dict[Path, list[re.Pattern[str]]] = {}
    for path in (files.database, files.stage, files.failure, files.pending, *files.locks):
        if path is None:
            continue
        prefix, suffix = path.name.split(marker)
        # SQLite keeps -wal, -shm and -journal files beside a database.
        sidecar = r"(?:-wal|-shm|-journal)?" if suffix == ".sqlite3" else ""
        pattern = rf"{re.escape(prefix)}-v(\d+)(?:-sessions-v(\d+))?{re.escape(suffix)}{sidecar}"
        patterns.setdefault(path.parent, []).append(re.compile(pattern))
    return patterns


def _search_patterns(root: Path) -> dict[Path, list[re.Pattern[str]]]:
    current = native_search_index_path(root)
    prefix, suffix = current.name.split(f"-v{SEARCH_SCHEMA_VERSION}")
    pattern = rf"{re.escape(prefix)}-v(\d+){re.escape(suffix)}(?:-wal|-shm|-journal)?"
    return {current.parent: [re.compile(pattern)]}


def _versions_on_disk(patterns: dict[Path, list[re.Pattern[str]]]) -> set[tuple[int, ...]]:
    """Each version a pattern names, its numbered parts in order (an absent one is 0)."""
    found: set[tuple[int, ...]] = set()
    for directory, dir_patterns in patterns.items():
        try:
            names = os.listdir(directory)
        except OSError:
            continue
        for name in names:
            for pattern in dir_patterns:
                if match := pattern.fullmatch(name):
                    found.add(tuple(int(part or 0) for part in match.groups()))
    return found


def gc_obsolete_history_indexes(runtime_root: Path) -> int:
    """Remove each older history or search index version that is idle and unlocked.

    Returns how many versions were removed. A newer version belongs to a newer build that
    may still run after a downgrade, so only older ones are candidates.
    """
    obsolete: list[tuple[str, _Files]] = [
        (
            f"history index {versioned('', (schema, sessions))}",
            _Files.of(runtime_root, (schema, sessions)),
        )
        for schema, sessions in sorted(_versions_on_disk(_patterns(runtime_root)))
        if (schema, sessions) < CURRENT_NAMESPACE
    ]
    obsolete += [
        (f"native search index v{version}", _Files.of_search(runtime_root, version))
        for (version,) in sorted(_versions_on_disk(_search_patterns(runtime_root)))
        if version < SEARCH_SCHEMA_VERSION
    ]
    removed = 0
    for label, files in obsolete:
        try:
            removed += _remove_version(files)
        except OSError as exc:
            logger.warning("Could not remove %s: %s", label, exc)
    return removed


def _remove_version(files: _Files) -> bool:
    """Remove the index version, unless a build holds it or used it within ``IDLE_SECONDS``."""
    database, stage, pending = files.database, files.stage, files.pending
    wal = Path(f"{database}-wal")
    database_files = (database, wal, Path(f"{database}-shm"), Path(f"{database}-journal"))
    stage_files = (stage, Path(f"{stage}-journal")) if stage is not None else ()

    # Before locking: a lock is created by taking it, and a kept namespace may lack one.
    candidates: list[Path] = [*database_files, *stage_files]
    if files.failure is not None:
        candidates.append(files.failure)
    if pending is not None:
        candidates.append(pending)
        if pending.is_dir():
            candidates.extend(pending.iterdir())
    last_used = 0.0
    for path in candidates:
        try:
            stat = path.stat()
        except FileNotFoundError:
            continue
        # Every file counts, not the database alone: on noatime only mtimes move, and
        # a read-only snapshot touches just the -wal and -shm. atime is a bonus.
        last_used = max(last_used, stat.st_mtime, stat.st_atime if path == database else 0)
    if last_used == 0.0 or time.time() - last_used < IDLE_SECONDS:
        return False

    with ExitStack() as stack:
        handles: list[IO[bytes]] = []
        for lock in files.locks:
            handle = stack.enter_context(try_lock_file(lock, reentrant=False))
            if handle is None:
                return False
            handles.append(handle)

        # Removal must survive interruption at any step. The latch goes first: left
        # behind without the database, it would stop the old build from rebuilding.
        if files.failure is not None:
            files.failure.unlink(missing_ok=True)
        for path in stage_files:
            path.unlink(missing_ok=True)
        # A WAL left without its database would be replayed into a database rebuilt
        # at that path, so fold it in first; then any removal order is safe.
        if database.exists() and wal.exists() and wal.stat().st_size and not _checkpoint(database):
            logger.warning("Index %s has an unfoldable WAL; left in place", database)
            return False
        for path in database_files:
            path.unlink(missing_ok=True)
        if pending is not None and pending.exists():
            shutil.rmtree(pending)
        for lock, handle in zip(files.locks, handles, strict=True):
            unlink_validated_lock(lock, handle)
    return True


def _checkpoint(database: Path) -> bool:
    try:
        with closing(sqlite3.connect(database, timeout=0)) as db:
            busy, _, _ = db.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
    except sqlite3.Error:
        return False
    return not busy


__all__ = ["gc_obsolete_history_indexes"]
