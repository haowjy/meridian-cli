"""Read-only OpenCode snapshots: freshness witnesses, raw session events, exact turns."""

from __future__ import annotations

import json
import sqlite3
from collections.abc import Generator, Iterable, Iterator
from contextlib import closing, contextmanager
from dataclasses import astuple, dataclass
from pathlib import Path

from meridian.lib.harness.opencode_transcript import (
    connect_readonly,
    db_schema,
    extract_last_assistant_report,
    iter_v1_session_events,
    iter_v2_session_events,
    v2_message_event,
    v2_message_parts,
)
from meridian.lib.state.native_identity import NativeKey


@dataclass(frozen=True)
class OpenCodeV1Witness:
    part_count: int
    part_updated_ms: int | None
    message_count: int
    message_updated_ms: int | None
    session_updated_ms: int

    def encode(self) -> str:
        return json.dumps(("opencode-v1", astuple(self)), separators=(",", ":"))

    @property
    def activity_ns(self) -> int:
        return (
            max(self.session_updated_ms, self.message_updated_ms or 0, self.part_updated_ms or 0)
            * 1_000_000
        )


@dataclass(frozen=True)
class OpenCodeV2Witness:
    message_count: int
    max_seq: int | None
    message_updated_ms: int | None
    session_updated_ms: int

    def encode(self) -> str:
        return json.dumps(("opencode-v2", astuple(self)), separators=(",", ":"))

    @property
    def activity_ns(self) -> int:
        return max(self.session_updated_ms, self.message_updated_ms or 0) * 1_000_000


OpenCodeWitness = OpenCodeV1Witness | OpenCodeV2Witness


def _session_witnesses(
    connection: sqlite3.Connection, session_ids: Iterable[str]
) -> dict[str, OpenCodeWitness]:
    ids = json.dumps(list(session_ids))
    if db_schema(connection) == "sqlite_v2":
        rows = connection.execute(
            "WITH wanted AS (SELECT value AS id FROM json_each(?)), "
            "messages AS (SELECT session_id,count(*) AS n,max(seq) AS seq,"
            "max(time_updated) AS updated FROM session_message "
            "WHERE session_id IN (SELECT id FROM wanted) GROUP BY session_id) "
            "SELECT s.id,coalesce(m.n,0),m.seq,m.updated,s.time_updated "
            "FROM session_v2 s JOIN wanted w ON s.id=w.id "
            "LEFT JOIN messages m ON m.session_id=s.id",
            (ids,),
        )
        return {str(r[0]): OpenCodeV2Witness(*r[1:]) for r in rows}
    rows = connection.execute(
        "WITH wanted AS (SELECT value AS id FROM json_each(?)), "
        "parts AS (SELECT session_id,count(*) AS n,max(time_updated) AS updated "
        "FROM part WHERE session_id IN (SELECT id FROM wanted) GROUP BY session_id), "
        "messages AS (SELECT session_id,count(*) AS n,max(time_updated) AS updated "
        "FROM message WHERE session_id IN (SELECT id FROM wanted) GROUP BY session_id) "
        "SELECT s.id,coalesce(p.n,0),p.updated,coalesce(m.n,0),m.updated,s.time_updated "
        "FROM session s JOIN wanted w ON s.id=w.id "
        "LEFT JOIN parts p ON p.session_id=s.id LEFT JOIN messages m ON m.session_id=s.id",
        (ids,),
    )
    return {str(r[0]): OpenCodeV1Witness(*r[1:]) for r in rows}


def opencode_session_witnesses(
    db_path: Path, session_ids: Iterable[str]
) -> dict[str, OpenCodeWitness]:
    """Grouped existence and freshness check in the recorded DB, never ambient storage."""
    with closing(connect_readonly(db_path)) as connection:
        connection.execute("BEGIN")
        return _session_witnesses(connection, session_ids)


def opencode_turn_since(db_path: Path, since_epoch: float) -> bool | None:
    """Whether any session in the store gained a user or assistant message since ``since_epoch``.

    Not filtered by session: OpenCode's session list lets the user move to another
    session mid-run and no boundary observer reports it. A concurrent OpenCode instance
    can only turn ``False`` into ``True``, which keeps the harmless "Session resumed.".

    ``None`` for the 1.x schema, whose message timestamps are unverified, and when the
    database can't be read: the answer only picks a message, so it must never fail the exit.
    """
    try:
        with closing(connect_readonly(db_path)) as connection:
            if db_schema(connection) != "sqlite_v2":
                return None
            row = connection.execute(
                "SELECT 1 FROM session_message "
                "WHERE type IN ('user','assistant') AND time_created>=? LIMIT 1",
                (int(since_epoch * 1000),),
            ).fetchone()
            return row is not None
    except (OSError, sqlite3.Error):
        return None


@contextmanager
def read_opencode_snapshot(
    db_path: Path, session_id: str
) -> Generator[tuple[OpenCodeWitness, Iterator[dict[str, object]]]]:
    """Witness and raw native events share one short read-only snapshot."""
    with closing(connect_readonly(db_path)) as connection:
        connection.row_factory = sqlite3.Row
        connection.execute("BEGIN")
        witness = _session_witnesses(connection, (session_id,)).get(session_id)
        if witness is None:
            raise ValueError("OpenCode transcript session does not exist")
        reader = (
            iter_v2_session_events
            if isinstance(witness, OpenCodeV2Witness)
            else iter_v1_session_events
        )
        yield witness, reader(connection, session_id)


def read_opencode_v2_turn(key: NativeKey, turn_ids: tuple[str, ...]) -> str | None:
    """Only event-named V2 replies in the recorded session/store can supply facts."""
    if not turn_ids or not Path(key.native_store).is_file():
        return None
    with closing(connect_readonly(Path(key.native_store))) as connection:
        connection.row_factory = sqlite3.Row
        if db_schema(connection) != "sqlite_v2":
            return None
        for message_id in reversed(turn_ids):
            row = connection.execute(
                "SELECT type,seq,data FROM session_message WHERE session_id=? AND id=?",
                (key.session_id, message_id),
            ).fetchone()
            if row is not None:
                parts = v2_message_parts(connection, key.session_id, message_id)
                report = extract_last_assistant_report(
                    [v2_message_event(row, key.session_id, parts)]
                )
                if report:
                    return report
    return None


def read_opencode_v1_latest_report(key: NativeKey) -> str | None:
    """Read the latest assistant response from an exact V1 native session.

    OpenCode 1.x does not emit the V2 assistant-message attribution event. Its
    session key is still exact, so use that session's final assistant response
    rather than turning a successful run into ``missing_report``.
    """
    if not Path(key.native_store).is_file():
        return None
    try:
        with read_opencode_snapshot(Path(key.native_store), key.session_id) as (
            witness,
            events,
        ):
            if isinstance(witness, OpenCodeV2Witness):
                return None
            return extract_last_assistant_report(events)
    except ValueError:
        # A stale or not-yet-persisted session is not report evidence.
        return None


__all__ = [
    "OpenCodeWitness",
    "opencode_session_witnesses",
    "read_opencode_snapshot",
    "read_opencode_v1_latest_report",
    "read_opencode_v2_turn",
]
