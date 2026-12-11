import json
import os
import re
import uuid
from collections.abc import Callable, Collection, Generator, Iterable, Iterator, Mapping
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import IO, Annotated, Literal, NamedTuple

import psutil
from pydantic import BaseModel, BeforeValidator, ConfigDict, ValidationError

from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.refs import is_chat_id
from meridian.lib.core.types import (
    ChatId,
    HarnessSessionId,
)
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.locking import (
    FileLockTimeout,
    acquire_file_lock,
    lock_file,
    release_file_lock,
    try_lock_file,
    unlink_validated_lock,
)
from meridian.lib.platform.mux import MuxTerminal
from meridian.lib.state.event_store import read_events, utc_now_iso
from meridian.lib.state.history_changes import HistoryChanges, HistorySource
from meridian.lib.state.json_doc import read_model, write_model
from meridian.lib.state.jsonl import append_durable_jsonl_lines
from meridian.lib.state.liveness import is_process_alive_with_birth
from meridian.lib.state.machine_ids import allocate
from meridian.lib.state.native_binding import BindOutcome, Conflict, bind, report_conflict
from meridian.lib.state.native_identity import (
    BindSource,
    NativeEntryMismatch,
    NativeHarnessAmbiguous,
    NativeKeyFields,
    NativeSessionUnavailable,
)
from meridian.lib.state.paths import RuntimePaths, normalize_path_for_write
from meridian.lib.state.policy_store import read_policy, resolve_policy, write_policy
from meridian.lib.state.session_fold import (
    ConversationModelSelection as ConversationModelSelection,
)
from meridian.lib.state.session_fold import (
    SessionEvent as SessionEvent,
)
from meridian.lib.state.session_fold import (
    SessionModelObservationEvent as SessionModelObservationEvent,
)
from meridian.lib.state.session_fold import (
    SessionModelSelectionEvent as SessionModelSelectionEvent,
)
from meridian.lib.state.session_fold import (
    SessionRecord as SessionRecord,
)
from meridian.lib.state.session_fold import (
    SessionRelocateEvent as SessionRelocateEvent,
)
from meridian.lib.state.session_fold import (
    SessionSettings,
    UnsupportedSessionRecords,
    fold_session_generations,
    generation_matches,
    parse_event,
    session_instance_for_event,
    supported_session_event_version,
    validate_startup_identity,
    with_key,
)
from meridian.lib.state.session_fold import (
    SessionStartEvent as SessionStartEvent,
)
from meridian.lib.state.session_fold import (
    SessionStopEvent as SessionStopEvent,
)
from meridian.lib.state.session_fold import (
    SessionUpdateEvent as SessionUpdateEvent,
)
from meridian.lib.state.session_fold import (
    project_session_event as project_session_event,
)
from meridian.lib.utils.json_shapes import (
    float_or_none,
    int_or_none,
    json_object,
    string_or_empty,
)

# A ``"chat_id"`` key, any JSON whitespace, then one complete JSON string token
# (escapes included). Matches end at that token's closing quote, so no match can
# swallow a later key.
_SESSION_CHAT_ID_FIELD = re.compile(rb'"chat_id"\s*:\s*"((?:[^"\\]|\\.)*)"')
# Only ``\u00XX`` escapes can spell a letter of ``chat_id`` (c h a t _ i d).
_ESCAPED_CHAT_ID_KEY_LETTER = re.compile(rb"\\u00(?:6[13489]|74|5[fF])")
_SESSION_NATIVE_ID_FIELD = re.compile(rb'"harness_session_id"\s*:\s*"((?:[^"\\]|\\.)*)"')
# Only ``\u00XX`` escapes can spell a letter of ``harness_session_id`` (h a r n e s _ i o d).
_ESCAPED_NATIVE_ID_KEY_LETTER = re.compile(rb"\\u00(?:5[fF]|6[14589eEfF]|7[23])")
_CHAT_LOCK_WAIT_SECONDS = 2.0


def _safe_ascii_needle(value: str) -> bytes | None:
    """Raw bytes for ``value`` when only ``\\u00XX`` can JSON-escape any of its characters."""
    if not value:
        return None
    for ch in value:
        code = ord(ch)
        if code <= 0x20 or code >= 0x7F or ch in {'"', "\\", "/"}:
            return None
    return value.encode("ascii")


def _field_prefilter(
    key_bytes: bytes,
    field_re: re.Pattern[bytes],
    escaped_key_re: re.Pattern[bytes],
    values: Collection[str],
) -> Callable[[bytes], bool]:
    """Byte prefilter for selected JSONL replay. It may only nominate, never decide.

    A false positive costs one ``json.loads``; a false negative silently drops
    history, so this must return True for every row the decoded check would
    select. It covers a ``historical_import`` row's nested ``record``,
    whitespace padding, escaped or raw non-ASCII values, key spacing, and
    duplicate keys (the decoder keeps the last). Rows with NUL bytes (UTF-16/32)
    or ``\\u00``-escaped key letters are nominated unread. Otherwise, when every
    target value is safe non-escape ASCII and the row contains no ``\\u00``, no
    decoded token can match unless one of those literal byte needles and the
    literal key appear in the raw row.
    """
    targets = frozenset(values)
    if not targets:
        return lambda _raw: False
    needles: tuple[bytes, ...] | None = None
    if len(targets) <= 8:
        encoded = [_safe_ascii_needle(item) for item in targets]
        if all(item is not None for item in encoded):
            needles = tuple(item for item in encoded if item is not None)
    single_needle = needles[0] if needles is not None and len(needles) == 1 else None

    def matches(raw: bytes) -> bool:
        if b"\x00" in raw:
            return True
        if b"\\u00" in raw:
            if escaped_key_re.search(raw) is not None:
                return True
        elif single_needle is not None:
            if single_needle not in raw:
                return False
        elif needles is not None and not any(needle in raw for needle in needles):
            return False
        if key_bytes not in raw:
            return False
        for match in field_re.finditer(raw):
            token = match.group(1)
            try:
                value: str = json.loads(b'"' + token + b'"') if b"\\" in token else token.decode()
            except ValueError:  # Includes UnicodeDecodeError; let the decoder judge it.
                return True
            if value.strip() in targets:
                return True
        return False

    return matches


def _chat_row_filter(chat_ids: Collection[str]) -> Callable[[bytes], bool]:
    return _field_prefilter(
        b'"chat_id"', _SESSION_CHAT_ID_FIELD, _ESCAPED_CHAT_ID_KEY_LETTER, chat_ids
    )


def _row_record(row: Mapping[str, object]) -> Mapping[str, object]:
    return (
        (json_object(row.get("record")) or {}) if row.get("event") == "historical_import" else row
    )


def native_ids(row: Mapping[str, object]) -> frozenset[str]:
    """The native key named by a raw row."""
    record = _row_record(row)
    values = [record.get("harness_session_id")]
    return frozenset(value.strip() for value in values if isinstance(value, str) and value.strip())


def _native_row_filter(native_id: str) -> Callable[[bytes], bool]:
    return _field_prefilter(
        b'"harness_session_id"',
        _SESSION_NATIVE_ID_FIELD,
        _ESCAPED_NATIVE_ID_KEY_LETTER,
        (native_id,),
    )


class ChatRows(dict[str, list[SessionEvent]]):
    """Preserve global log order: grouping by chat loses interleaving."""

    def __init__(self, ordered: list[SessionEvent]) -> None:
        super().__init__()
        self.ordered = ordered
        for row in ordered:
            self.setdefault(row.chat_id, []).append(row)


def chats_rows(
    root: Path,
    chats: Collection[str] | None,
    *,
    require_supported: bool = False,
) -> ChatRows:
    """Read a selected set in one pass; None explicitly requests the full snapshot."""
    return ChatRows(
        read_session_events(root, chats, require_supported=require_supported)
        if chats is None or chats
        else []
    )


def chat_rows(root: Path, chat: str, *, require_supported: bool = False) -> list[SessionEvent]:
    return chats_rows(root, {chat}, require_supported=require_supported).get(chat, [])


def chat_record(
    root: Path,
    chat: str | None,
    *,
    require_supported: bool = False,
) -> SessionRecord | None:
    if chat is None:
        return None
    records: dict[str, SessionRecord] = {}
    for event in chat_rows(root, chat, require_supported=require_supported):
        project_session_event(records, event)
    return records.get(chat)


def chat_generations(root: Path, chat: str) -> tuple[SessionRecord, ...]:
    return fold_session_generations(chat_rows(root, chat))


def native_chats(
    root: Path,
    native_id: str,
    *,
    require_supported: bool = False,
) -> tuple[str, ...]:
    """Nominate chats naming a native key; callers verify their own exact facts."""

    path = RuntimePaths.from_root_dir(root).sessions_jsonl
    unsupported = UnsupportedSessionRecords()

    def select(row: dict[str, object]) -> str | None:
        if native_id not in native_ids(row):
            return None
        if not supported_session_event_version(row, unsupported):
            return None
        record = _row_record(row)
        chat = record.get("chat_id")
        return chat.strip() if isinstance(chat, str) and chat.strip() else None

    chats = tuple(
        sorted(
            set(
                read_events(
                    path,
                    select,
                    raw_filter=_native_row_filter(native_id),
                )
            ),
            key=_session_sort_key,
        )
    )
    if require_supported:
        unsupported.require_supported(path)
    else:
        unsupported.warn(path)
    return chats


def native_observations(
    root: Path,
    native_id: str,
    *,
    require_supported: bool = False,
) -> list[SessionModelObservationEvent]:
    path = RuntimePaths.from_root_dir(root).sessions_jsonl
    unsupported = UnsupportedSessionRecords()

    def select(row: dict[str, object]) -> SessionModelObservationEvent | None:
        if native_id not in native_ids(row):
            return None
        if not supported_session_event_version(row, unsupported):
            return None
        return parse_model_observation(row)

    observations = read_events(
        path,
        select,
        raw_filter=_native_row_filter(native_id),
    )
    if require_supported:
        unsupported.require_supported(path)
    else:
        unsupported.warn(path)
    return observations


@contextmanager
def session_writes(root: Path, *, timeout: float | None = None) -> Generator[None]:
    # Exclusive gate holders also take sessions second; reversing the order deadlocks.
    with (
        lock_file(HistoryChanges(root).mutation_lock, mode="shared", timeout=timeout),
        lock_file(RuntimePaths.from_root_dir(root).sessions_flock, timeout=timeout),
    ):
        yield


def append_chat_rows(root: Path, batches: Mapping[str, Iterable[SessionEvent]]) -> None:
    # Iterators may validate and deduplicate under this lock.
    paths = RuntimePaths.from_root_dir(root)
    with session_writes(root):
        rows: list[BaseModel] = []
        for chat, batch in batches.items():
            for row in batch:
                if row.chat_id != chat:
                    raise ValueError("Session append names a different chat")
                rows.append(row)
        _append_session_rows(paths.sessions_jsonl, rows)


def append_native_rows(
    root: Path,
    native_id: str,
    rows: Iterable[SessionModelObservationEvent],
    *,
    lock_timeout: float | None = None,
) -> None:
    paths = RuntimePaths.from_root_dir(root)
    with session_writes(root, timeout=lock_timeout):
        batch = list(rows)
        if any(row.harness_session_id != native_id for row in batch):
            raise ValueError("Observation append names a different native session")
        _append_session_rows(paths.sessions_jsonl, batch)


def _native_scope(
    root: Path,
    native_id: str | None,
    *,
    source_chat_id: str | None = None,
    require_supported: bool = False,
) -> list[SessionEvent]:
    chats: set[str] = (
        set(native_chats(root, native_id, require_supported=require_supported))
        if native_id
        else set()
    )
    if source_chat_id is not None:
        chats.add(source_chat_id)
    return chats_rows(root, chats, require_supported=require_supported).ordered


class StartedSession(NamedTuple):
    chat_id: str
    generation: str
    record: SessionRecord


def _append_session_rows(data_path: Path, rows: Iterable[BaseModel]) -> None:
    lines: list[str] = []
    for event in rows:
        payload = event.model_dump(
            mode="json",
            exclude_none=isinstance(
                event, (SessionUpdateEvent, SessionStopEvent, SessionRelocateEvent)
            ),
        )
        if payload.get("launch_policy_snapshot") is None:
            payload.pop("launch_policy_snapshot", None)
        if payload.get("launch_policy_hash") is None:
            payload.pop("launch_policy_hash", None)
        unsupported = UnsupportedSessionRecords()
        if not supported_session_event_version(payload, unsupported):
            unsupported.require_supported(data_path)
        lines.append(json.dumps(payload, separators=(",", ":"), sort_keys=True) + "\n")
    if not lines:
        return
    HistoryChanges(data_path.parent).mark(HistorySource(kind="sessions"))
    # Inherited policy can include configured environment values and prompts.
    if not data_path.exists():
        atomic_write_text(data_path, "", permissions=PRIVATE_FILE_MODE)
    data_path.chmod(0o600)
    append_durable_jsonl_lines(data_path, lines)


class _SessionLockHandles(NamedTuple):
    session: IO[bytes]
    project_lifetime: IO[bytes]
    session_instance_id: str


_SESSION_LOCK_HANDLES: dict[tuple[Path, str], _SessionLockHandles] = {}


type MaterializedCleanupScope = str


class StaleSessionCleanup(NamedTuple):
    cleaned_ids: tuple[str, ...]
    materialized_scopes: tuple[MaterializedCleanupScope, ...]


def parse_model_observation(payload: Mapping[str, object]) -> SessionModelObservationEvent | None:
    if payload.get("event") != "model_observation":
        return None
    try:
        return SessionModelObservationEvent.model_validate(payload)
    except ValidationError:
        return None


def _session_lease_path(paths: RuntimePaths, chat_id: str) -> Path:
    return paths.sessions_dir / f"{chat_id}.lease.json"


class SessionLease(BaseModel):
    """Best-effort ownership metadata for one active chat lock."""

    model_config = ConfigDict(frozen=True, strict=True, extra="ignore")

    chat_id: Annotated[str, BeforeValidator(string_or_empty)] = ""
    owner_created_at_epoch: Annotated[float | None, BeforeValidator(float_or_none)] = None
    owner_pid: Annotated[int | None, BeforeValidator(int_or_none)] = None
    session_instance_id: Annotated[str, BeforeValidator(string_or_empty)] = ""


def _read_session_lease_data(
    paths: RuntimePaths,
    chat_id: str,
) -> SessionLease | None:
    return read_model(_session_lease_path(paths, chat_id), SessionLease)


def _read_session_lease(paths: RuntimePaths, chat_id: str) -> tuple[bool, str]:
    lease = _read_session_lease_data(paths, chat_id)
    return (lease is not None, lease.session_instance_id if lease is not None else "")


def _write_session_lease(paths: RuntimePaths, chat_id: str, session_instance_id: str) -> None:
    try:
        owner_created_at_epoch: float | None = psutil.Process(os.getpid()).create_time()
    except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
        owner_created_at_epoch = None
    write_model(
        _session_lease_path(paths, chat_id),
        SessionLease(
            chat_id=chat_id,
            owner_pid=os.getpid(),
            owner_created_at_epoch=owner_created_at_epoch,
            session_instance_id=session_instance_id,
        ),
    )


def resolve_session_instance_id(
    paths: RuntimePaths,
    runtime_root: Path,
    chat_id: str,
    record: SessionRecord | None = None,
) -> str:
    held = _SESSION_LOCK_HANDLES.get(_session_lock_key(runtime_root, chat_id))
    held_generation = held.session_instance_id if held is not None else None
    lease_generation = ""
    if held_generation is None:
        _, lease_generation = _read_session_lease(paths, chat_id)
        if not lease_generation.strip() and record is None:
            record = chat_record(runtime_root, chat_id)
    return session_instance_for_event(held_generation, lease_generation, record)


def reserve_chat_id(runtime_root: Path) -> str:
    return allocate("c", runtime_root)


def read_session_events(
    runtime_root: Path,
    chat_ids: Collection[str] | None = None,
    *,
    require_supported: bool = False,
) -> list[SessionEvent]:
    # Selecting before folding prevents a corrupt unrelated chat from blocking this read.
    paths = RuntimePaths.from_root_dir(runtime_root)
    unsupported = UnsupportedSessionRecords()

    def selected_event(payload: Mapping[str, object]) -> SessionEvent | None:
        # This check decides selection; _chat_row_filter must nominate
        # every row it accepts, so change both together.
        if chat_ids is not None:
            raw_id = _row_record(payload).get("chat_id")
            if not isinstance(raw_id, str) or raw_id.strip() not in chat_ids:
                return None
        return parse_event(payload, unsupported)

    events = read_events(
        paths.sessions_jsonl,
        selected_event,
        raw_filter=None if chat_ids is None else _chat_row_filter(chat_ids),
    )
    if require_supported:
        unsupported.require_supported(paths.sessions_jsonl)
    else:
        unsupported.warn(paths.sessions_jsonl)
    return events


def _records_by_session(
    runtime_root: Path, *, chat_ids: Collection[str] | None = None
) -> dict[str, SessionRecord]:
    records: dict[str, SessionRecord] = {}
    for event in read_session_events(runtime_root, chat_ids):
        project_session_event(records, event)
    return records


def _session_sort_key(chat_id: str) -> tuple[int, str]:
    if is_chat_id(chat_id):
        return (int(chat_id[1:]), chat_id)
    return (10**9, chat_id)


def _session_lock_key(runtime_root: Path, chat_id: str) -> tuple[Path, str]:
    return (runtime_root.resolve(), chat_id)


def _release_session_lock(runtime_root: Path, chat_id: str) -> None:
    lock_data = _SESSION_LOCK_HANDLES.pop(_session_lock_key(runtime_root, chat_id), None)
    if lock_data is None:
        return
    release_file_lock(lock_data.session)
    release_file_lock(lock_data.project_lifetime)


def _discard_expected_session_lock(
    runtime_root: Path,
    chat_id: str,
    expected_generation: str,
) -> None:
    """Discard only the registry entry for the session generation being cleaned."""

    key = _session_lock_key(runtime_root, chat_id)
    expected = _SESSION_LOCK_HANDLES.get(key)
    if expected is None or not generation_matches(
        expected.session_instance_id, expected_generation
    ):
        return
    if _SESSION_LOCK_HANDLES.get(key) is expected:
        del _SESSION_LOCK_HANDLES[key]


class ChatBusyError(ValueError):
    """A live run holds the chat."""


def _acquire_chat_lock(paths: RuntimePaths, chat_id: str) -> IO[bytes]:
    lock_path = paths.sessions_dir / f"{chat_id}.lock"
    try:
        # A live run keeps its entry chat's lock until it exits, so never wait on it;
        # the short wait covers stale-lock repair's brief hold and an owner mid-exit.
        return acquire_file_lock(lock_path, timeout=_CHAT_LOCK_WAIT_SECONDS)
    except FileLockTimeout:
        lease = _read_session_lease_data(paths, chat_id)
        holder = (
            f" by pid {lease.owner_pid}"
            if lease
            and lease.owner_pid
            and is_process_alive_with_birth(lease.owner_pid, lease.owner_created_at_epoch)
            else ""
        )
        raise ChatBusyError(
            f"Chat {chat_id} is held{holder}; continue after it exits, or --fork {chat_id}"
        ) from None


@contextmanager
def chat_lock(runtime_root: Path, chat_id: str) -> Generator[None]:
    """Hold the chat's lock, or raise ``ChatBusyError`` when a live run keeps it."""

    handle = _acquire_chat_lock(RuntimePaths.from_root_dir(runtime_root), chat_id)
    try:
        yield
    finally:
        release_file_lock(handle)


def start_session(
    runtime_root: Path,
    harness: str,
    harness_session_id: str,
    model: str,
    chat_id: str | None = None,
    params: tuple[str, ...] = (),
    agent: str = "",
    agent_path: str = "",
    skills: tuple[str, ...] = (),
    skill_paths: tuple[str, ...] = (),
    forked_from_chat_id: str | None = None,
    forked_from_history_id: uuid.UUID | None = None,
    context_from_chat_id: str | None = None,
    context_from_history_id: uuid.UUID | None = None,
    mux_terminal: MuxTerminal | None = None,
    control_root: str | None = None,
    task_cwd: str | None = None,
    execution_cwd: str | None = None,
    native_store: str | None = None,
    claude_config_dir: str | None = None,
    kind: Literal["primary", "spawn"] = "spawn",
    spawn_id: str | None = None,
    model_selection_protocol: Literal[1] | None = None,
) -> StartedSession:
    """Append a session start event and acquire a lifetime session lock."""

    paths = RuntimePaths.from_root_dir(runtime_root)
    resolved_chat_id = chat_id.strip() if chat_id is not None else ""
    if resolved_chat_id and not is_chat_id(resolved_chat_id):
        raise ValueError(f"Chat ID '{resolved_chat_id}' is not of the form c<digits>")
    project_lifetime_handle = acquire_file_lock(
        paths.project_lifetime_flock,
        mode="shared",
        read_only_existing=True,
    )
    handle: IO[bytes] | None = None
    session_instance_id = uuid.uuid4().hex
    try:
        started_at = utc_now_iso()
        fresh_chat_id = not resolved_chat_id
        if fresh_chat_id:
            resolved_chat_id = reserve_chat_id(runtime_root)
        handle = _acquire_chat_lock(paths, resolved_chat_id)
        event = SessionStartEvent(
            chat_id=ChatId(resolved_chat_id),
            kind=kind,
            harness=harness,
            harness_session_id=HarnessSessionId(harness_session_id),
            control_root=normalize_path_for_write(control_root),
            task_cwd=normalize_path_for_write(task_cwd),
            execution_cwd=normalize_path_for_write(execution_cwd),
            claude_config_dir=claude_config_dir,
            native_store=native_store,
            model=model,
            agent=agent,
            agent_path=agent_path,
            skills=skills,
            skill_paths=skill_paths,
            params=params,
            session_instance_id=session_instance_id,
            started_at=started_at,
            forked_from_chat_id=(
                ChatId(forked_from_chat_id) if forked_from_chat_id is not None else None
            ),
            spawn_id=spawn_id,
            forked_from_history_id=forked_from_history_id,
            context_from_chat_id=ChatId(context_from_chat_id) if context_from_chat_id else None,
            context_from_history_id=context_from_history_id,
            mux_terminal=mux_terminal,
            model_selection_protocol=model_selection_protocol,
        )
        with session_writes(runtime_root):
            # A freshly reserved machine-unique chat ID has no prior rows in sessions.jsonl.
            existing = (
                None
                if fresh_chat_id
                else chat_record(runtime_root, resolved_chat_id, require_supported=True)
            )
            if existing is not None:
                from meridian.lib.state.session_identity import live_observer_for_chat

                observer = live_observer_for_chat(
                    runtime_root,
                    resolved_chat_id,
                    excluding_spawn_id=spawn_id,
                )
                if observer is not None:
                    raise ChatBusyError(f"Chat {resolved_chat_id} is in use by live run {observer}")
                outcome = bind(existing.key_fields(), event.key_fields())
                if isinstance(outcome, Conflict):
                    report_conflict(event.chat_id, outcome, "start")
                    raise NativeEntryMismatch(outcome.kept, outcome.attempted)
                event = with_key(event, outcome.key)
            # Chat-only callers select the current generation. Resolved references
            # carry their exact portable ancestor and must never be re-resolved.
            if forked_from_chat_id and forked_from_history_id is None:
                source = chat_record(runtime_root, forked_from_chat_id, require_supported=True)
                event = event.model_copy(
                    update={"forked_from_history_id": source.history_id if source else None}
                )
            if spawn_id is not None:
                from meridian.lib.state.spawn.model import SpawnRecord
                from meridian.lib.state.spawn.repository import Applied, write_state_locked

                def bind_spawn(current: SpawnRecord) -> SpawnRecord:
                    return current.model_copy(
                        update={
                            "chat_id": event.chat_id,
                            "session_instance_id": event.session_instance_id,
                            "forked_from_history_id": event.forked_from_history_id
                            or current.forked_from_history_id,
                        }
                    )

                binding = write_state_locked(
                    paths.spawns_dir, spawn_id, bind_spawn, allow_terminal_overwrite=True
                )
                if isinstance(binding, Applied):
                    event = event.model_copy(
                        update={
                            "history_id": binding.after.history_id,
                            "forked_from_history_id": binding.after.forked_from_history_id,
                        }
                    )
            append_chat_rows(runtime_root, {resolved_chat_id: [event]})
            projected = {resolved_chat_id: existing} if existing is not None else {}
            project_session_event(projected, event)
            record = projected[resolved_chat_id]
            _write_session_lease(paths, resolved_chat_id, session_instance_id)
    except Exception:
        if handle is not None:
            release_file_lock(handle)
        release_file_lock(project_lifetime_handle)
        raise

    assert handle is not None
    _SESSION_LOCK_HANDLES[_session_lock_key(runtime_root, resolved_chat_id)] = _SessionLockHandles(
        session=handle,
        project_lifetime=project_lifetime_handle,
        session_instance_id=session_instance_id,
    )
    return StartedSession(resolved_chat_id, session_instance_id, record)


def stop_session(runtime_root: Path, chat_id: str) -> None:
    """Append a session stop event and release the lifetime session lock."""

    paths = RuntimePaths.from_root_dir(runtime_root)
    session_instance_id = resolve_session_instance_id(paths, runtime_root, chat_id)
    event = SessionStopEvent(
        chat_id=ChatId(chat_id),
        session_instance_id=session_instance_id,
        stopped_at=utc_now_iso(),
    )
    with session_writes(runtime_root):
        append_chat_rows(runtime_root, {chat_id: [event]})
        _session_lease_path(paths, chat_id).unlink(missing_ok=True)
    _release_session_lock(runtime_root, chat_id)


def update_session_harness_id(
    runtime_root: Path,
    chat_id: str,
    attempted: NativeKeyFields,
    *,
    source: BindSource,
    session_instance_id: str | None = None,
    startup_attempt_id: str | None = None,
) -> BindOutcome:
    """Atomically bind the first native key; conflicts never append a rebind."""
    from meridian.lib.state.session_binding import bind_native_key

    return bind_native_key(
        runtime_root,
        chat_id,
        attempted,
        source=source,
        session_instance_id=session_instance_id,
        startup_attempt_id=startup_attempt_id,
    )


def set_work_attachments(runtime_root: Path, changes: Mapping[str, str | None]) -> frozenset[str]:

    paths = RuntimePaths.from_root_dir(runtime_root)
    with session_writes(runtime_root):
        records = _records_by_session(runtime_root, chat_ids=set(changes))
        attached: set[str] = set()
        batch: dict[str, list[SessionEvent]] = {}
        for chat_id, work_id in changes.items():
            record = records.get(chat_id)
            if record is None:
                continue
            attached.add(chat_id)
            wanted = (work_id or "").strip()
            if (record.active_work_id or "") == wanted:
                continue
            batch[chat_id] = [
                SessionUpdateEvent(
                    chat_id=ChatId(chat_id),
                    harness_session_id=None,
                    session_instance_id=resolve_session_instance_id(
                        paths, runtime_root, chat_id, record
                    ),
                    active_work_id=wanted,
                )
            ]
        if batch:
            append_chat_rows(runtime_root, batch)
        return frozenset(attached)


def update_session_spawn_id(runtime_root: Path, chat_id: str, spawn_id: str) -> None:

    paths = RuntimePaths.from_root_dir(runtime_root)
    from meridian.lib.state.spawn.repository import read_state

    spawn = read_state(paths.spawns_dir, spawn_id.strip(), include_prompt=False)
    event = SessionUpdateEvent(
        chat_id=ChatId(chat_id),
        harness_session_id=None,
        session_instance_id=resolve_session_instance_id(paths, runtime_root, chat_id),
        spawn_id=spawn_id.strip(),
        history_id=spawn.history_id if spawn is not None else None,
    )
    append_chat_rows(runtime_root, {chat_id: [event]})


def update_session_launch_policy(
    runtime_root: Path,
    chat_id: str,
    session_instance_id: str,
    snapshot: LaunchPolicySnapshot,
) -> None:
    """Make the final launch policy owned by this exact conversation generation."""

    policy_hash = write_policy(runtime_root, snapshot)
    event = SessionUpdateEvent(
        chat_id=ChatId(chat_id),
        harness_session_id=None,
        session_instance_id=session_instance_id,
        launch_policy_hash=policy_hash,
    )
    append_chat_rows(runtime_root, {chat_id: [event]})


def update_session_claude_config_dir(
    runtime_root: Path,
    chat_id: str,
    claude_config_dir: str,
) -> None:

    paths = RuntimePaths.from_root_dir(runtime_root)
    event = SessionUpdateEvent(
        chat_id=ChatId(chat_id),
        harness_session_id=None,
        session_instance_id=resolve_session_instance_id(paths, runtime_root, chat_id),
        claude_config_dir=claude_config_dir,
    )
    append_chat_rows(runtime_root, {chat_id: [event]})


def list_active_sessions(runtime_root: Path) -> list[str]:
    """Return session IDs with currently held `sessions/<id>.lock` locks."""

    paths = RuntimePaths.from_root_dir(runtime_root)
    if not paths.sessions_dir.exists():
        return []

    active: list[str] = []
    for lock_path in paths.sessions_dir.glob("*.lock"):
        chat_id = lock_path.stem
        with try_lock_file(lock_path, reentrant=False) as handle:
            if handle is None:
                active.append(chat_id)
    return sorted(active, key=_session_sort_key)


def has_live_session_leases(runtime_root: Path) -> bool:
    """Return whether any session lease names a currently live owner process."""

    paths = RuntimePaths.from_root_dir(runtime_root)
    if not paths.sessions_dir.exists():
        return False
    for lease_path in paths.sessions_dir.glob("*.lease.json"):
        chat_id = lease_path.name.removesuffix(".lease.json")
        lease = _read_session_lease_data(paths, chat_id)
        if (
            lease is not None
            and lease.owner_pid is not None
            and is_process_alive_with_birth(lease.owner_pid, lease.owner_created_at_epoch)
        ):
            return True
    return False


def is_session_lease_owner_alive(
    runtime_root: Path, chat_id: str, *, session_instance_id: str | None = None
) -> bool:
    """Check a live lease, optionally requiring the exact session generation."""

    paths = RuntimePaths.from_root_dir(runtime_root)
    lease = _read_session_lease_data(paths, chat_id)
    if lease is None:
        return False
    if session_instance_id is not None and lease.session_instance_id != session_instance_id:
        return False
    return lease.owner_pid is not None and is_process_alive_with_birth(
        lease.owner_pid,
        lease.owner_created_at_epoch,
    )


def list_active_session_records(runtime_root: Path) -> list[SessionRecord]:

    return get_session_records(runtime_root, set(list_active_sessions(runtime_root)))


def list_all_session_records(runtime_root: Path) -> list[SessionRecord]:

    return list(_records_by_session(runtime_root).values())


def _bound_model_selections(
    events: list[SessionEvent],
) -> list[tuple[SessionModelSelectionEvent, str | None]]:
    identities: dict[tuple[str, str, str], set[str]] = {}
    for event in events:
        if isinstance(event, SessionUpdateEvent) and (
            event.startup_attempt_id is not None and event.harness_session_id is not None
        ):
            key = (event.chat_id, event.session_instance_id, event.startup_attempt_id)
            identities.setdefault(key, set()).add(event.harness_session_id)

    bound: list[tuple[SessionModelSelectionEvent, str | None]] = []
    for event in events:
        if not isinstance(event, SessionModelSelectionEvent):
            continue
        native_id: str | None = event.harness_session_id
        if native_id is None and event.startup_attempt_id is not None:
            observed = identities.get(
                (event.chat_id, event.session_instance_id, event.startup_attempt_id), set()
            )
            if len(observed) == 1:
                native_id = next(iter(observed))
        bound.append((event, native_id))
    return bound


def _initial_model_selection_from_events(
    runtime_root: Path,
    events: list[SessionEvent],
    harness: str,
    harness_session_id: str,
    *,
    source_chat_id: str | None = None,
) -> SessionModelSelectionEvent | None:
    updates: dict[tuple[str, str], list[SessionUpdateEvent]] = {}
    for event in events:
        if isinstance(event, SessionUpdateEvent):
            updates.setdefault((event.chat_id, event.session_instance_id), []).append(event)
    starts = [
        event
        for event in events
        if isinstance(event, SessionStartEvent) and event.harness == harness
    ]
    start = next(
        (
            event
            for event in starts
            if event.harness_session_id == harness_session_id
            or any(
                update.harness_session_id == harness_session_id
                for update in updates.get((event.chat_id, event.session_instance_id), [])
            )
        ),
        None,
    )
    origin_chat_id = start.chat_id if start is not None else source_chat_id
    if origin_chat_id is not None:
        start = next((event for event in starts if event.chat_id == origin_chat_id), None)
    if start is None or start.model_selection_protocol is not None:
        return None
    generation_updates = updates.get((start.chat_id, start.session_instance_id), [])
    spawn_id = start.spawn_id or next(
        (update.spawn_id for update in generation_updates if update.spawn_id),
        None,
    )
    snapshot = resolve_policy(
        runtime_root,
        policy_hash=start.launch_policy_hash,
        inline=start.launch_policy_snapshot,
    ) or _linked_spawn_policy(runtime_root, spawn_id)
    selection = ConversationModelSelection(
        requested_token=start.model or None,
        selected_token=start.model or None,
        selection_source="initial_launch",
    )
    if snapshot is not None:
        canonical = snapshot.model_selection_canonical_id or None
        executable = snapshot.model_selection_harness_model_id or None
        requested = snapshot.model_selection_requested_token or snapshot.model or None
        selected = snapshot.model_selection_selected_token or snapshot.model or None
        named = bool(requested and selected and canonical and executable)
        selection = ConversationModelSelection(
            requested_token=requested,
            selected_token=selected,
            canonical_model_id=canonical if named else None,
            harness_model_id=executable if named else None,
            model_mode=(
                "named"
                if named
                else "harness_default"
                if not snapshot.model and not canonical
                else None
            ),
            provider_constraint=(snapshot.model_selection_provider_constraint if named else None),
            selection_source="initial_launch",
            provenance=snapshot.field_provenance,
        )
    return SessionModelSelectionEvent(
        kind="initial_seed",
        harness=harness,
        harness_session_id=HarnessSessionId(harness_session_id),
        chat_id=start.chat_id,
        session_instance_id=start.session_instance_id,
        spawn_id=spawn_id,
        startup_attempt_id=None,
        recorded_at=utc_now_iso(),
        selection=selection,
    )


def get_initial_model_selection(
    runtime_root: Path,
    harness: str,
    harness_session_id: str,
    *,
    source_chat_id: str | None = None,
) -> SessionModelSelectionEvent | None:
    """Read a legacy conversation's original value without seeding or replaying attempts."""
    events = _native_scope(runtime_root, harness_session_id, source_chat_id=source_chat_id)
    return _initial_model_selection_from_events(
        runtime_root,
        events,
        harness,
        harness_session_id,
        source_chat_id=source_chat_id,
    )


def _model_selection_from_events(
    events: list[SessionEvent],
    harness: str,
    harness_session_id: str,
) -> ConversationModelSelection | None:
    current: ConversationModelSelection | None = None
    seed: ConversationModelSelection | None = None
    seen_invocations: set[str] = set()
    for event, native_id in _bound_model_selections(events):
        if event.harness != harness or native_id != harness_session_id:
            continue
        if event.kind == "initial_seed":
            if seed is None:
                seed = event.selection
        elif event.spawn_id is not None and event.spawn_id not in seen_invocations:
            seen_invocations.add(event.spawn_id)
            current = event.selection
    return current if current is not None else seed


def get_model_selection(
    runtime_root: Path,
    harness: str,
    harness_session_id: str,
) -> ConversationModelSelection | None:
    """Read latest committed intent without changing historical session records."""
    return _model_selection_from_events(
        _native_scope(runtime_root, harness_session_id),
        harness,
        harness_session_id,
    )


def resolve_continue_model_selection(
    runtime_root: Path,
    harness: str,
    harness_session_id: str,
    *,
    source_chat_id: str | None = None,
) -> tuple[ConversationModelSelection | None, SessionModelSelectionEvent | None]:
    """Resolve committed model intent and legacy seed in one native-scope replay."""
    events = _native_scope(runtime_root, harness_session_id, source_chat_id=source_chat_id)
    recorded = _model_selection_from_events(events, harness, harness_session_id)
    if recorded is not None:
        return recorded, None
    return (
        None,
        _initial_model_selection_from_events(
            runtime_root,
            events,
            harness,
            harness_session_id,
            source_chat_id=source_chat_id,
        ),
    )


def record_model_selection(runtime_root: Path, event: SessionModelSelectionEvent) -> bool:
    """Durably append once per invocation/conversation; false means already recorded."""

    recorded = False

    def rows() -> Iterator[SessionEvent]:
        nonlocal recorded
        native_id = event.harness_session_id
        if native_id is None:
            source_rows = chat_rows(runtime_root, event.chat_id, require_supported=True)
            _, native_id = _bound_model_selections([*source_rows, event])[-1]
            events = (
                _native_scope(
                    runtime_root,
                    native_id,
                    source_chat_id=event.chat_id,
                    require_supported=True,
                )
                if native_id is not None
                else source_rows
            )
        else:
            events = _native_scope(
                runtime_root,
                native_id,
                source_chat_id=event.chat_id,
                require_supported=True,
            )
        source_start = next(
            (
                start
                for start in events
                if isinstance(start, SessionStartEvent)
                and start.chat_id == event.chat_id
                and start.session_instance_id == event.session_instance_id
                and start.harness == event.harness
            ),
            None,
        )
        if source_start is None:
            raise ValueError("selection has no matching captured session generation")
        if event.kind == "initial_seed" and source_start.model_selection_protocol is not None:
            raise ValueError("cannot seed a new-protocol session from prelaunch intent")
        validate_startup_identity(events, event)
        bound = _bound_model_selections([*events, event])
        _, native_id = bound[-1]
        for prior, prior_id in bound[:-1]:
            if prior.harness != event.harness:
                continue
            if (
                native_id is not None
                and prior_id == native_id
                and (
                    event.kind == "initial_seed"
                    or (prior.kind == "invocation_started" and prior.spawn_id == event.spawn_id)
                )
            ):
                if event.kind == "invocation_started" and not any(
                    isinstance(identity, (SessionUpdateEvent, SessionModelSelectionEvent))
                    and identity.chat_id == event.chat_id
                    and identity.session_instance_id == event.session_instance_id
                    and identity.startup_attempt_id == event.startup_attempt_id
                    and identity.harness_session_id == native_id
                    for identity in events
                ):
                    yield SessionUpdateEvent(
                        chat_id=event.chat_id,
                        session_instance_id=event.session_instance_id,
                        startup_attempt_id=event.startup_attempt_id,
                        harness_session_id=HarnessSessionId(native_id),
                    )
                return
            if event.kind == "invocation_started" and (
                prior.kind == event.kind
                and prior.spawn_id == event.spawn_id
                and prior.chat_id == event.chat_id
                and prior.session_instance_id == event.session_instance_id
                and prior.startup_attempt_id == event.startup_attempt_id
            ):
                if prior_id is not None and native_id is not None and prior_id != native_id:
                    raise ValueError("startup attempt changed its native conversation identity")
                return
        yield event
        recorded = True

    paths = RuntimePaths.from_root_dir(runtime_root)
    with lock_file(paths.project_lifetime_flock, mode="shared", read_only_existing=True):
        if not runtime_root.is_dir():
            raise FileNotFoundError(runtime_root)
        append_chat_rows(runtime_root, {event.chat_id: rows()})
    return recorded


def record_model_observation(
    runtime_root: Path,
    event: SessionModelObservationEvent,
    *,
    lock_timeout: float | None = None,
) -> bool:
    recorded = False

    def rows() -> Iterator[SessionModelObservationEvent]:
        nonlocal recorded
        if (
            get_last_executed_model(
                runtime_root,
                event.harness,
                event.harness_session_id,
                require_supported=True,
            )
            != event.observed_model_token
        ):
            yield event
            recorded = True

    paths = RuntimePaths.from_root_dir(runtime_root)
    with lock_file(
        paths.project_lifetime_flock,
        mode="shared",
        timeout=lock_timeout,
        read_only_existing=True,
    ):
        if not runtime_root.is_dir():
            raise FileNotFoundError(runtime_root)
        append_native_rows(
            runtime_root, event.harness_session_id, rows(), lock_timeout=lock_timeout
        )
    return recorded


def get_last_executed_model(
    runtime_root: Path,
    harness: str,
    harness_session_id: str,
    *,
    require_supported: bool = False,
) -> str | None:

    latest: str | None = None
    for event in native_observations(
        runtime_root,
        harness_session_id,
        require_supported=require_supported,
    ):
        if event.harness == harness and event.harness_session_id == harness_session_id:
            latest = event.observed_model_token
    return latest


def get_session_records(
    runtime_root: Path,
    chat_ids: set[str],
    *,
    require_supported: bool = False,
) -> list[SessionRecord]:

    if not chat_ids:
        return []
    selected = {chat_id.strip() for chat_id in chat_ids if chat_id.strip()}
    records: dict[str, SessionRecord] = {}
    for event in chats_rows(
        runtime_root,
        selected,
        require_supported=require_supported,
    ).ordered:
        project_session_event(records, event)
    return [
        records[chat_id]
        for chat_id in sorted(
            selected,
            key=_session_sort_key,
        )
        if chat_id in records
    ]


def native_generations(
    runtime_root: Path,
    ref: str,
    *,
    harness: str | None = None,
) -> list[SessionRecord]:
    normalized = ref.strip()
    if not normalized:
        return []

    matches = [
        record
        for record in fold_session_generations(_native_scope(runtime_root, normalized))
        if normalized == record.harness_session_id
        and (harness is None or record.harness == harness)
    ]
    if len({record.harness for record in matches}) > 1:
        raise NativeHarnessAmbiguous(normalized)
    if len({key for record in matches if (key := record.native_key()) is not None}) > 1:
        raise NativeSessionUnavailable(normalized, "ambiguous_native_file")
    return sorted(
        matches,
        key=lambda item: (
            item.native_key() is not None,
            item.started_at,
            _session_sort_key(item.chat_id),
        ),
    )


def get_session_active_work_id(runtime_root: Path, chat_id: str) -> str | None:

    record = chat_record(runtime_root, chat_id)
    return record.active_work_id if record else None


def cleanup_stale_sessions(runtime_root: Path) -> StaleSessionCleanup:
    """Stop and remove dead session locks left behind by crashed harnesses."""

    paths = RuntimePaths.from_root_dir(runtime_root)
    if not paths.sessions_dir.exists():
        return StaleSessionCleanup(cleaned_ids=(), materialized_scopes=())

    def unheld() -> list[Path]:
        free: list[Path] = []
        for lock_path in paths.sessions_dir.glob("*.lock"):
            with try_lock_file(lock_path, reentrant=False) as handle:
                if handle is not None:
                    free.append(lock_path)
        return free

    candidates = unheld()
    if not candidates:
        return StaleSessionCleanup(cleaned_ids=(), materialized_scopes=())

    cleaned_ids: list[str] = []
    stale_cleanup_scopes: list[str] = []
    # Read the log before taking the locks: a dead chat's lock held across this read makes
    # every other taker see the chat as running. No session can start on a chat whose lock
    # is taken below, because its start row needs the session log this holds.
    with session_writes(runtime_root), ExitStack() as lock_stack:
        records: dict[str, SessionRecord] = {
            record.chat_id: record
            for record in get_session_records(
                runtime_root,
                {lock_path.stem for lock_path in candidates},
                require_supported=True,
            )
        }
        stale: list[tuple[str, Path, IO[bytes]]] = []
        for lock_path in candidates:
            try:
                handle = lock_stack.enter_context(lock_file(lock_path, timeout=0, reentrant=False))
            except TimeoutError:
                continue
            stale.append((lock_path.stem, lock_path, handle))

        stopped_at = utc_now_iso()
        for chat_id, _lock_path, _ in stale:
            existing = records.get(chat_id)
            lease = _read_session_lease_data(paths, chat_id)
            if (
                existing is not None
                and existing.kind == "primary"
                and lease is not None
                and lease.owner_pid is not None
                and is_process_alive_with_birth(
                    lease.owner_pid,
                    lease.owner_created_at_epoch,
                )
            ):
                continue
            stop_session_instance_id = lease.session_instance_id if lease is not None else ""
            if lease is None and existing is not None:
                stop_session_instance_id = existing.session_instance_id
            if (
                existing is not None
                and existing.stopped_at is None
                and (
                    lease is None
                    or generation_matches(
                        existing.session_instance_id,
                        lease.session_instance_id,
                    )
                )
            ):
                append_chat_rows(
                    runtime_root,
                    {
                        chat_id: [
                            SessionStopEvent(
                                chat_id=ChatId(chat_id),
                                session_instance_id=stop_session_instance_id,
                                stopped_at=stopped_at,
                            )
                        ]
                    },
                )
                records[chat_id] = existing.model_copy(update={"stopped_at": stopped_at})

            should_clean = existing is None or existing.stopped_at is not None or lease is None
            if existing is not None and existing.stopped_at is None:
                should_clean = lease is None or generation_matches(
                    existing.session_instance_id,
                    lease.session_instance_id,
                )
            if not should_clean:
                continue

            if existing is not None and existing.harness.strip():
                stale_cleanup_scopes.append(existing.harness.strip())
            cleaned_ids.append(chat_id)
            cleaned_generation = (
                lease.session_instance_id
                if lease is not None
                else existing.session_instance_id
                if existing is not None
                else ""
            )
            _discard_expected_session_lock(runtime_root, chat_id, cleaned_generation)
            _session_lease_path(paths, chat_id).unlink(missing_ok=True)

        cleaned_id_set = frozenset(cleaned_ids)
        for chat_id, lock_path, handle in stale:
            if chat_id in cleaned_id_set:
                unlink_validated_lock(lock_path, handle)

    return StaleSessionCleanup(
        cleaned_ids=tuple(sorted(cleaned_ids, key=_session_sort_key)),
        materialized_scopes=tuple(sorted(set(stale_cleanup_scopes))),
    )


def get_session_launch_policy_snapshot(
    runtime_root: Path,
    record: SessionRecord,
    *,
    strict: bool = False,
) -> LaunchPolicySnapshot | None:
    """The generation's own policy; pre-snapshot generations read their exact run."""
    if record.launch_policy_hash is not None or record.launch_policy_snapshot is not None:
        return resolve_policy(
            runtime_root,
            policy_hash=record.launch_policy_hash,
            inline=record.launch_policy_snapshot,
            strict=strict,
        )
    return _linked_spawn_policy(runtime_root, record.spawn_id, strict=strict)


def _linked_spawn_policy(
    runtime_root: Path,
    spawn_id: str | None,
    *,
    strict: bool = False,
) -> LaunchPolicySnapshot | None:
    """Bounded legacy read: an exact recorded link, never a newest-owner guess."""
    from meridian.lib.state import spawn_store

    row = spawn_store.get_spawn(runtime_root, spawn_id) if spawn_id else None
    return (
        spawn_store.get_spawn_launch_policy_snapshot(runtime_root, row, strict=strict)
        if row is not None
        else None
    )


def get_or_create_observed_chat(
    runtime_root: Path,
    source_chat_id: str,
    harness: str,
    native_store: str,
    session_id: str,
    *,
    spawn_id: str,
    native_exists: Callable[[], bool] | None = None,
) -> str | None:
    from meridian.lib.state.spawn.model import SpawnRecord
    from meridian.lib.state.spawn.repository import (
        Applied,
        Decline,
        Declined,
        write_state_locked,
    )

    paths = RuntimePaths.from_root_dir(runtime_root)
    with (
        lock_file(paths.project_lifetime_flock, mode="shared", read_only_existing=True),
        session_writes(runtime_root),
    ):

        def observe(row: SpawnRecord) -> SpawnRecord | Decline:
            # Check post-exit evidence under the locks before publishing an alias.
            if native_exists is not None and not native_exists():
                return Decline("native session unproven")
            chat_id = _get_or_create_observed_chat_locked(
                runtime_root,
                row.current_chat_id or source_chat_id,
                harness=harness,
                native_store=native_store,
                session_id=session_id,
                spawn_id=spawn_id,
            )
            return row.model_copy(update={"current_chat_id": chat_id})

        result = write_state_locked(
            paths.spawns_dir,
            spawn_id,
            observe,
            allow_terminal_overwrite=True,
        )
        if isinstance(result, Applied):
            assert result.after.current_chat_id is not None
            return result.after.current_chat_id
        if isinstance(result, Declined):
            return None
        raise ValueError(f"Observed session has no live spawn record: {spawn_id}")


def _get_or_create_observed_chat_locked(
    runtime_root: Path,
    source_chat_id: str,
    *,
    harness: str,
    native_store: str,
    session_id: str,
    spawn_id: str | None = None,
) -> str:
    source = chat_record(runtime_root, source_chat_id, require_supported=True)
    if source is None:
        raise ValueError(f"Source chat is missing: {source_chat_id}")
    records: dict[str, SessionRecord] = {}
    for event in _native_scope(runtime_root, session_id, require_supported=True):
        project_session_event(records, event)
    # Dict insertion follows the first accepted row, even with tied/backwards clocks.
    for record in (source, *records.values()):
        if (
            record.harness,
            record.native_store,
            record.harness_session_id,
        ) == (harness, native_store, session_id):
            return record.chat_id
    chat_id = reserve_chat_id(runtime_root)
    generation = uuid.uuid4().hex
    now = utc_now_iso()
    settings = source.model_dump(include=set(SessionSettings.model_fields))
    settings["launch_policy_snapshot"] = None
    if (
        source.launch_policy_hash is not None
        and read_policy(runtime_root, source.launch_policy_hash) is not None
    ):
        policy_hash: str | None = source.launch_policy_hash
    else:
        source_snapshot = get_session_launch_policy_snapshot(runtime_root, source)
        policy_hash = (
            write_policy(runtime_root, source_snapshot)
            if source_snapshot is not None
            else source.launch_policy_hash
        )
    settings["launch_policy_hash"] = policy_hash
    start = SessionStartEvent(
        chat_id=ChatId(chat_id),
        history_id=uuid.uuid4(),
        kind=source.kind,
        harness=harness,
        harness_session_id=HarnessSessionId(session_id),
        native_store=native_store,
        session_instance_id=generation,
        started_at=now,
        spawn_id=spawn_id,
        **settings,
    )
    for event in (
        start,
        SessionStopEvent(chat_id=ChatId(chat_id), session_instance_id=generation, stopped_at=now),
    ):
        append_chat_rows(runtime_root, {chat_id: [event]})
    return chat_id


def list_session_generations(runtime_root: Path) -> tuple[SessionRecord, ...]:
    """All generations, including historical and legacy starts, in source order."""
    path = RuntimePaths.from_root_dir(runtime_root).sessions_jsonl
    unsupported = UnsupportedSessionRecords()
    events = read_events(path, lambda payload: parse_event(payload, unsupported))
    unsupported.warn(path)
    return fold_session_generations(events)
