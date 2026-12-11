"""Session-log target resolution helpers.

This module resolves user refs (chat, spawn, harness session id, or explicit file)
into one exact native transcript. Read-only lookups use the history index (falling
back to ``sessions.jsonl`` on index errors). Resolution does not repair or mutate
authoritative state.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Literal, NamedTuple

from sqlalchemy import or_, select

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
from meridian.lib.state import session_store
from meridian.lib.state.history_index import ALIASES, RECORDS, HistoryIndex, indexed_chat_record
from meridian.lib.state.native_identity import (
    NativeIdentityError,
    NativeKey,
    NativeSessionUnavailable,
)
from meridian.lib.state.spawn.model import SpawnRecord


def native_source_label(harness: str) -> str:
    """One label for a native source across log, preview and search."""
    return f"{harness} transcript"


class TranscriptSource(NamedTuple):
    kind: Literal["file", "native_file", "native_db"]
    session_id: str
    harness: str | None
    source_label: str
    path: Path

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


def _indexed_spawn(
    runtime_root: Path, ref: str, *, deadline: float | None = None
) -> SpawnRecord | None:
    """Recover only the record, never a transcript location, from the projection."""
    with HistoryIndex(runtime_root).query(deadline=deadline) as db:
        records = (
            db.execute(
                select(RECORDS.c.record_json)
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
            .scalars()
            .all()
        )
    if len(records) > 1:
        raise ValueError("Ambiguous history alias; use a portable history UUID")
    if not records:
        return None
    return SpawnRecord.model_validate_json(records[0])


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


def _spawn_source(runtime_root: Path, row: SpawnRecord) -> SessionLogTarget:
    return _spawn_target(row=row, record_for=_stored_record(runtime_root))._replace(spawn=row)


def _indexed_or_untracked(
    *, project_root: Path, runtime_root: Path, session_ref: str, deadline: float | None
) -> SessionLogTarget:
    """A native ID or portable history UUID with no direct local match."""
    indexed = _indexed_spawn(runtime_root, session_ref, deadline=deadline)
    if indexed is not None:
        return _spawn_source(runtime_root, indexed)._replace(runtime_root=runtime_root)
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
        history_root = miss.claimed_root or root
        if miss.kind != "spawn" or history_root is None:
            raise
        indexed = _indexed_spawn(history_root, normalized_ref, deadline=deadline)
        if indexed is None:
            raise
        return _spawn_source(history_root, indexed)._replace(runtime_root=history_root)

    if isinstance(located, SpawnHit):
        return _found(_spawn_source(located.runtime_root, located.spawn), located)
    record: ChatHit | None = None
    if isinstance(located, ChatHit):
        if located.ref.kind == "chat":
            return _found(_target_from_record(located.chat), located)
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
    "resolve_run_sources",
    "resolve_transcript_source",
]
