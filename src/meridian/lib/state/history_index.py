from __future__ import annotations

import hashlib
import json
import logging
import os
import sqlite3
import time
from collections.abc import Collection, Generator, Sequence
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import BinaryIO, Literal, NamedTuple, NoReturn
from uuid import NAMESPACE_URL, uuid4, uuid5

from pydantic import BaseModel, ConfigDict, Field
from sqlalchemy import (
    Column,
    Index,
    Integer,
    MetaData,
    Table,
    Text,
    create_engine,
    delete,
    event,
    exists,
    func,
    insert,
    or_,
    select,
    text,
    tuple_,
)
from sqlalchemy.engine import Connection, Engine  # noqa: TC002
from sqlalchemy.exc import DBAPIError
from sqlalchemy.pool import NullPool
from sqlalchemy.sql.elements import ColumnElement  # noqa: TC002

from meridian.lib.core.domain import TERMINAL_SPAWN_STATUSES
from meridian.lib.core.refs import is_spawn_id
from meridian.lib.machines.caller import command_for_reader, named_project
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text, fsync_directory
from meridian.lib.platform.locking import FileLockTimeout, lock_file
from meridian.lib.state.history_changes import (
    CURRENT_NAMESPACE,
    SCHEMA_VERSION,
    DirtySource,
    HistoryChanges,
    HistoryCoordinationError,
    HistoryNamespace,
    HistorySource,
    versioned,
)
from meridian.lib.state.history_codec import canonical_time
from meridian.lib.state.jsonl import iter_jsonl_file
from meridian.lib.state.native_identity import NativeKey, NativeKeyFields
from meridian.lib.state.session_fold import (
    SessionRecord,
    SessionStartEvent,
    SessionUpdateEvent,
    UnsupportedSessionRecords,
    parse_event,
    project_session_generation,
    supported_session_event_version,
)
from meridian.lib.state.session_store import (
    chat_generations as _authoritative_chat_generations,
)
from meridian.lib.state.session_store import (
    get_last_executed_model as _authoritative_last_executed_model,
)
from meridian.lib.state.session_store import (
    get_session_records as _authoritative_session_records,
)
from meridian.lib.state.session_store import parse_model_observation
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import (
    SpawnStateHistorical,
    SpawnStateNewer,
    SpawnStateObsolete,
    SpawnStateQuarantined,
    read_state,
    scan_spawn_ids,
)
from meridian.lib.state.spawn_store import SpawnScan

logger = logging.getLogger(__name__)

# A cold build is paid once and exhaustion is sticky, so the budget matches the explicit
# rebuild's: ~12k spawns take ~15 s, and failing after that costs the user a manual rebuild.
INITIALIZATION_TIMEOUT = 60.0
QUERY_TIMEOUT = 2.0


def _rebuild_command() -> str:
    return command_for_reader(
        "meridian session index rebuild --metadata-only", project=named_project()
    )


INDEX_SCHEMA = MetaData()
META = Table(
    "meta",
    INDEX_SCHEMA,
    Column("version", Integer, nullable=False),
    Column("generation", Text, nullable=False),
    Column("build", Text, nullable=False),
)
RECORDS = Table(
    "records",
    INDEX_SCHEMA,
    Column("history_id", Text, primary_key=True),
    Column("local_id", Text),
    Column("chat", Text),
    Column("owner", Text),
    Column("parent", Text),
    Column("work", Text),
    Column("status", Text, nullable=False),
    Column("kind", Text, nullable=False),
    Column("started", Text, nullable=False),
    Column("activity", Text, nullable=False),
    Column("active", Integer, nullable=False),
    Column("state_stamp", Text, nullable=False, server_default=""),
    Column("record_json", Text, nullable=False),
)
Index("loose_alias", RECORDS.c.local_id, unique=True)
Index("owner_records", RECORDS.c.owner, RECORDS.c.started)
Index("chat_records", RECORDS.c.chat, RECORDS.c.started)
Index("parent_records", RECORDS.c.parent)
Index("work_records", RECORDS.c.work, RECORDS.c.started)
Index("status_records", RECORDS.c.status, RECORDS.c.started)
Index("activity_records", RECORDS.c.activity)
Index("active_records", RECORDS.c.local_id, sqlite_where=RECORDS.c.active == 1)
ALIASES = Table(
    "aliases",
    INDEX_SCHEMA,
    Column("source_id", Text, nullable=False, primary_key=True),
    Column("alias", Text, nullable=False, primary_key=True),
    Column("kind", Text, nullable=False, primary_key=True),
    Column("history_id", Text, nullable=False, primary_key=True),
)
Index("history_aliases", ALIASES.c.alias, ALIASES.c.kind, ALIASES.c.history_id)
SESSIONS = Table(
    "sessions",
    INDEX_SCHEMA,
    Column("chat", Text, nullable=False, primary_key=True),
    Column("generation", Text, nullable=False, primary_key=True),
    Column("ordinal", Integer, nullable=False),
    Column("kind", Text, nullable=False),
    Column("stopped", Text),
    Column("activity", Text, nullable=False),
    Column("history_id", Text),
    Column("record_json", Text, nullable=False),
)
Index("session_recency", SESSIONS.c.kind, SESSIONS.c.activity.desc())
Index("session_history", SESSIONS.c.history_id, SESSIONS.c.activity.desc())
# The accepted chat can differ from its generation bucket (raw vs normalized
# generation spelling). Keep it independently, with the blank-bucket pointer.
SESSION_CHATS = Table(
    "session_chats",
    INDEX_SCHEMA,
    Column("chat", Text, primary_key=True),
    Column("ordinal", Integer, nullable=False),
    Column("latest_blank", Text),
    Column("record_json", Text, nullable=False),
)
MODEL_OBSERVATIONS = Table(
    "model_observations",
    INDEX_SCHEMA,
    Column("harness", Text, primary_key=True),
    Column("session", Text, primary_key=True),
    Column("model", Text, nullable=False),
)
LINEAGE = Table(
    "session_lineage",
    INDEX_SCHEMA,
    Column("child", Text, primary_key=True),
    Column("kind", Text, primary_key=True),
    Column("parent", Text, nullable=False),
    Column("history_id", Text),
)
Index("lineage_parent", LINEAGE.c.parent)
# A spawn's background launches that a continue moved past while the parent had not yet
# consumed them (state.json ``owed_launches``); owed discovery unions these with current children.
OWED_LAUNCHES = Table(
    "owed_launches",
    INDEX_SCHEMA,
    Column("local_id", Text, nullable=False, primary_key=True),
    Column("n", Integer, nullable=False, primary_key=True),
    Column("parent", Text, nullable=False),
)
Index("owed_launch_parent", OWED_LAUNCHES.c.parent)
WORK_CHATS = Table(
    "work_chats",
    INDEX_SCHEMA,
    Column("work", Text, nullable=False, primary_key=True),
    Column("chat", Text, nullable=False, primary_key=True),
)
CURSORS = Table(
    "cursors",
    INDEX_SCHEMA,
    Column("source", Text, primary_key=True),
    Column("inode", Text),
    Column("extent", Integer),
    Column("tail", Text),
    # Sorted JSON list of unsupported session versions already passed by the cursor.
    Column("unsupported", Text),
)

# Cursor row holding the modification time (ns) of ``spawns/`` at the last complete discovery.
SPAWNS_DIR_CURSOR = "spawns-dir"
# A directory time this close to when it was read may share a timestamp tick with a later
# change (FAT-style 2 s); it is never remembered, so the next catch-up lists again.
_TIMESTAMP_RESOLUTION_NS = 2_000_000_000


def _metadata_match(
    chat: ColumnElement[str],
    record_json: ColumnElement[str],
    session_json: ColumnElement[str],
    needle: str,
) -> ColumnElement[bool]:

    def field(json: ColumnElement[str], *paths: str) -> ColumnElement[str]:
        return func.coalesce(*(func.json_extract(json, path) for path in paths), "")

    haystack = func.lower(
        func.coalesce(chat, "")
        .concat(" ")
        .concat(field(session_json, "$.mux_terminal.name", "$.tmux_target"))
        .concat(" ")
        .concat(field(session_json, "$.mux_terminal.id"))
        .concat(" ")
        .concat(field(record_json, "$.active_work_id", "$.work_id"))
        .concat(" ")
        .concat(field(record_json, "$.agent"))
        .concat(" ")
        .concat(field(record_json, "$.model"))
        .concat(" ")
        .concat(field(record_json, "$.task_cwd", "$.execution_cwd"))
    )
    observed = exists().where(
        MODEL_OBSERVATIONS.c.harness == field(session_json, "$.harness"),
        MODEL_OBSERVATIONS.c.session == field(session_json, "$.harness_session_id"),
        func.instr(func.lower(MODEL_OBSERVATIONS.c.model), needle) > 0,
    )
    return or_(func.instr(haystack, needle) > 0, observed)


class NativeBindings(NamedTuple):
    chats: dict[NativeKey, tuple[str, ...]]
    # When each native session's newest chat started, in nanoseconds since the epoch; 0 when
    # its record has no start.
    started_ns: dict[NativeKey, int]


class SpawnLink(NamedTuple):
    """A spawn's place in the spawn tree, read from the index columns without its record."""

    spawn_id: str
    parent_id: str | None
    kind: str
    work_id: str | None
    started: str


class BrowsePage(NamedTuple):
    records: list[SessionRecord]
    total: int


class HistoryIndexIncomplete(RuntimeError):
    """Discovery cannot safely promise complete candidate membership."""


class HistoryIndexBusy(HistoryIndexIncomplete):
    """Transient contention prevented a complete history-index read."""


@dataclass(frozen=True)
class IndexCoverage:
    generation: str
    build: str
    complete: bool
    pending: tuple[str, ...] = ()
    activity_provisional: tuple[str, ...] = ()
    warnings: tuple[str, ...] = ()


@dataclass(frozen=True)
class IndexStatus:
    baseline: Literal["absent", "current", "incompatible", "corrupt", "failed"]
    schema: int | None = None
    generation: str | None = None
    build: str | None = None
    reason: str | None = None


class _InitializationFailure(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")
    format: Literal[1] = 1
    target_schema: int
    generation: str | None
    code: Literal["timeout", "io", "sqlite", "authority"]
    reason: str = Field(max_length=1024)
    failed_at: str


def _remaining(deadline: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("History index deadline exhausted")
    return remaining


def _source_label(source: HistorySource) -> str:
    return f"spawn:{source.key}" if source.kind == "spawn" else source.kind


@contextmanager
def _source_lock(path: Path, deadline: float) -> Generator[None]:
    """Past the deadline, one try-lock still tells contention from exhaustion."""
    remaining = deadline - time.monotonic()
    with lock_file(path, timeout=max(remaining, 0.0)):
        if remaining <= 0:
            raise TimeoutError("History index deadline exhausted")
        yield


def _reraise_dbapi(exc: DBAPIError) -> NoReturn:
    if exc.orig is not None:
        raise exc.orig from None
    raise exc


def _is_contention(exc: sqlite3.Error) -> bool:
    return (getattr(exc, "sqlite_errorcode", 0) & 0xFF) in {
        sqlite3.SQLITE_BUSY,
        sqlite3.SQLITE_LOCKED,
    }


def _engine(
    path: Path,
    *,
    fresh: bool = False,
    timeout: float = 2,
    readonly: bool = False,
    autocommit: bool = False,
) -> Engine:
    def creator() -> sqlite3.Connection:
        if readonly:
            return sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True, timeout=timeout)
        return sqlite3.connect(path, timeout=timeout)

    engine = (
        create_engine(
            "sqlite+pysqlite://",
            creator=creator,
            poolclass=NullPool,
            isolation_level="AUTOCOMMIT",
        )
        if autocommit
        else create_engine("sqlite+pysqlite://", creator=creator, poolclass=NullPool)
    )
    if not readonly:

        def configure(dbapi_connection: sqlite3.Connection, _record: object) -> None:
            cursor = dbapi_connection.cursor()
            try:
                cursor.execute("PRAGMA foreign_keys=ON")
                # A fresh stage is private until rebuild syncs and publishes it, and a
                # crash discards it; syncing each statement cost ~100 fsyncs per rebuild.
                cursor.execute("PRAGMA synchronous=OFF" if fresh else "PRAGMA synchronous=FULL")
                if not fresh:
                    cursor.execute("PRAGMA journal_mode=WAL")
            finally:
                cursor.close()

        event.listen(engine, "connect", configure)

    return engine


@contextmanager
def _connect(
    path: Path,
    *,
    fresh: bool = False,
    timeout: float = 2,
    readonly: bool = False,
    autocommit: bool = False,
) -> Generator[Connection]:
    engine = _engine(path, fresh=fresh, timeout=timeout, readonly=readonly, autocommit=autocommit)
    try:
        try:
            with engine.connect() as db:
                yield db
        except DBAPIError as exc:
            _reraise_dbapi(exc)
    finally:
        engine.dispose()


def _tail(handle: BinaryIO, extent: int, count: int = 256) -> str:
    position = handle.tell()
    try:
        handle.seek(max(0, extent - count))
        return hashlib.sha256(handle.read(min(extent, count))).hexdigest()
    finally:
        handle.seek(position)


@dataclass(frozen=True)
class HistoryIndex:
    root: Path
    # Another namespace's files are only named, for cleanup: queries and rebuilds
    # assume this build's schema.
    namespace: HistoryNamespace = CURRENT_NAMESPACE

    @property
    def changes(self) -> HistoryChanges:
        return HistoryChanges(self.root, self.namespace)

    @property
    def directory(self) -> Path:
        return self.root / "history-index"

    @property
    def path(self) -> Path:
        # Each schema gets a fresh index; older builds continue using their own file.
        return self.directory / f"{versioned('history', self.namespace)}.sqlite3"

    @property
    def stage(self) -> Path:
        # catchup_lock owns this disposable stage, including crash residue.
        return self.directory / f".{versioned('build', self.namespace)}.sqlite3"

    @property
    def catchup_lock(self) -> Path:
        return self.root / "locks" / f"{versioned('history-catchup', self.namespace)}.lock"

    @property
    def database_lock(self) -> Path:
        return self.root / "locks" / f"{versioned('history-database', self.namespace)}.lock"

    def _aliases(
        self,
        db: Connection,
        source_id: str,
        history_id: str,
        state: SpawnRecord | None = None,
        session: SessionRecord | None = None,
    ) -> None:
        db.exec_driver_sql("DELETE FROM aliases WHERE source_id = ?", (source_id,))
        rows = self._alias_rows(source_id, history_id, state=state, session=session)
        if rows:
            db.exec_driver_sql(
                "INSERT OR IGNORE INTO aliases (source_id, alias, kind, history_id) "
                "VALUES (?, ?, ?, ?)",
                rows,
            )

    @staticmethod
    def _alias_rows(
        source_id: str,
        history_id: str,
        state: SpawnRecord | None = None,
        session: SessionRecord | None = None,
    ) -> list[tuple[str, str, str, str]]:
        names: set[tuple[str, str]] = set()
        if state:
            names.add((state.id, "spawn"))
            if state.chat_id and (
                state.kind == "primary"
                or (state.owner_chat_id is not None and state.owner_chat_id != state.chat_id)
            ):
                names.add((state.chat_id, "chat"))
            if state.harness_session_id:
                names.add((state.harness_session_id, "harness"))
        if session:
            names.add((session.chat_id, "chat"))
            if session.harness_session_id:
                names.add((session.harness_session_id, "harness"))
        return [(source_id, name, kind, history_id) for name, kind in names]

    @staticmethod
    def _state_file_stamp(spawns_dir: str, key: str) -> str:
        try:
            st = os.stat(f"{spawns_dir}/{key}/state.json")
        except OSError:
            return ""
        return f"{st.st_ino}:{st.st_mtime_ns}:{st.st_size}"

    @staticmethod
    def _insert_record(
        db: Connection,
        history_id: str,
        record: SpawnRecord,
        record_json: str,
        activity: str,
        state_stamp: str,
    ) -> None:
        active = record.status not in TERMINAL_SPAWN_STATUSES
        db.exec_driver_sql(
            "INSERT INTO records (history_id, local_id, chat, owner, parent, work, status, "
            "kind, started, activity, active, state_stamp, record_json) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                history_id,
                record.id,
                record.chat_id,
                record.owner_chat_id or record.chat_id,
                record.parent_id,
                record.work_id,
                str(record.status),
                record.kind,
                canonical_time(record.started_at or ""),
                activity,
                int(active),
                state_stamp,
                record_json,
            ),
        )

    def _spawn(self, db: Connection, key: str) -> bool:
        source_id = f"spawn:{key}"
        spawns_dir = self.root / "spawns"
        old = db.exec_driver_sql(
            "SELECT history_id, record_json, state_stamp FROM records WHERE local_id = ?", (key,)
        ).first()
        stamp = self._state_file_stamp(os.fspath(spawns_dir), key)
        try:
            record = read_state(spawns_dir, key, include_prompt=False)
        except (SpawnStateNewer, SpawnStateObsolete, SpawnStateHistorical) as exc:
            # An unsupported or retired row stays on disk but is absent from discovery.
            logger.warning("%s; skipped", exc)
            record = None
        active = record is not None and record.status not in TERMINAL_SPAWN_STATUSES
        record_json = record.index_json() if record is not None else ""
        if record is not None and old and old[1] == record_json and old[2] == stamp:
            return active  # Unchanged: rewriting would only cost a FULL-sync commit.
        db.exec_driver_sql("DELETE FROM records WHERE local_id = ?", (key,))
        db.exec_driver_sql("DELETE FROM aliases WHERE source_id = ?", (source_id,))
        db.execute(delete(OWED_LAUNCHES).where(OWED_LAUNCHES.c.local_id == key))
        if record is None:
            return False
        if record.owed_launches:
            db.execute(
                insert(OWED_LAUNCHES),
                [
                    {"local_id": key, "n": owed.n, "parent": owed.parent_id}
                    for owed in record.owed_launches
                ],
            )
        history_id = str(record.history_id or uuid5(NAMESPACE_URL, f"{self.root}:{key}"))
        if db.exec_driver_sql("SELECT 1 FROM records WHERE history_id = ?", (history_id,)).first():
            raise ValueError(f"Conflicting loose copies of history {history_id}")
        activity = canonical_time(
            record.terminal.finished_at if record.terminal else record.started_at or "",
        )
        self._aliases(db, source_id, history_id, state=record)
        self._insert_record(db, history_id, record, record_json, activity, stamp)
        return active

    def _sessions(self, db: Connection) -> None:
        path = self.root / "sessions.jsonl"
        try:
            handle = path.open("rb")
        except FileNotFoundError:
            db.execute(delete(SESSIONS))
            db.execute(delete(SESSION_CHATS))
            db.execute(delete(WORK_CHATS))
            db.execute(delete(MODEL_OBSERVATIONS))
            db.execute(delete(LINEAGE))
            db.execute(delete(ALIASES).where(ALIASES.c.source_id.like("session:%")))
            db.execute(delete(CURSORS).where(CURSORS.c.source == "sessions"))
            return
        with handle:
            stat = os.fstat(handle.fileno())
            snapshot_extent = stat.st_size
            inode = f"{stat.st_dev}:{stat.st_ino}"
            cursor = (
                db.execute(select(CURSORS).where(CURSORS.c.source == "sessions")).mappings().first()
            )
            offset = 0
            unsupported = UnsupportedSessionRecords()
            if (
                cursor
                and cursor["inode"] == inode
                and cursor["extent"] <= snapshot_extent
                and cursor["tail"] == _tail(handle, cursor["extent"])
            ):
                if cursor["extent"] == snapshot_extent:
                    return
                offset = cursor["extent"]
                unsupported.versions.update(json.loads(cursor["unsupported"] or "[]"))
            else:
                db.execute(delete(SESSIONS))
                db.execute(delete(SESSION_CHATS))
                db.execute(delete(WORK_CHATS))
                db.execute(delete(MODEL_OBSERVATIONS))
                db.execute(delete(LINEAGE))
                db.execute(delete(ALIASES).where(ALIASES.c.source_id.like("session:%")))
            # Load a chat's prior state only when an appended event touches it.
            # Metadata is derived once per changed generation, not mirrored per event.
            records: dict[str, SessionRecord] = {}
            latest_blank: dict[str, str] = {}
            chat_ordinals: dict[str, int] = {}
            generations: dict[tuple[str, str], dict[str, SessionRecord]] = {}
            open_generations: dict[str, set[str]] = {}
            ordinals: dict[tuple[str, str], int] = {}
            loaded_chats: set[str] = set()
            dirty: set[tuple[str, str]] = set()
            dirty_chats: set[str] = set()
            work_chats: set[tuple[str, str]] = set()

            def parse_index_event(payload: dict[str, object]):
                if not supported_session_event_version(payload, unsupported):
                    return None
                observation = parse_model_observation(payload)
                if observation is not None:
                    db.execute(
                        insert(MODEL_OBSERVATIONS)
                        .prefix_with("OR REPLACE")
                        .values(
                            harness=observation.harness,
                            session=observation.harness_session_id,
                            model=observation.observed_model_token,
                        )
                    )
                    return None
                return parse_event(payload, unsupported)

            for parsed_event, end in iter_jsonl_file(
                handle,
                parse_index_event,
                path=path,
                offset=offset,
                extent=snapshot_extent,
            ):
                if isinstance(parsed_event, SessionUpdateEvent) and parsed_event.active_work_id:
                    work_chats.add((parsed_event.active_work_id.strip(), parsed_event.chat_id))
                if parsed_event is not None:
                    chat = parsed_event.chat_id
                    if chat not in loaded_chats:
                        accepted = db.exec_driver_sql(
                            "SELECT ordinal, latest_blank, record_json FROM session_chats "
                            "WHERE chat = ?",
                            (chat,),
                        ).first()
                        if accepted is not None:
                            chat_ordinals[chat] = accepted[0]
                            if accepted[1] is not None:
                                latest_blank[chat] = accepted[1]
                            records[chat] = SessionRecord.model_validate_json(accepted[2])
                        for generation, ordinal, raw in db.exec_driver_sql(
                            "SELECT generation, ordinal, record_json FROM sessions WHERE chat = ?",
                            (chat,),
                        ):
                            generation_record = SessionRecord.model_validate_json(raw)
                            generations[(chat, generation)] = {chat: generation_record}
                            if generation_record.stopped_at is None:
                                open_generations.setdefault(chat, set()).add(generation)
                            ordinals[(chat, generation)] = ordinal
                        loaded_chats.add(chat)
                    prior = records.get(chat)
                    changed = project_session_generation(
                        records,
                        generations,
                        open_generations,
                        latest_blank,
                        parsed_event,
                        ordinal=offset,
                    )
                    started = isinstance(parsed_event, SessionStartEvent)
                    if records.get(chat) is not prior:
                        dirty_chats.add(chat)
                        if started:
                            chat_ordinals[chat] = offset
                    dirty.update(changed)
                    if started and changed:
                        started_generation = parsed_event.session_instance_id
                        if not started_generation:
                            started_generation = latest_blank[chat]
                        started_key = (chat, started_generation)
                        if started_key in changed:
                            ordinals.setdefault(started_key, offset)
                offset = end
            for chat, generation in dirty:
                record = generations[(chat, generation)][chat]
                history_id = str(record.history_id) if record.history_id else None
                if history_id is None and record.spawn_id:
                    linked = db.exec_driver_sql(
                        "SELECT history_id FROM records WHERE local_id = ?",
                        (record.spawn_id,),
                    ).first()
                    history_id = linked[0] if linked else None
                if history_id is None and generation:
                    linked = db.exec_driver_sql(
                        "SELECT history_id FROM records WHERE chat = ? "
                        "AND json_extract(record_json, '$.session_instance_id') = ? LIMIT 1",
                        (chat, generation),
                    ).first()
                    history_id = linked[0] if linked else None
                db.exec_driver_sql(
                    "INSERT OR REPLACE INTO sessions (chat, generation, ordinal, kind, stopped, "
                    "activity, history_id, record_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    (
                        chat,
                        generation,
                        ordinals[(chat, generation)],
                        record.kind,
                        record.stopped_at,
                        canonical_time(record.stopped_at or record.started_at),
                        history_id,
                        record.model_dump_json(exclude={"launch_policy_snapshot"}),
                    ),
                )
                source_id = f"session:{chat}:{generation}"
                if history_id:
                    self._aliases(db, source_id, history_id, session=record)
                else:
                    db.exec_driver_sql("DELETE FROM aliases WHERE source_id = ?", (source_id,))
            for chat in dirty_chats:
                record = records[chat]
                db.execute(delete(LINEAGE).where(LINEAGE.c.child == chat))
                if record.kind == "primary":
                    for kind in ("forked", "context"):
                        parent = getattr(record, f"{kind}_from_chat_id")
                        history = getattr(record, f"{kind}_from_history_id")
                        if parent:
                            db.execute(
                                insert(LINEAGE).values(
                                    child=chat,
                                    kind=kind,
                                    parent=parent,
                                    history_id=str(history) if history else None,
                                )
                            )
            if dirty_chats:
                db.exec_driver_sql(
                    "INSERT OR REPLACE INTO session_chats "
                    "(chat, ordinal, latest_blank, record_json) VALUES (?, ?, ?, ?)",
                    [
                        (
                            chat,
                            chat_ordinals[chat],
                            latest_blank.get(chat),
                            records[chat].model_dump_json(exclude={"launch_policy_snapshot"}),
                        )
                        for chat in dirty_chats
                    ],
                )
            if work_chats:
                db.exec_driver_sql(
                    "INSERT OR IGNORE INTO work_chats (work, chat) VALUES (?, ?)",
                    list(work_chats),
                )
            db.exec_driver_sql(
                "INSERT OR REPLACE INTO cursors (source, inode, extent, tail, unsupported) "
                "VALUES ('sessions', ?, ?, ?, ?)",
                (
                    inode,
                    offset,
                    _tail(handle, offset),
                    json.dumps(sorted(unsupported.versions)) if unsupported.versions else None,
                ),
            )

    def _warn_unsupported_sessions(self, db: Connection) -> None:
        """Every indexed read repeats the warning for rows the cursor skipped earlier."""
        stored = db.execute(
            select(CURSORS.c.unsupported).where(CURSORS.c.source == "sessions")
        ).scalar()
        if stored:
            UnsupportedSessionRecords(set(json.loads(stored))).warn(self.root / "sessions.jsonl")

    def _project(self, db: Connection, source: HistorySource) -> bool:
        if source.kind == "spawn":
            return self._spawn(db, source.key)
        self._sessions(db)
        return False

    def _drain(
        self,
        db: Connection,
        target: tuple[DirtySource, ...],
        deadline: float,
    ) -> tuple[list[DirtySource], list[str], list[str], bool]:
        changes = self.changes
        acknowledged: list[DirtySource] = []
        pending: list[str] = []
        active: list[str] = []
        busy = False
        for marker in target:
            if marker.source.kind == "sessions":
                try:
                    with lock_file(marker.source.lock_path(self.root), timeout=0):
                        # Only a lock owner may capture a token for acknowledgement.
                        current = DirtySource.model_validate_json(
                            (changes.directory / marker.source.name).read_bytes()
                        )
                        self._sessions(db)
                        acknowledged.append(current)
                except FileLockTimeout:
                    # The append-only journal is safe to read through its committed
                    # extent. Keep the marker so acknowledgement cannot race its writer.
                    self._sessions(db)
                continue
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                pending.append(_source_label(marker.source))
                continue
            try:
                with lock_file(marker.source.lock_path(self.root), timeout=remaining):
                    # Capture the current token under the source lock; it may be newer.
                    current = DirtySource.model_validate_json(
                        (changes.directory / marker.source.name).read_bytes()
                    )
                    provisional = self._project(db, marker.source)
                    if provisional:
                        active.append(marker.source.key)
                    else:
                        acknowledged.append(current)
            except FileLockTimeout:
                busy = True
                pending.append(_source_label(marker.source))
        db.commit()
        return acknowledged, pending, active, busy

    def _reread_unmarked(
        self,
        db: Connection,
        target: tuple[DirtySource, ...],
        deadline: float,
    ) -> tuple[list[str], list[str]]:
        # Older runners can still write or reopen terminal rows without marking this schema's queue.
        marked = {marker.source.name for marker in target}
        spawns_dir_str = os.fspath(self.root / "spawns")
        active_sources: list[HistorySource] = []
        stale_terminal_sources: list[HistorySource] = []
        for local_id, is_active, stored_stamp in db.execute(
            select(RECORDS.c.local_id, RECORDS.c.active, RECORDS.c.state_stamp).where(
                RECORDS.c.local_id.is_not(None)
            )
        ):
            if not local_id:
                continue
            source = HistorySource(kind="spawn", key=local_id)
            if source.name in marked:
                continue
            if is_active:
                active_sources.append(source)
            elif (
                not stored_stamp or self._state_file_stamp(spawns_dir_str, local_id) != stored_stamp
            ):
                stale_terminal_sources.append(source)
        active: list[str] = self._discover_new_spawns(db, marked)
        pending: list[str] = []
        sessions_source = HistorySource(kind="sessions")
        if sessions_source.name not in marked:
            self._sessions(db)
        for source in active_sources:
            try:
                with lock_file(source.lock_path(self.root), timeout=0):
                    if self._spawn(db, source.key):
                        active.append(source.key)
            except FileLockTimeout:
                continue
        for source in stale_terminal_sources:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                pending.append(_source_label(source))
                continue
            try:
                with lock_file(source.lock_path(self.root), timeout=remaining):
                    if self._spawn(db, source.key):
                        active.append(source.key)
            except FileLockTimeout:
                pending.append(_source_label(source))
        db.commit()
        return active, pending

    def _discover_new_spawns(self, db: Connection, marked: set[str]) -> list[str]:
        # Spawns written by builds on another schema never mark this queue. Publishing a
        # spawn directory renames it into ``spawns/``, which changes that directory's time.
        spawns_dir = self.root / "spawns"
        stamp = self._spawns_dir_stamp()  # Before listing: a later publish re-lists.
        remembered = db.exec_driver_sql(
            "SELECT extent FROM cursors WHERE source = ?", (SPAWNS_DIR_CURSOR,)
        ).first()
        if stamp is not None and remembered is not None and remembered[0] == stamp:
            return []
        try:
            names = os.listdir(spawns_dir)
        except FileNotFoundError:
            return []
        held = {
            local_id
            for (local_id,) in db.exec_driver_sql("SELECT local_id FROM records")
            if local_id
        }
        active: list[str] = []
        skipped = False
        for key in sorted(names):
            if not is_spawn_id(key) or key in held:
                continue
            if not (spawns_dir / key / "state.json").is_file():
                continue
            source = HistorySource(kind="spawn", key=key)
            if source.name in marked:  # The marker drain projects it.
                continue
            try:
                with lock_file(source.lock_path(self.root), timeout=0):
                    if self._spawn(db, key):
                        active.append(key)
            except FileLockTimeout:
                skipped = True
        if stamp is not None and not skipped:
            self._write_spawns_dir_cursor(db, stamp)
        db.commit()
        return active

    def _spawns_dir_stamp(self) -> int | None:
        """The directory's time in ns, or None when it is missing or too recent to remember."""
        try:
            changed_at = (self.root / "spawns").stat().st_mtime_ns
        except FileNotFoundError:
            return None
        if time.time_ns() - changed_at < _TIMESTAMP_RESOLUTION_NS:
            return None
        return changed_at

    @staticmethod
    def _write_spawns_dir_cursor(db: Connection, changed_at: int) -> None:
        db.exec_driver_sql(
            "INSERT OR REPLACE INTO cursors (source, inode, extent, tail, unsupported) "
            "VALUES (?, NULL, ?, NULL, NULL)",
            (SPAWNS_DIR_CURSOR, changed_at),
        )

    def _rebuild_locked(
        self, *, reset: bool, deadline: float
    ) -> tuple[IndexCoverage, list[DirtySource]]:
        """Project and publish while the caller owns catchup and root mutation gates."""
        changes = self.changes
        if reset:
            # Full quiescent scan replaces unknown coordination; locks are never removed.
            with lock_file(changes.marker_lock, timeout=_remaining(deadline)):
                atomic_write_text(
                    changes.directory / "GENERATION", str(uuid4()), permissions=PRIVATE_FILE_MODE
                )
                for path in changes.directory.glob("*.json"):
                    path.unlink()
        generation, _ = changes.capture(timeout=_remaining(deadline))
        self.directory.mkdir(parents=True, exist_ok=True)
        stage = self.stage
        for suffix in ("", "-journal"):
            Path(str(stage) + suffix).unlink(missing_ok=True)
        try:
            build = str(uuid4())
            with _connect(stage, fresh=True, timeout=_remaining(deadline)) as db:
                INDEX_SCHEMA.create_all(db)
                db.execute(
                    insert(META).values(version=SCHEMA_VERSION, generation=generation, build=build)
                )
                stamp = self._spawns_dir_stamp()  # Before the scan: later publishes re-list.
                scanned = scan_spawn_ids(self.root / "spawns")
                for key in scanned:
                    with _source_lock(
                        HistorySource(kind="spawn", key=key).lock_path(self.root), deadline
                    ):
                        self._spawn(db, key)
                if stamp is not None:
                    self._write_spawns_dir_cursor(db, stamp)
                sessions_source = HistorySource(kind="sessions")
                with _source_lock(sessions_source.lock_path(self.root), deadline):
                    self._project(db, sessions_source)
                _, target = changes.capture(timeout=_remaining(deadline))
                acknowledged, pending, active, busy = self._drain(db, target, deadline)
                if pending:
                    if busy:
                        raise FileLockTimeout("History sources are busy")
                    raise TimeoutError("History rebuild exhausted its remaining budget")
                db.execute(text("ANALYZE"))
                db.commit()
                self._warn_unsupported_sessions(db)
            with stage.open("rb") as staged:
                os.fsync(staged.fileno())
            # The root gate is already held: ordinary readers must never take it
            # while holding a database gate. Catchup/rebuild share catchup.lock.
            with lock_file(self.database_lock, timeout=_remaining(deadline)):
                if self.path.exists():
                    try:
                        with _connect(self.path, timeout=_remaining(deadline)) as old:
                            checkpoint = old.execute(text("PRAGMA wal_checkpoint(TRUNCATE)")).one()
                            if checkpoint[0]:
                                raise FileLockTimeout("Readers still own the old WAL")
                    except sqlite3.DatabaseError as exc:
                        # Only confirmed corruption is repairable here. Busy, I/O,
                        # permission and disk-full errors must leave the index alone.
                        code = getattr(exc, "sqlite_errorcode", 0) & 0xFF
                        if code not in {sqlite3.SQLITE_CORRUPT, sqlite3.SQLITE_NOTADB}:
                            raise
                        preserved = self.directory / f"corrupt-{uuid4().hex}.sqlite3"
                        for suffix in ("", "-wal", "-shm"):
                            damaged = Path(str(self.path) + suffix)
                            if damaged.exists():
                                os.replace(damaged, Path(str(preserved) + suffix))
                        fsync_directory(self.directory)
                os.replace(stage, self.path)
                fsync_directory(self.directory)
        except BaseException:
            # Rename consumes the stage; successful publication needs no cleanup.
            # Failed cleanup must not hide the original error or latch cancellation.
            for suffix in ("", "-journal"):
                try:
                    Path(str(stage) + suffix).unlink(missing_ok=True)
                except OSError:
                    logger.warning("Could not remove unpublished history index staging file")
            raise
        return IndexCoverage(
            generation, build, True, activity_provisional=tuple(active)
        ), acknowledged

    def _clear_initialization_failure(self) -> tuple[str, ...]:
        """Called under catchup ownership when initialization may safely retry."""
        try:
            self.failure_path.unlink()
            fsync_directory(self.root)
        except FileNotFoundError:
            pass
        except OSError:
            warnings = (
                "Index published, but its initialization-failure marker could not be cleared.",
            )
            logger.warning(warnings[0])
            return warnings
        return ()

    def clear_authority_failure(self, *, timeout: float = 5.0) -> tuple[str, ...]:
        # An initializer might still publish a failure based on pre-repair authority.
        with lock_file(self.catchup_lock, timeout=timeout):
            try:
                failure = _InitializationFailure.model_validate_json(self.failure_path.read_bytes())
            except FileNotFoundError:
                return ()
            except ValueError:
                return ()
            if failure.code != "authority":
                return ()
            return self._clear_initialization_failure()

    def _finish_rebuild(
        self, coverage: IndexCoverage, acknowledged: list[DirtySource]
    ) -> IndexCoverage:
        # Publication has committed. Failures here must never latch initialization failure.
        warnings = self._clear_initialization_failure()
        for marker in acknowledged:
            self.changes.acknowledge(marker)
        return IndexCoverage(
            coverage.generation,
            coverage.build,
            True,
            activity_provisional=coverage.activity_provisional,
            warnings=warnings,
        )

    def rebuild(
        self, *, reset: bool = False, timeout: float = INITIALIZATION_TIMEOUT
    ) -> IndexCoverage:
        deadline = time.monotonic() + timeout
        with (
            lock_file(self.catchup_lock, timeout=_remaining(deadline)),
            lock_file(
                self.changes.mutation_lock,
                mode="exclusive" if reset else "shared",
                timeout=_remaining(deadline),
            ),
        ):
            coverage, acknowledged = self._rebuild_locked(reset=reset, deadline=deadline)
            return self._finish_rebuild(coverage, acknowledged)

    @property
    def failure_path(self) -> Path:
        return self.root / f"{versioned('history-index-init-failure', self.namespace)}.json"

    def classify(self, *, deadline: float) -> IndexStatus:
        """Read schema/identity only; never create SQLite or alter its journal mode."""
        with lock_file(self.database_lock, mode="shared", timeout=_remaining(deadline)):
            if not self.path.exists():
                return IndexStatus("absent")
            try:
                with _connect(self.path, timeout=_remaining(deadline), readonly=True) as db:
                    row = db.execute(
                        select(META.c.version, META.c.generation, META.c.build)
                    ).first()
                    if row is None or not isinstance(row[0], int):
                        return IndexStatus("corrupt", reason="Missing or invalid index metadata")
                    version, generation, build = row
                    if version == SCHEMA_VERSION:
                        return IndexStatus("current", version, generation, build)
                    # Only this schema writes this file; anything else is a foreign copy.
                    reason = f"Index schema {version} does not match {self.path.name}."
                    return IndexStatus("incompatible", version, generation, build, reason)
            except sqlite3.DatabaseError as exc:
                code = getattr(exc, "sqlite_errorcode", 0) & 0xFF
                if code not in {
                    sqlite3.SQLITE_CORRUPT,
                    sqlite3.SQLITE_NOTADB,
                    sqlite3.SQLITE_ERROR,
                }:
                    raise
                return IndexStatus("corrupt", reason="Unreadable index schema; rebuild required")

    def _failure_reason(self, generation: str | None) -> str | None:
        try:
            with self.failure_path.open("rb") as handle:
                data = handle.read(16 * 1024 + 1)
        except FileNotFoundError:
            return None
        try:
            if len(data) > 16 * 1024:
                raise ValueError("Oversized failure marker")
            failure = _InitializationFailure.model_validate_json(data)
        except ValueError:
            return "Corrupt initialization-failure marker"
        if failure.target_schema != SCHEMA_VERSION:
            return None
        if generation is not None and failure.generation not in {None, generation}:
            return None
        if failure.code == "authority" and self._quarantine_is_newer_format(failure.reason):
            return None  # An older build latched this; this build skips such rows.
        return failure.reason

    @staticmethod
    def _quarantine_is_newer_format(reason: str) -> bool:
        prefix = "Spawn state quarantined: "
        if not reason.startswith(prefix):
            return False
        path = Path(reason.removeprefix(prefix))
        if path.name != "state.json":
            return False
        try:
            read_state(path.parent.parent, path.parent.name, include_prompt=False)
        except SpawnStateNewer:
            return True
        except SpawnStateQuarantined:
            return False
        return False

    @staticmethod
    def _initialization_error(reason: str, *, persisted: bool = True) -> HistoryIndexIncomplete:
        suppression = (
            "Automatic initialization will not retry for this index generation."
            if persisted
            else "Could not persist failure suppression; automatic retries may recur."
        )
        return HistoryIndexIncomplete(
            f"History index initialization failed: {reason}. {suppression} "
            f"Run: {_rebuild_command()}"
        )

    def _check_current(self, status: IndexStatus) -> None:
        if status.baseline != "current":
            raise HistoryIndexIncomplete(
                f"History index is {status.baseline}; initialization/rebuild required. "
                f"Run: {_rebuild_command()}"
            )
        if status.generation != self.changes.read_generation():
            raise HistoryCoordinationError(
                "History baseline generation mismatch; run session index rebuild --reset"
            )

    def inspect(self, *, deadline: float | None = None) -> IndexStatus:
        deadline = time.monotonic() + QUERY_TIMEOUT if deadline is None else deadline
        status = self.classify(deadline=deadline)
        generation, _ = self.changes.inspect(timeout=_remaining(deadline))
        if status.baseline == "current":
            self._check_current(status)
        elif status.baseline == "absent" and (reason := self._failure_reason(generation)):
            return IndexStatus(
                "failed",
                status.schema,
                generation,
                reason=str(self._initialization_error(reason)),
            )
        return status

    def initialize(self, *, deadline: float) -> IndexCoverage | None:
        """Explicit automatic-init phase; a corpus can share its deadline across roots."""
        changes = self.changes
        with (
            lock_file(self.catchup_lock, timeout=_remaining(deadline)),
            lock_file(changes.mutation_lock, mode="shared", timeout=_remaining(deadline)),
        ):
            status = self.classify(deadline=deadline)
            if status.baseline == "current":
                self._check_current(status)
                return None
            if status.baseline != "absent":
                self._check_current(status)
            generation = changes.read_generation()
            if reason := self._failure_reason(generation):
                raise self._initialization_error(reason)
            # Initialize absent coordination only under the normal protected gate.
            try:
                generation, _ = changes.capture(timeout=_remaining(deadline))
                coverage, acknowledged = self._rebuild_locked(reset=False, deadline=deadline)
            except (FileLockTimeout, HistoryCoordinationError):
                raise
            except (OSError, ValueError, sqlite3.Error) as exc:
                if isinstance(exc, sqlite3.Error) and _is_contention(exc):
                    raise
                if isinstance(exc, TimeoutError):
                    code, reason = (
                        "timeout",
                        "Metadata build exhausted its remaining initialization budget",
                    )
                elif isinstance(exc, OSError):
                    code, reason = "io", f"Metadata I/O failure ({type(exc).__name__})"
                elif isinstance(exc, sqlite3.Error):
                    code, reason = "sqlite", "SQLite metadata projection failed"
                elif isinstance(exc, SpawnStateQuarantined):
                    code = "authority"
                    reason = str(exc).splitlines()[0][:1024]
                else:
                    code, reason = "authority", "Invalid authoritative history metadata"
                failure = _InitializationFailure(
                    target_schema=SCHEMA_VERSION,
                    generation=generation,
                    code=code,
                    reason=reason,
                    failed_at=datetime.now(UTC).isoformat(),
                )
                try:
                    atomic_write_text(
                        self.failure_path,
                        failure.model_dump_json() + "\n",
                        permissions=PRIVATE_FILE_MODE,
                    )
                except OSError:
                    raise self._initialization_error(reason, persisted=False) from exc
                raise self._initialization_error(reason) from exc
            return self._finish_rebuild(coverage, acknowledged)

    def _ensure_baseline(self) -> None:
        """Build an absent index with its own sticky initialization budget."""
        with self._translate_index_errors():
            if not self.path.exists():
                self.initialize(deadline=time.monotonic() + INITIALIZATION_TIMEOUT)

    @contextmanager
    def _translate_sqlite_errors(self) -> Generator[None]:
        """Translate SQLite errors from an open connection without relabeling caller errors."""
        try:
            yield
        except sqlite3.Error as exc:
            if _is_contention(exc):
                raise self._busy_error(self._pending_source_names()) from exc
            raise HistoryIndexIncomplete(f"History index SQLite error: {exc}") from exc

    @contextmanager
    def _translate_index_errors(self) -> Generator[None]:
        """Translate index, SQLite, lock, I/O, coordination, and validation errors."""
        try:
            yield
        except HistoryIndexIncomplete:
            raise
        except FileLockTimeout as exc:
            gate = self._lock_timeout_gate(exc)
            names = (gate,) if gate else self._pending_source_names()
            raise self._busy_error(names) from exc
        except TimeoutError as exc:
            raise self._deadline_error(self._pending_source_names()) from exc
        except sqlite3.Error as exc:
            if _is_contention(exc):
                raise self._busy_error(self._pending_source_names()) from exc
            raise HistoryIndexIncomplete(f"History index SQLite error: {exc}") from exc
        except (OSError, HistoryCoordinationError, ValueError) as exc:
            raise HistoryIndexIncomplete(str(exc)) from exc

    def _current_catch_up(self, deadline: float) -> IndexCoverage:
        """One attempt; a non-current baseline fails closed instead of retrying."""
        self._check_current(self.classify(deadline=deadline))
        return self._catch_up(deadline)

    def catch_up(self, *, timeout: float | None = None) -> IndexCoverage:
        """Best-effort refresh; may be incomplete or raise ``HistoryIndexIncomplete``."""
        self._ensure_baseline()
        deadline = time.monotonic() + (QUERY_TIMEOUT if timeout is None else timeout)
        with self._translate_index_errors():
            return self._current_catch_up(deadline)

    def _catch_up(self, deadline: float) -> IndexCoverage:
        changes = self.changes
        with (
            lock_file(self.catchup_lock, timeout=_remaining(deadline)),
            lock_file(changes.mutation_lock, mode="shared", timeout=_remaining(deadline)),
            lock_file(self.database_lock, mode="shared", timeout=_remaining(deadline)),
        ):
            generation, target = changes.inspect(timeout=_remaining(deadline))
            if generation is None or not self.path.exists():
                raise self._busy_error(self._pending_source_names())
            with _connect(self.path, timeout=_remaining(deadline)) as db:
                meta = db.execute(select(META)).mappings().first()
                if meta is None or meta["generation"] != generation:
                    raise HistoryCoordinationError(
                        "History baseline generation mismatch; run session index rebuild --reset"
                    )
                if meta["version"] != SCHEMA_VERSION:
                    raise self._busy_error(self._pending_source_names())
                warnings = self._clear_initialization_failure()
                acknowledged, pending, active, _ = self._drain(db, target, deadline)
                unmarked_active, unmarked_pending = self._reread_unmarked(db, target, deadline)
                active += unmarked_active
                pending += unmarked_pending
                for marker in acknowledged:
                    changes.acknowledge(marker)
                self._warn_unsupported_sessions(db)
                return IndexCoverage(
                    generation, meta["build"], not pending, tuple(pending), tuple(active), warnings
                )

    def _pending_source_names(self) -> tuple[str, ...]:
        try:
            _, pending = self.changes.inspect(timeout=0)
        except (FileLockTimeout, OSError, HistoryCoordinationError):
            return ()
        return tuple(
            _source_label(marker.source) for marker in pending if marker.source.kind != "sessions"
        )

    @staticmethod
    def _source_names(sources: tuple[str, ...]) -> str:
        ordered = tuple(dict.fromkeys(sources))
        return ", ".join(ordered) if ordered else "history index coordination"

    def _lock_timeout_gate(self, exc: FileLockTimeout) -> str | None:
        if exc.path is None:
            return None
        path = exc.path.resolve()
        changes = self.changes
        gates = {
            self.catchup_lock.resolve(): "history index catch-up gate",
            changes.mutation_lock.resolve(): "history mutation gate",
            self.database_lock.resolve(): "history index database gate",
            changes.marker_lock.resolve(): "history marker gate",
            (self.root / "sessions.jsonl.flock").resolve(): "session writer gate",
        }
        if gate := gates.get(path):
            return gate
        if path.parent == (self.root / "locks" / "spawns").resolve():
            return "spawn source gate"
        return None

    def _busy_error(self, names: tuple[str, ...]) -> HistoryIndexBusy:
        formatted = self._source_names(names)
        return HistoryIndexBusy(
            f"History index is busy ({formatted}); another Meridian process holds it. "
            "Retry the command."
        )

    def _deadline_error(self, names: tuple[str, ...]) -> HistoryIndexBusy:
        formatted = self._source_names(names)
        return HistoryIndexBusy(
            "History index read did not obtain complete coverage before its deadline "
            f"({formatted}). Retry the command."
        )

    def _catch_up_for_query(self, deadline: float | None) -> float:
        self._ensure_baseline()
        resolved_deadline = time.monotonic() + QUERY_TIMEOUT if deadline is None else deadline
        with self._translate_index_errors():
            coverage = self._current_catch_up(resolved_deadline)
            if not coverage.complete:
                raise self._deadline_error(coverage.pending)
        return resolved_deadline

    @contextmanager
    def query(self, *, deadline: float | None = None) -> Generator[Connection]:
        resolved_deadline = self._catch_up_for_query(deadline)
        with self._translate_sqlite_errors(), ExitStack() as stack:
            with self._translate_index_errors():
                stack.enter_context(
                    lock_file(
                        self.database_lock, mode="shared", timeout=_remaining(resolved_deadline)
                    )
                )
                db = stack.enter_context(_connect(self.path, timeout=_remaining(resolved_deadline)))
            yield db

    @contextmanager
    def _snapshot(self, deadline: float | None) -> Generator[Connection]:
        resolved_deadline = time.monotonic() + QUERY_TIMEOUT if deadline is None else deadline
        with self._translate_sqlite_errors(), ExitStack() as stack:
            with self._translate_index_errors():
                stack.enter_context(
                    lock_file(
                        self.database_lock, mode="shared", timeout=_remaining(resolved_deadline)
                    )
                )
                db = stack.enter_context(
                    _connect(self.path, timeout=_remaining(resolved_deadline), readonly=True)
                )
            yield db

    @contextmanager
    def _current_session_snapshot(self) -> Generator[Connection]:
        """Use the cached fold only if it covers the current journal, without waiting."""
        with self._translate_sqlite_errors(), ExitStack() as stack:
            with self._translate_index_errors():
                path = self.root / "sessions.jsonl"
                if not self.path.is_file():
                    raise HistoryIndexIncomplete("No session projection")
                stack.enter_context(
                    lock_file(self.database_lock, mode="shared", timeout=0, read_only_existing=True)
                )
                db = stack.enter_context(_connect(self.path, timeout=0, readonly=True))
                handle = stack.enter_context(path.open("rb"))
                # The result and its cursor must come from the same SQLite snapshot.
                db.exec_driver_sql("BEGIN")
                cursor = (
                    db.execute(
                        select(CURSORS).where(
                            CURSORS.c.source == "sessions",
                            exists().where(
                                META.c.version == SCHEMA_VERSION,
                                META.c.generation == self.changes.read_generation(),
                            ),
                        )
                    )
                    .mappings()
                    .first()
                )
                stat = os.fstat(handle.fileno())
                if (
                    cursor is None
                    or cursor["unsupported"]
                    or cursor["inode"] != f"{stat.st_dev}:{stat.st_ino}"
                    or cursor["extent"] != stat.st_size
                    or cursor["tail"] != _tail(handle, stat.st_size)
                ):
                    raise HistoryIndexIncomplete("Session projection does not cover the journal")
            yield db

    @contextmanager
    def snapshot(self, *, deadline: float | None = None) -> Generator[HistorySnapshot]:
        """Catch up once and hold one read-only SQLite transaction across multiple queries."""
        resolved_deadline = self._catch_up_for_query(deadline)
        with self._snapshot(resolved_deadline) as db:
            db.exec_driver_sql("BEGIN")
            yield HistorySnapshot(db)

    def spawns(
        self,
        *,
        oldest_first: bool = False,
        deadline: float | None = None,
        **filters: str | set[str] | None,
    ) -> tuple[SpawnRecord, ...]:
        with self.query(deadline=deadline) as db:
            return _spawns_on(db, oldest_first=oldest_first, **filters)

    def spawn_links(self, *, deadline: float | None = None) -> tuple[SpawnLink, ...]:
        """Every spawn's link. A whole project's tree costs a fraction of
        validating each record, so a tree view loads records only for what it shows."""
        stmt = select(
            RECORDS.c.local_id, RECORDS.c.parent, RECORDS.c.kind, RECORDS.c.work, RECORDS.c.started
        )
        with self.query(deadline=deadline) as db:
            return tuple(SpawnLink(*row) for row in db.execute(stmt))

    def owed_launches(
        self, parent_ids: set[str], *, deadline: float | None = None
    ) -> tuple[tuple[str, int], ...]:
        with self.query(deadline=deadline) as db:
            return _owed_launches_on(db, parent_ids)

    def descendant_projection(
        self,
        root_spawn_ids: Sequence[str],
        *,
        active_only: bool = False,
        deadline: float | None = None,
    ) -> tuple[tuple[str, str | None], ...]:
        with self.query(deadline=deadline) as db:
            return _descendant_projection_on(db, root_spawn_ids, active_only=active_only)

    def work_chat_ids(self, work_id: str, *, deadline: float | None = None) -> set[str]:
        with self.query(deadline=deadline) as db:
            return {
                row[0]
                for row in db.execute(
                    select(WORK_CHATS.c.chat)
                    .where(WORK_CHATS.c.work == work_id)
                    .union(select(RECORDS.c.chat).where(RECORDS.c.work == work_id))
                )
                if row[0]
            }

    def active_work_chat_ids(self, work_id: str, *, deadline: float | None = None) -> set[str]:
        # work_chats records attachment updates, not a work ID carried by a start.
        row = SESSION_CHATS.c.record_json
        stmt = select(SESSION_CHATS.c.chat).where(
            func.json_extract(row, "$.stopped_at").is_(None),
            func.json_extract(row, "$.active_work_id") == work_id,
        )
        with self.query(deadline=deadline) as db:
            return set(db.scalars(stmt))

    def recent_sessions(
        self,
        *,
        limit: int,
        sort: Literal["updated", "created"] = "updated",
        chat_ids: set[str] | None = None,
        exclude_chat_ids: set[str] | None = None,
        query: str = "",
    ) -> BrowsePage:
        newer = SESSIONS.alias("newer")

        def created(json: ColumnElement[str]) -> ColumnElement[str]:
            return func.coalesce(
                func.nullif(func.json_extract(json, "$.created_at"), ""),
                func.json_extract(json, "$.started_at"),
            )

        browse = (
            select(
                SESSIONS.c.record_json,
                func.json_extract(SESSIONS.c.record_json, "$.chat_id").label("chat"),
                SESSIONS.c.activity,
                created(SESSIONS.c.record_json).label("created"),
                func.cast(func.substr(SESSIONS.c.chat, 2), Integer).label("tie"),
            )
            .where(
                SESSIONS.c.kind == "primary",
                ~exists().where(
                    newer.c.chat == SESSIONS.c.chat, newer.c.ordinal > SESSIONS.c.ordinal
                ),
            )
            .cte("browse")
        )
        if chat_ids is not None:
            browse = select(browse).where(browse.c.chat.in_(sorted(chat_ids))).cte("addressed")
        elif exclude_chat_ids:
            browse = (
                select(browse).where(browse.c.chat.not_in(sorted(exclude_chat_ids))).cte("scoped")
            )
        needle = query.strip().lower()
        if needle:
            match = _metadata_match(
                browse.c.chat, browse.c.record_json, browse.c.record_json, needle
            )
            browse = select(browse).where(match).cte("matched")
        with self.query() as db:
            total = db.execute(select(func.count()).select_from(browse)).scalar() or 0
            rows = db.execute(
                select(browse.c.record_json)
                .order_by(
                    *(
                        (browse.c.activity.desc(), browse.c.tie.desc())
                        if sort == "updated"
                        else (func.julianday(browse.c.created).desc(), browse.c.tie.desc())
                    )
                )
                .limit(limit)
            )
            return BrowsePage(
                [SessionRecord.model_validate_json(record_json) for (record_json,) in rows],
                total,
            )

    def last_executed_models(
        self,
        identities: set[tuple[str, str]],
        *,
        deadline: float | None = None,
        catch_up: bool = True,
    ) -> dict[tuple[str, str], str]:
        if not identities:
            return {}
        with self.query(deadline=deadline) if catch_up else self._current_session_snapshot() as db:
            return {
                (row[0], row[1]): row[2]
                for row in db.execute(
                    select(MODEL_OBSERVATIONS).where(
                        tuple_(MODEL_OBSERVATIONS.c.harness, MODEL_OBSERVATIONS.c.session).in_(
                            sorted(identities)
                        )
                    )
                )
            }

    def spawn_ids_for_chats(
        self,
        chat_ids: Collection[str],
        *,
        deadline: float | None = None,
    ) -> set[str]:
        selected = sorted({chat_id.strip() for chat_id in chat_ids if chat_id.strip()})
        if not selected:
            return set()
        # Only a known terminal row for another chat whose state.json stamp still matches
        # what was projected can be excluded. A writer on another schema may publish a new
        # loose ID, reopen a terminal row, or still be binding an active row's entry chat.
        excluded = select(RECORDS.c.local_id, RECORDS.c.state_stamp).where(
            RECORDS.c.active == 0,
            or_(RECORDS.c.chat.is_(None), RECORDS.c.chat.not_in(selected)),
        )
        spawns_dir = self.root / "spawns"
        spawns_dir_str = os.fspath(spawns_dir)
        with self.query(deadline=deadline) as db:
            with os.scandir(spawns_dir) as entries:
                loose = {entry.name for entry in entries if entry.is_dir()}
            for local_id, stored_stamp in db.execute(excluded):
                if (
                    local_id
                    and local_id in loose
                    and stored_stamp
                    and self._state_file_stamp(spawns_dir_str, local_id) == stored_stamp
                ):
                    loose.discard(local_id)
            return loose

    def lineage_edges(self, chat_id: str) -> list[tuple[str, str, str]]:
        # Traverse both directions in SQLite, including multiple context parents.
        with self.query() as db:
            return [
                tuple(row)
                for row in db.exec_driver_sql(
                    "WITH RECURSIVE edges AS (SELECT * FROM session_lineage AS edge "
                    "WHERE NOT EXISTS (SELECT 1 FROM session_chats "
                    "WHERE chat = edge.parent AND json_extract(record_json, '$.kind') = 'spawn')), "
                    "tree(chat) AS (SELECT ? UNION "
                    "SELECT parent FROM edges JOIN tree ON child = chat UNION "
                    "SELECT child FROM edges JOIN tree ON parent = chat) "
                    "SELECT child, kind, parent FROM edges "
                    "WHERE child IN tree ORDER BY child, kind",
                    (chat_id,),
                )
            ]

    def sessions(
        self,
        *,
        limit: int | None = None,
        chat_ids: set[str] | None = None,
        deadline: float | None = None,
        catch_up: bool = True,
    ) -> list[SessionRecord]:
        if chat_ids is not None and not chat_ids:
            return []
        if limit is not None and limit <= 0:
            raise ValueError("Session limit must be positive")
        with self.query(deadline=deadline) if catch_up else self._current_session_snapshot() as db:
            return _sessions_on(db, limit=limit, chat_ids=chat_ids)

    def chat_generations(
        self,
        chat_id: str,
        *,
        deadline: float | None = None,
        catch_up: bool = True,
    ) -> tuple[SessionRecord, ...]:
        normalized = chat_id.strip()
        if not normalized:
            return ()
        with self.query(deadline=deadline) if catch_up else self._current_session_snapshot() as db:
            return _chat_generations_on(db, normalized)

    def native_bindings(
        self, *, deadline: float | None = None, catch_up: bool = True
    ) -> NativeBindings:
        """Each native session's chats, newest first, read without parsing whole records.

        Without ``catch_up`` this reads the index as it stands and writes nothing, so a status
        read leaves pending sources pending and never waits on catch-up.
        """

        def field(name: str) -> ColumnElement[str]:
            return func.json_extract(SESSION_CHATS.c.record_json, f"$.{name}")

        stmt = select(
            SESSION_CHATS.c.chat,
            field("harness"),
            field("native_store"),
            field("harness_session_id"),
            field("started_at"),
        ).order_by(field("started_at").desc(), SESSION_CHATS.c.ordinal.desc())
        chats: dict[NativeKey, list[str]] = {}
        started_ns: dict[NativeKey, int] = {}
        with self.query(deadline=deadline) if catch_up else self._snapshot(deadline) as db:
            for chat, harness, store, session_id, started in db.execute(stmt):
                if (key := NativeKeyFields(harness, store, session_id).complete()) is not None:
                    if key not in chats:
                        # A missing or malformed start time sorts last instead of failing the read.
                        try:
                            started_ns[key] = int(datetime.fromisoformat(started).timestamp() * 1e9)
                        except ValueError:
                            started_ns[key] = 0
                    chats.setdefault(key, []).append(chat)
        return NativeBindings({key: tuple(aliases) for key, aliases in chats.items()}, started_ns)


def _spawns_on(
    db: Connection,
    *,
    oldest_first: bool = False,
    **filters: str | set[str] | None,
) -> tuple[SpawnRecord, ...]:
    columns = {
        "owner_chat_id": RECORDS.c.owner,
        "parent_id": RECORDS.c.parent,
        "work_id": RECORDS.c.work,
        "status": RECORDS.c.status,
        "spawn_id": RECORDS.c.local_id,
        "kind": RECORDS.c.kind,
    }
    conditions: list[ColumnElement[bool]] = []
    for key, value in filters.items():
        if key not in columns:
            raise ValueError(f"Unknown history filter: {key}")
        column = columns[key]
        if isinstance(value, set):
            conditions.append(column.in_(sorted(value)))
        elif value is not None:
            conditions.append(column == value)
    stmt = select(RECORDS.c.record_json).where(*conditions)
    stmt = (
        stmt.order_by(RECORDS.c.activity, RECORDS.c.history_id)
        if oldest_first
        else stmt.order_by(RECORDS.c.started.desc(), RECORDS.c.local_id.desc())
    )
    return tuple(SpawnRecord.model_validate_json(row[0]) for row in db.execute(stmt))


def _sessions_on(
    db: Connection,
    *,
    limit: int | None = None,
    chat_ids: set[str] | None = None,
) -> list[SessionRecord]:
    if chat_ids is not None and not chat_ids:
        return []
    stmt = select(SESSION_CHATS.c.record_json)
    if chat_ids is not None:
        stmt = stmt.where(SESSION_CHATS.c.chat.in_(sorted(chat_ids)))
    stmt = stmt.order_by(SESSION_CHATS.c.ordinal.desc())
    if limit is not None:
        if limit <= 0:
            raise ValueError("Session limit must be positive")
        stmt = stmt.limit(limit)
    return [SessionRecord.model_validate_json(row[0]) for row in db.execute(stmt)]


def _chat_generations_on(db: Connection, chat_id: str) -> tuple[SessionRecord, ...]:
    stmt = (
        select(SESSIONS.c.record_json)
        .where(SESSIONS.c.chat == chat_id)
        .order_by(SESSIONS.c.ordinal)
    )
    return tuple(SessionRecord.model_validate_json(row[0]) for row in db.execute(stmt))


def _owed_launches_on(db: Connection, parent_ids: set[str]) -> tuple[tuple[str, int], ...]:
    if not parent_ids:
        return ()
    stmt = (
        select(OWED_LAUNCHES.c.local_id, OWED_LAUNCHES.c.n)
        .where(OWED_LAUNCHES.c.parent.in_(sorted(parent_ids)))
        .order_by(OWED_LAUNCHES.c.local_id, OWED_LAUNCHES.c.n)
    )
    return tuple((row[0], row[1]) for row in db.execute(stmt))


def _descendant_projection_on(
    db: Connection,
    root_spawn_ids: Sequence[str],
    *,
    active_only: bool = False,
) -> tuple[tuple[str, str | None], ...]:
    # Traverse inactive ancestors too; callers must re-read lifecycle state from authority.
    statement = text(
        """
        WITH RECURSIVE subtree(local_id, parent, active, path) AS (
            SELECT local_id, parent, active,
                   ',' || local_id || ','
              FROM records
             WHERE parent IN (SELECT value FROM json_each(:roots))
               AND local_id NOT IN (SELECT value FROM json_each(:roots))
            UNION ALL
            SELECT child.local_id, child.parent,
                   child.active,
                   subtree.path || child.local_id || ','
              FROM records AS child
              JOIN subtree ON child.parent = subtree.local_id
             WHERE child.local_id NOT IN (SELECT value FROM json_each(:roots))
               AND instr(subtree.path, ',' || child.local_id || ',') = 0
        )
        SELECT local_id, parent
          FROM subtree
         WHERE :active_only = 0 OR active = 1
         ORDER BY local_id
        """
    )
    return tuple(
        (str(row[0]), str(row[1]) if row[1] is not None else None)
        for row in db.execute(
            statement,
            {"roots": json.dumps(list(root_spawn_ids)), "active_only": active_only},
        )
    )


@dataclass(frozen=True)
class HistorySnapshot:
    """One caught-up read-only SQLite snapshot transaction shared across multiple queries."""

    db: Connection

    def spawns(
        self,
        *,
        oldest_first: bool = False,
        **filters: str | set[str] | None,
    ) -> tuple[SpawnRecord, ...]:
        return _spawns_on(self.db, oldest_first=oldest_first, **filters)

    def sessions(
        self,
        *,
        limit: int | None = None,
        chat_ids: set[str] | None = None,
    ) -> list[SessionRecord]:
        return _sessions_on(self.db, limit=limit, chat_ids=chat_ids)

    def owed_launches(self, parent_ids: set[str]) -> tuple[tuple[str, int], ...]:
        return _owed_launches_on(self.db, parent_ids)

    def descendant_projection(
        self,
        root_spawn_ids: Sequence[str],
        *,
        active_only: bool = False,
    ) -> tuple[tuple[str, str | None], ...]:
        return _descendant_projection_on(self.db, root_spawn_ids, active_only=active_only)


def indexed_chat_generations(
    runtime_root: Path,
    chat_id: str | None,
    *,
    deadline: float | None = None,
    catch_up: bool = True,
) -> tuple[SessionRecord, ...]:
    """Read-only generation list for one chat through the index, falling back to ``sessions.jsonl``.

    Indexed records omit inline ``launch_policy_snapshot`` (keeping ``launch_policy_hash``).
    Never call while holding ``session_writes`` or ``mutation_lock``.
    """
    if chat_id is None or not chat_id.strip():
        return ()
    normalized = chat_id.strip()
    try:
        if not (runtime_root / "sessions.jsonl").exists():
            return ()
        return HistoryIndex(runtime_root).chat_generations(
            normalized, deadline=deadline, catch_up=catch_up
        )
    except HistoryIndexIncomplete:
        return _authoritative_chat_generations(runtime_root, normalized)


def indexed_spawn_scan(
    runtime_root: Path,
    *,
    parent_id: str | None = None,
    work_id: str | None = None,
    statuses: set[str] | None = None,
    deadline: float | None = None,
) -> SpawnScan:
    """Discovery partition; corruption fails coverage rather than omitting a sibling.

    ``statuses`` asks the index for rows in those stored statuses only, so a caller that
    wants the running ones does not load a project's whole history.
    """
    records = HistoryIndex(runtime_root).spawns(
        parent_id=parent_id,
        work_id=work_id,
        status=statuses,
        deadline=deadline,
    )
    return SpawnScan.ordered(records, ())


def indexed_session_records(
    runtime_root: Path,
    chat_ids: Collection[str],
    *,
    deadline: float | None = None,
    catch_up: bool = True,
) -> list[SessionRecord]:
    """Read-only session lookup through the history index, falling back to ``sessions.jsonl``.

    Never call while holding ``session_writes`` or ``mutation_lock``: index catch-up takes
    ``catchup_lock`` outside the mutation gate.
    """
    selected = {chat_id.strip() for chat_id in chat_ids if chat_id.strip()}
    if not selected:
        return []
    try:
        if not (runtime_root / "sessions.jsonl").exists():
            return []
        return HistoryIndex(runtime_root).sessions(
            chat_ids=selected, deadline=deadline, catch_up=catch_up
        )
    except HistoryIndexIncomplete:
        # Catch-up folds the whole project; a malformed unrelated record must not
        # block a keyed read. The authority still reports failures in the selected chats.
        return _authoritative_session_records(runtime_root, selected)


def indexed_chat_record(
    runtime_root: Path,
    chat_id: str | None,
    *,
    deadline: float | None = None,
    catch_up: bool = True,
) -> SessionRecord | None:
    """Read-only single-chat lookup through the history index, falling back to ``sessions.jsonl``.

    Indexed records omit inline ``launch_policy_snapshot`` (keeping ``launch_policy_hash``).
    Never call while holding ``session_writes`` or ``mutation_lock``.
    """
    if chat_id is None:
        return None
    records = indexed_session_records(
        runtime_root, (chat_id,), deadline=deadline, catch_up=catch_up
    )
    return records[0] if records else None


def indexed_spawn_ids_for_chats(
    runtime_root: Path,
    chat_ids: Collection[str],
    *,
    deadline: float | None = None,
) -> set[str] | None:
    """Return candidate loose spawn IDs for ``chat_ids`` from the index, or ``None`` on error.

    Callers that act on the returned spawns must verify each candidate authoritatively on disk
    and fall back to scanning ``spawns/`` when this returns ``None``. Never call while holding
    ``session_writes`` or ``mutation_lock``.
    """
    selected = {chat_id.strip() for chat_id in chat_ids if chat_id.strip()}
    if not selected:
        return set()
    try:
        if not (runtime_root / "spawns").is_dir():
            return set()
        index = HistoryIndex(runtime_root)
        # Never initialize a project-wide index synchronously during shutdown.
        if not index.path.is_file():
            return None
        return index.spawn_ids_for_chats(
            selected, deadline=deadline if deadline is not None else time.monotonic() + 0.05
        )
    except (HistoryIndexIncomplete, OSError):
        return None


def indexed_last_executed_model(
    runtime_root: Path,
    harness: str,
    harness_session_id: str,
    *,
    deadline: float | None = None,
) -> str | None:
    """Read the latest model observation through the index, falling back to ``sessions.jsonl``.

    Never call while holding ``session_writes`` or ``mutation_lock``.
    """
    try:
        if not (runtime_root / "sessions.jsonl").exists():
            return None
        found = HistoryIndex(runtime_root).last_executed_models(
            {(harness, harness_session_id)},
            deadline=deadline,
        )
        return found.get((harness, harness_session_id))
    except HistoryIndexIncomplete:
        return _authoritative_last_executed_model(runtime_root, harness, harness_session_id)
