"""Reusable OpenCode SQLite transcript fixtures for tests."""

from __future__ import annotations

import json
import sqlite3
from pathlib import Path
from typing import cast

OpenCodeDbMessage = tuple[str, dict[str, object], list[dict[str, object]]]
OpenCodeV2Message = tuple[str, dict[str, object]]


def write_opencode_v2_db_session(
    *,
    db_path: Path,
    session_id: str,
    messages: list[OpenCodeV2Message] | None = None,
    model: dict[str, object] | str | None = None,
    parent_id: str | None = None,
    title: str | None = None,
    idle_outcome: str | None = None,
    part_rows: bool = False,
) -> None:
    """Write a minimal V2 ``session_v2``/``session_message`` SQLite fixture.

    ``part_rows`` stores each message's ``content`` parts as ``session_part`` rows and
    leaves ``content`` empty, the way newer OpenCode writes them.
    """

    db_path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(db_path) as connection:
        connection.executescript(
            """
            CREATE TABLE IF NOT EXISTS session_v2 (
                id TEXT PRIMARY KEY,
                model TEXT,
                parent_id TEXT,
                fork_session_id TEXT,
                idle_outcome TEXT,
                title TEXT,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS session_message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                type TEXT NOT NULL,
                seq INTEGER NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS session_part (
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                type TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY (message_id, ordinal)
            );
            """
        )
        now = 1_789_782_212_000
        model_text = json.dumps(model) if isinstance(model, dict) else model
        connection.execute(
            "INSERT OR REPLACE INTO session_v2 "
            "(id, model, parent_id, fork_session_id, idle_outcome, title, "
            "time_created, time_updated) VALUES (?, ?, ?, NULL, ?, ?, ?, ?)",
            (session_id, model_text, parent_id, idle_outcome, title, now, now),
        )
        for index, (message_type, data) in enumerate(messages or []):
            timestamp = now + (index * 100)
            message_id = f"{session_id}_msg_{index}"
            content = data.get("content")
            if part_rows and isinstance(content, list):
                data = {**data, "content": []}
                for ordinal, part in enumerate(cast("list[dict[str, object]]", content)):
                    connection.execute(
                        "INSERT INTO session_part VALUES (?, ?, ?, ?, ?, ?, ?)",
                        (
                            message_id,
                            session_id,
                            ordinal,
                            part.get("type"),
                            timestamp,
                            timestamp,
                            json.dumps(part),
                        ),
                    )
            connection.execute(
                "INSERT INTO session_message "
                "(id, session_id, type, seq, time_created, time_updated, data) "
                "VALUES (?, ?, ?, ?, ?, ?, ?)",
                (
                    message_id,
                    session_id,
                    message_type,
                    index + 1,
                    timestamp,
                    timestamp,
                    json.dumps(data),
                ),
            )
        connection.commit()


def write_opencode_db_session(
    *,
    db_path: Path,
    session_id: str,
    messages: list[tuple[str, str]],
) -> None:
    write_opencode_db_session_with_parts(
        db_path=db_path,
        session_id=session_id,
        messages=[(role, {}, [{"type": "text", "text": text}]) for role, text in messages],
    )


def write_opencode_db_session_with_parts(
    *,
    db_path: Path,
    session_id: str,
    messages: list[OpenCodeDbMessage],
) -> None:
    db_path.parent.mkdir(parents=True, exist_ok=True)
    with sqlite3.connect(db_path) as connection:
        connection.executescript(
            """
            CREATE TABLE IF NOT EXISTS session (
                id TEXT PRIMARY KEY,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            """
        )
        now = 1_778_945_817_030
        connection.execute(
            "INSERT OR REPLACE INTO session (id, time_created, time_updated) VALUES (?, ?, ?)",
            (session_id, now, now),
        )
        id_prefix = "".join(character if character.isalnum() else "_" for character in session_id)
        for message_index, (role, message_data, parts) in enumerate(messages):
            timestamp = now + (message_index * 100)
            message_id = f"{id_prefix}_msg_{message_index}"
            payload = {"role": role, "time": {"created": timestamp}, **message_data}
            connection.execute(
                "INSERT INTO message "
                "(id, session_id, time_created, time_updated, data) "
                "VALUES (?, ?, ?, ?, ?)",
                (message_id, session_id, timestamp, timestamp, json.dumps(payload)),
            )
            for part_index, part in enumerate(parts):
                part_timestamp = timestamp + part_index + 1
                connection.execute(
                    "INSERT INTO part "
                    "(id, message_id, session_id, time_created, time_updated, data) "
                    "VALUES (?, ?, ?, ?, ?, ?)",
                    (
                        f"{id_prefix}_prt_{message_index}_{part_index}",
                        message_id,
                        session_id,
                        part_timestamp,
                        part_timestamp,
                        json.dumps(part),
                    ),
                )
        connection.commit()


V2_SESSION_ID = "ses_v2_fixture"
V2_MESSAGES: list[tuple[str, dict[str, object]]] = [
    ("user", {"time": {"created": 1}, "text": "say hi"}),
    (
        "assistant",
        {
            "time": {"created": 2},
            "agent": "build",
            "model": {"id": "mimo-v2.5-free", "providerID": "opencode"},
            "content": [
                {"type": "text", "text": "hello"},
                {
                    "type": "tool",
                    "name": "shell",
                    "state": {
                        "status": "completed",
                        "input": {"command": "echo hi"},
                        "content": [{"type": "text", "text": "hi\n"}],
                    },
                },
            ],
        },
    ),
    ("idle", {"time": {"created": 3}, "outcome": "succeeded"}),
]


def write_v2_fixture(
    tmp_path: Path,
    *,
    session_id: str = V2_SESSION_ID,
    messages: list[tuple[str, dict[str, object]]] | None = None,
    model: dict[str, object] | None = None,
    parent_id: str | None = None,
    idle_outcome: str | None = None,
    part_rows: bool = False,
) -> Path:
    path = tmp_path / "opencode.db"
    write_opencode_v2_db_session(
        db_path=path,
        session_id=session_id,
        messages=V2_MESSAGES if messages is None else messages,
        model={"id": "mimo-v2.5-free", "providerID": "opencode"} if model is None else model,
        parent_id=parent_id,
        idle_outcome=idle_outcome,
        part_rows=part_rows,
    )
    return path
