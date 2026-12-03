"""Drop runner event streams that an exact native transcript makes redundant.

Approved archive rule: a terminal spawn older than N days whose exact native
source(s) resolve now loses its runner ``history.jsonl`` and checkpoint. Any
doubt skips, and a failure on one spawn is recorded without stopping the pass.
Explicit only; automatic maintenance never calls this.

Multi-attempt runs are safe too: Meridian reads no runner bytes for any
attempt, and each attempt's turns stay in the harness's own native files.
"""

from __future__ import annotations

import re
import stat
from collections.abc import Mapping
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.core.domain import TERMINAL_SPAWN_STATUSES
from meridian.lib.core.types import SpawnId
from meridian.lib.ops.session_target import resolve_run_sources
from meridian.lib.platform.atomic import iter_atomic_temp_paths
from meridian.lib.platform.locking import lock_file
from meridian.lib.state import session_store, spawn_store
from meridian.lib.state.history_index import HistoryIndex, HistoryIndexBusy
from meridian.lib.state.liveness import scope_liveness
from meridian.lib.state.native_identity import NativeSessionUnavailable
from meridian.lib.state.paths import LAUNCH_FILE_NAMES, LaunchPaths, resolve_spawn_dir
from meridian.lib.state.process_scope_projection import read_scope_projection
from meridian.lib.state.session_store import SessionRecord
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import SpawnStateQuarantineReport
from meridian.lib.state.spawn_aggregate import mutate_published_spawn_artifact
from meridian.lib.state.spawn_status import overlay_derived, read_derived
from meridian.lib.state.timestamps import iso_timestamp_to_epoch

PRUNE_AFTER_DAYS = 14
_ATTEMPT_DIR = re.compile(r"attempt-\d+")


class PrunedSpawn(BaseModel):
    model_config = ConfigDict(frozen=True)
    spawn_id: str
    chat_id: str | None
    bytes: int
    files: tuple[str, ...]


class RunnerHistoryPrune(BaseModel):
    model_config = ConfigDict(frozen=True)
    applied: bool
    after_days: int
    pruned: tuple[PrunedSpawn, ...] = ()
    skipped: dict[str, tuple[str, ...]] = {}
    skipped_bytes: dict[str, int] = {}
    quarantined: tuple[SpawnStateQuarantineReport, ...] = ()
    errors: tuple[str, ...] = ()

    def format_text(self) -> str:
        verb = "Pruned" if self.applied else "Would prune"
        mode = "" if self.applied else "dry run; --apply deletes; "
        lines = [
            f"Runner history ({mode}terminal spawns older than {self.after_days} days)",
            f"{verb}: {len(self.pruned)} spawns, "
            f"{_megabytes(sum(row.bytes for row in self.pruned))}",
        ]
        lines.extend(
            f"Skipped {reason}: {len(keys)} spawns, {_megabytes(self.skipped_bytes[reason])}"
            for reason, keys in self.skipped.items()
        )
        lines.extend(
            f"{verb} {row.spawn_id} ({row.chat_id or 'no chat'}): {_megabytes(row.bytes)}"
            for row in self.pruned
        )
        if self.quarantined:
            lines.append(f"Skipped quarantined: {spawn_store.quarantine_hint(self.quarantined)}")
        lines.extend(f"Error: {error}" for error in self.errors)
        return "\n".join(lines)


def _megabytes(size: int) -> str:
    return f"{size / 1_000_000:.1f} MB"


def runner_stream_files(root: Path, spawn_id: str) -> tuple[Path, ...]:
    """Runner-stream files of one spawn, including legacy artifact and attempt copies."""
    files: list[Path] = []
    for base in (resolve_spawn_dir(root, spawn_id), root / "artifacts" / spawn_id):
        if not base.is_dir() or base.is_symlink():
            continue
        attempts = sorted(
            child
            for child in base.iterdir()
            if _ATTEMPT_DIR.fullmatch(child.name) and child.is_dir() and not child.is_symlink()
        )
        for directory in (base, *attempts):
            for name in LAUNCH_FILE_NAMES.retired_runner_stream:
                for path in (directory / name, *iter_atomic_temp_paths(directory, name)):
                    try:
                        regular = stat.S_ISREG(path.lstat().st_mode)
                    except FileNotFoundError:
                        continue
                    if regular:
                        files.append(path)
    return tuple(files)


def _size(paths: tuple[Path, ...]) -> int:
    return sum(path.lstat().st_size for path in paths)


@dataclass(frozen=True)
class _Verdict:
    """Why a spawn keeps its runner stream, or the native sources that replace it."""

    skip: str | None = None
    sources: tuple[Path, ...] = ()


def _native_sources(row: SpawnRecord, sessions: Mapping[str, SessionRecord]) -> _Verdict:
    try:
        return _Verdict(sources=tuple(source.path for source in resolve_run_sources(row, sessions)))
    except NativeSessionUnavailable as exc:
        return _Verdict(skip=exc.reason)
    except Exception:  # The rule is "any doubt skips", not "known doubts skip".
        return _Verdict(skip="error")


def _judge(
    root: Path, row: SpawnRecord, sessions: Mapping[str, SessionRecord], cutoff: float
) -> _Verdict:
    if row.record_mode == "historical":
        return _Verdict(skip="historical")
    if row.status not in TERMINAL_SPAWN_STATUSES:
        return _Verdict(skip="running")
    finished = iso_timestamp_to_epoch(row.terminal.finished_at if row.terminal else None)
    if finished is None:
        return _Verdict(skip="no_terminal_time")
    if finished > cutoff:
        return _Verdict(skip="recent")
    if row.run_boundary is not None and row.run_boundary.status != "verified":
        return _Verdict(skip="exit_unresolved")
    scopes = read_scope_projection(LaunchPaths.for_row(root, row))
    if any(
        scope_liveness(scope)["likely_serving"]
        for scope in scopes.scopes
        if scope.release_id not in scopes.released_ids
    ):
        return _Verdict(skip="live_scope")
    return _native_sources(row, sessions)


def prune_runner_history(
    root: Path,
    *,
    apply: bool = False,
    after_days: int = PRUNE_AFTER_DAYS,
    clock: Clock | None = None,
) -> RunnerHistoryPrune:
    clock = clock if clock is not None else RealClock()
    if not apply:
        return _prune(root, apply=False, after_days=after_days, clock=clock)
    with lock_file(root / "history-archives/archive.lock"):
        result = _prune(root, apply=True, after_days=after_days, clock=clock)
    with suppress(HistoryIndexBusy):
        HistoryIndex(root).catch_up()
    return result


def _prune(root: Path, *, apply: bool, after_days: int, clock: Clock) -> RunnerHistoryPrune:
    cutoff = clock.time() - after_days * 86400
    scan = spawn_store.list_spawns(root)
    rows = sorted(
        overlay_derived(root, scan.records),
        key=lambda row: (len(row.id), row.id),
    )
    sessions = {
        str(record.chat_id): record for record in session_store.list_all_session_records(root)
    }
    pruned: list[PrunedSpawn] = []
    skipped: dict[str, list[str]] = {}
    skipped_bytes: dict[str, int] = {}
    errors: list[str] = []
    for row in rows:
        try:
            files = runner_stream_files(root, row.id)
            if not files:
                continue
            verdict = _judge(root, row, sessions, cutoff)
            if verdict.skip is not None:
                skipped.setdefault(verdict.skip, []).append(row.id)
                skipped_bytes[verdict.skip] = skipped_bytes.get(verdict.skip, 0) + _size(files)
            elif not apply:
                pruned.append(_pruned(root, row, files))
            elif (done := _unlink_if_unchanged(root, row, sessions)) is not None:
                pruned.append(done)
            else:
                errors.append(f"{row.id}: record or native source changed since planning; kept")
        except Exception as exc:  # One spawn's failure never stops the pass.
            errors.append(f"{row.id}: {exc}")
    return RunnerHistoryPrune(
        applied=apply,
        after_days=after_days,
        pruned=tuple(pruned),
        skipped={reason: tuple(keys) for reason, keys in skipped.items()},
        skipped_bytes=skipped_bytes,
        quarantined=scan.quarantines,
        errors=tuple(errors),
    )


def _unlink_if_unchanged(
    root: Path, row: SpawnRecord, sessions: Mapping[str, SessionRecord]
) -> PrunedSpawn | None:
    """Unlink under the spawn aggregate lock once the record and natives still hold.

    Per-file unlinks make reruns converge.
    """
    planned = row.model_dump(exclude={"prompt"})
    result: PrunedSpawn | None = None

    def unlink() -> None:
        nonlocal result
        files = runner_stream_files(root, row.id)
        result = _pruned(root, row, files)
        for path in files:
            path.unlink(missing_ok=True)

    def unchanged(current: SpawnRecord) -> bool:
        derived = read_derived(root, current.id)
        return (
            derived is not None
            and derived.model_dump(exclude={"prompt"}) == planned
            and _native_sources(current, sessions).skip is None
        )

    mutate_published_spawn_artifact(
        root,
        SpawnId(row.id),
        unlink,
        can_mutate=unchanged,
    )
    return result


def _pruned(root: Path, row: SpawnRecord, files: tuple[Path, ...]) -> PrunedSpawn:
    return PrunedSpawn(
        spawn_id=row.id,
        chat_id=row.chat_id,
        bytes=_size(files),
        files=tuple(path.relative_to(root).as_posix() for path in files),
    )


__all__ = ["PRUNE_AFTER_DAYS", "PrunedSpawn", "RunnerHistoryPrune", "prune_runner_history"]
