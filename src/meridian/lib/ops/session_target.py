"""Session-log target resolution helpers.

This module resolves user refs (chat, spawn, harness session id, or explicit file)
into one exact native transcript. Read-only lookups use the history index (falling
back to ``sessions.jsonl`` on index errors); capture preparation remains direct and
file-authoritative. Resolution does not repair or mutate authoritative state.

A sealed retained snapshot (``kind="snapshot"``) is selected only for a restored
historical record or an explicit archive/import ref with no local binding. A live
binding whose native source is missing never falls back to a snapshot.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Literal, NamedTuple

from sqlalchemy import or_, select

from meridian.lib.core.domain import TERMINAL_SPAWN_STATUSES
from meridian.lib.core.refs import RefNotFound
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.harness.session_detection import (
    detect_transcript_file,
    infer_harness_from_untracked_session_ref,
)
from meridian.lib.harness.transcript import reject_runner_history
from meridian.lib.ops.locate import (
    ChatHit,
    Located,
    SpawnHit,
    Untracked,
    locate,
    locate_native,
)
from meridian.lib.ops.run_boundary import spawn_view_label
from meridian.lib.ops.runtime import resolve_runtime_root_for_read
from meridian.lib.ops.spawn.query import read_stored_spawn_row
from meridian.lib.state import session_identity, session_store, spawn_store
from meridian.lib.state.history_index import ALIASES, RECORDS, HistoryIndex, indexed_chat_record
from meridian.lib.state.native_identity import (
    NativeIdentityError,
    NativeKey,
    NativeSessionUnavailable,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.retention_archive import (
    archive_locations,
    read_receipts,
    reclaimed_locally,
    selected_snapshot_receipts,
)
from meridian.lib.state.spawn.model import SpawnRecord


def native_source_label(harness: str) -> str:
    """One label for a native source across log, preview and search."""
    return f"{harness} transcript"


class TranscriptSource(NamedTuple):
    kind: Literal["file", "native_file", "native_db", "snapshot"]
    session_id: str
    harness: str | None
    source_label: str
    path: Path
    # Snapshot binding. With ``manifest_sha256``, ``path`` is a verified ZIP and the
    # reader streams this history's member from it; otherwise a local aggregate file.
    history_id: str | None = None
    manifest_sha256: str | None = None

    @classmethod
    def native(cls, harness: str, session_id: str, path: Path) -> TranscriptSource:
        """The one native source rule: the adapter names the kind of its own file."""
        reader = get_default_harness_registry().get_reader(HarnessId(harness))
        return cls(
            kind=reader.native_transcript_kind(path),
            session_id=session_id,
            harness=harness,
            source_label=native_source_label(harness),
            path=path,
        )

    @classmethod
    def retained(
        cls,
        row: SpawnRecord,
        path: Path,
        manifest_sha256: str | None = None,
    ) -> TranscriptSource:
        """A sealed snapshot, rendered as captured and bound to its history identity."""
        if row.history_id is None:
            raise NativeSessionUnavailable(row.id, "unbound")
        harness = row.harness or "native"
        return cls(
            kind="snapshot",
            session_id=str(row.history_id),
            harness=row.harness,
            source_label=f"retained {harness} snapshot",
            path=path,
            history_id=str(row.history_id),
            manifest_sha256=manifest_sha256,
        )


class SessionLogTarget(NamedTuple):
    source: TranscriptSource
    view_label: str | None = None
    # Where the session's rows are, which may be another project's; None when Meridian has
    # no record of it.
    runtime_root: Path | None = None
    # The record a reference located; None for a record only the history index has.
    located: Located | None = None
    # The spawn a spawn reference named, live or indexed; None for a chat, a native ID or a file.
    spawn: SpawnRecord | None = None


def _found(target: SessionLogTarget, located: Located) -> SessionLogTarget:
    return target._replace(runtime_root=located.runtime_root, located=located)


def _resolve_file_target(file_path: str) -> SessionLogTarget:
    resolved = Path(file_path).expanduser().resolve()
    if not resolved.is_file():
        raise FileNotFoundError(f"Session file '{resolved.as_posix()}' not found")

    reject_runner_history(resolved)
    harness, session_id = detect_transcript_file(resolved)

    return SessionLogTarget(
        TranscriptSource(
            kind="file",
            session_id=session_id,
            harness=harness,
            path=resolved,
            source_label="file",
        ),
        view_label="file",
    )


def _native_target(key: NativeKey, record: session_store.SessionRecord) -> SessionLogTarget:
    reader = get_default_harness_registry().get_reader(HarnessId(key.harness))
    candidate = reader.resolve_native_session_file(
        session_id=key.session_id, native_store=Path(key.native_store)
    )
    if candidate is None or not candidate.is_file():
        raise NativeSessionUnavailable(record.chat_id, "missing")
    return SessionLogTarget(TranscriptSource.native(key.harness, key.session_id, candidate))


def _target_from_record(record: session_store.SessionRecord) -> SessionLogTarget:
    key = record.native_key()
    if key is None:
        raise NativeSessionUnavailable(record.chat_id, "unbound")
    return _native_target(key, record)


def _chat_target(runtime_root: Path, record: session_store.SessionRecord) -> SessionLogTarget:
    if record.record_mode == "historical" and record.spawn_id:
        row = spawn_store.get_spawn(runtime_root, record.spawn_id)
        if row is not None and row.history_id == record.history_id:
            return _restored_target(runtime_root, row, ref=record.chat_id)
    return _target_from_record(record)


def _restored_target(runtime_root: Path, row: SpawnRecord, *, ref: str) -> SessionLogTarget:
    """Read a restored aggregate's own sealed snapshot; restored refs stay inert."""
    if row.record_mode != "historical":
        raise ValueError(f"{row.id} is not a historical record")
    path = LaunchPaths.for_row(runtime_root, row).native_transcript
    if not path.is_file():
        raise FileNotFoundError(f"{ref} is historical and has no retained native snapshot")
    return SessionLogTarget(
        TranscriptSource.retained(row, path), view_label=f"{ref} · historical, read-only"
    )


def _archived_target(
    runtime_root: Path,
    row: SpawnRecord,
    *,
    ref: str,
    project_root: Path | None,
    deadline: float | None,
) -> SessionLogTarget:
    """Stream the catalog-selected ZIP member in place; nothing is extracted.

    *project_root* is the project whose ``history.archive.destination`` applies: the
    record's own, or ``None`` when its directory is unknown or gone."""
    from meridian.lib.config.loader import load_config

    if row.history_id is None:
        raise NativeSessionUnavailable(ref, "unbound")
    receipts = selected_snapshot_receipts(read_receipts(runtime_root), row.history_id)
    configured = load_config(project_root).history.archive.destination if project_root else None
    location = archive_locations(
        receipts,
        destination=Path(configured).expanduser() if configured else None,
        deadline=deadline,
    )[0]
    return SessionLogTarget(
        TranscriptSource.retained(row, location.path, location.receipt.manifest_sha256),
        view_label=f"{ref} · archived snapshot {location.path}",
    )


class _IndexedRecord(NamedTuple):
    row: SpawnRecord
    archived: bool  # no local aggregate: only archive receipts hold this record


def _indexed_spawn(
    runtime_root: Path, ref: str, *, deadline: float | None = None
) -> _IndexedRecord | None:
    """Recover only the record, never a transcript location, from the projection."""
    with HistoryIndex(runtime_root).query(deadline=deadline) as db:
        records = (
            db.execute(
                select(RECORDS.c.record_json, RECORDS.c.archive_id)
                .where(
                    or_(
                        RECORDS.c.history_id == ref,
                        RECORDS.c.history_id.in_(
                            select(ALIASES.c.history_id).where(
                                ALIASES.c.alias == ref,
                                ALIASES.c.kind != "harness",
                            )
                        ),
                    )
                )
                .distinct()
            )
            .tuples()
            .all()
        )
    if len(records) > 1:
        raise ValueError("Ambiguous archive origin alias; use a portable history UUID")
    if not records:
        return None
    record_json, archive_id = records[0]
    return _IndexedRecord(SpawnRecord.model_validate_json(record_json), archive_id is not None)


def _indexed_target(
    runtime_root: Path,
    indexed: _IndexedRecord,
    *,
    ref: str,
    project_root: Path | None,
    deadline: float | None,
) -> SessionLogTarget:
    """Pick one source for an indexed record: archive, restored snapshot, or live binding.

    An archive-only record that this runtime did not reclaim itself names chats from
    another runtime; its local chat ids are not its bindings, so read the archive.
    """
    row = indexed.row
    if indexed.archived and (
        row.record_mode == "historical"
        or row.history_id is None
        or not reclaimed_locally(read_receipts(runtime_root), row.history_id)
    ):
        target = _archived_target(
            runtime_root, row, ref=ref, project_root=project_root, deadline=deadline
        )
    elif row.record_mode == "historical":
        target = _restored_target(runtime_root, row, ref=ref)
    else:
        target = _spawn_target(row=row, record_for=_stored_record(runtime_root))
    return target._replace(spawn=row)


def _spawn_target(
    *, row: SpawnRecord, record_for: Callable[[str], session_store.SessionRecord | None]
) -> SessionLogTarget:
    if row.chat_id is None:
        raise NativeSessionUnavailable(row.id, "unbound")
    chat_id = row.continue_chat_id
    record = record_for(chat_id) if chat_id else None
    if record is None:
        raise NativeSessionUnavailable(row.id, "unbound")
    target = _target_from_record(record)
    return target._replace(view_label=spawn_view_label(row))


def _stored_record(runtime_root: Path) -> Callable[[str], session_store.SessionRecord | None]:
    return lambda chat_id: indexed_chat_record(runtime_root, chat_id)


def resolve_run_sources(
    row: SpawnRecord, sessions: Mapping[str, session_store.SessionRecord]
) -> tuple[TranscriptSource, ...]:
    """Every exact native source holding a run's turns: its log chat and its entry chat."""
    sources = [_spawn_target(row=row, record_for=sessions.get).source]
    if row.entry_chat_id is not None and row.entry_chat_id != row.continue_chat_id:
        entry = sessions.get(row.entry_chat_id)
        if entry is None:
            raise NativeSessionUnavailable(row.id, "unbound")
        sources.append(_target_from_record(entry).source)
    return tuple(sources)


def resolve_capture_source(
    *, project_root: Path, runtime_root: Path, spawn_id: str
) -> SessionLogTarget:
    """The exact native source of a terminal spawn's own bound generation, for capture."""
    row = read_stored_spawn_row(project_root, spawn_id, runtime_root=runtime_root)
    if row is None:
        raise RefNotFound(spawn_id, "spawn")
    if (
        row.record_mode == "historical"
        or row.status not in TERMINAL_SPAWN_STATUSES
        or row.history_id is None
    ):
        raise ValueError("Capture preparation requires an identified terminal record")
    # Use only this aggregate and its exact session generation. A current chat,
    # inferred harness or post-launch file discovery cannot establish binding.
    session = session_identity.session_records_for_spawns(runtime_root, [row]).get(row.id)
    key = session.native_key() if session else None
    if key is None or session is None:
        raise NativeSessionUnavailable(row.id, "unbound")
    return _native_target(key, session)


def _spawn_source(runtime_root: Path, row: SpawnRecord) -> SessionLogTarget:
    if row.record_mode == "historical":
        return _restored_target(runtime_root, row, ref=row.id)._replace(spawn=row)
    return _spawn_target(row=row, record_for=_stored_record(runtime_root))._replace(spawn=row)


def _indexed_or_untracked(
    *, project_root: Path, runtime_root: Path, session_ref: str, deadline: float | None
) -> SessionLogTarget:
    """A native ID, portable history UUID or archive alias with no local binding."""
    indexed = _indexed_spawn(runtime_root, session_ref, deadline=deadline)
    if indexed is not None:
        return _indexed_target(
            runtime_root, indexed, ref=session_ref, project_root=project_root, deadline=deadline
        )._replace(runtime_root=runtime_root)
    return _untracked_target(project_root=project_root, session_ref=session_ref)


def _untracked_target(*, project_root: Path, session_ref: str) -> SessionLogTarget:
    inferred = infer_harness_from_untracked_session_ref(project_root, session_ref)
    if inferred is None:
        raise NativeSessionUnavailable(session_ref, "unbound")
    adapter = get_default_harness_registry().get_subprocess_harness(inferred)
    candidate = adapter.resolve_session_file(
        project_root=project_root, session_id=session_ref, config_root_hint=None
    )
    if candidate is None or not candidate.is_file():
        raise FileNotFoundError(f"Session file for '{session_ref}' (harness={inferred}) not found")
    return SessionLogTarget(
        TranscriptSource.native(str(inferred), session_ref, candidate), view_label="untracked"
    )


def resolve_transcript_source(
    ref: str,
    *,
    file_path: str | None = None,
    project_root: Path,
    runtime_root: Path | None,
    deadline: float | None = None,
) -> SessionLogTarget:
    """Resolve a reference to the one native transcript to read.

    Reading keeps fallbacks that resuming refuses: the history index finds reclaimed
    spawns and archive-origin aliases, a portable history UUID names a record, and a
    restored historical record renders read-only. Last, a native ID Meridian never
    recorded is read untracked.
    """

    root = runtime_root or resolve_runtime_root_for_read(project_root)
    if file_path is not None and file_path.strip():
        target = _resolve_file_target(file_path)
        # A file Meridian recorded still carries its record.
        try:
            located = locate_native(
                project_root,
                target.source.session_id,
                runtime_root=root,
                harness=target.source.harness,
            )
        except NativeIdentityError:
            return target
        return target if isinstance(located, Untracked) else _found(target, located)

    normalized_ref = ref.strip()
    if not normalized_ref:
        raise ValueError("Session reference is required unless --file is provided")

    try:
        located = locate(project_root, normalized_ref, runtime_root=root)
    except RefNotFound as miss:
        # A claimed ID's row may have been reclaimed from the root its claim names.
        history_root = miss.claimed_root or root
        if miss.kind != "spawn" or history_root is None:
            raise
        indexed = _indexed_spawn(history_root, normalized_ref, deadline=deadline)
        if indexed is None:
            raise
        # Another project's record follows that project's config, never this one's.
        owner = project_root
        if miss.claimed_root is not None:
            launched = indexed.row.control_root
            owner = Path(launched) if launched and Path(launched).is_dir() else None
        return _indexed_target(
            history_root, indexed, ref=normalized_ref, project_root=owner, deadline=deadline
        )._replace(runtime_root=history_root)

    if isinstance(located, SpawnHit):
        return _found(_spawn_source(located.runtime_root, located.spawn), located)
    record: ChatHit | None = None
    if isinstance(located, ChatHit):
        if located.ref.kind == "chat":
            return _found(_chat_target(located.runtime_root, located.chat), located)
        chat = located.chat
        key = chat.native_key()
        # A legacy binding with no native store can't name its file: read it as untracked.
        if key is not None:
            target = _native_target(key, chat)
            return _found(target, located)._replace(
                view_label=(
                    "also bound to " + ", ".join(located.also_bound) if located.also_bound else None
                )
            )
        record = located
        located = Untracked(located.ref.value)
    if root is None:
        target = _untracked_target(project_root=project_root, session_ref=located.native_id)
    else:
        target = _indexed_or_untracked(
            project_root=project_root,
            runtime_root=root,
            session_ref=located.native_id,
            deadline=deadline,
        )
    return target if record is None else _found(target, record)


__all__ = [
    "SessionLogTarget",
    "TranscriptSource",
    "native_source_label",
    "resolve_capture_source",
    "resolve_run_sources",
    "resolve_transcript_source",
]
