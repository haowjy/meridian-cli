"""Integration tests for Codex adapter session forking via file copy + SQLite clone."""

from __future__ import annotations

import json
import sqlite3
import stat
import threading
from pathlib import Path
from typing import Any
from uuid import UUID

import pytest

from meridian.lib.harness import codex as codex_module
from meridian.lib.harness.adapter import PreExecSessionRequest
from meridian.lib.harness.codex import CodexAdapter
from meridian.lib.platform import IS_WINDOWS


def _fork(adapter: CodexAdapter) -> str:
    forked = adapter.create_session_before_exec(
        PreExecSessionRequest(
            operation="fork",
            source_session_id=_SOURCE_ID,
            native_store=None,
            surface=None,
            cwd=Path.cwd(),
            env={},
        )
    )
    assert forked is not None
    return forked


_SOURCE_ID = "11111111-1111-4111-8111-111111111111"


@pytest.fixture
def codex_state(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    request: pytest.FixtureRequest,
) -> tuple[Path, Path]:
    fake_home = tmp_path / "home"
    monkeypatch.setenv("HOME", fake_home.as_posix())
    resolved_codex_home = fake_home / ".codex"
    if getattr(request, "param", "default") == "override":
        resolved_codex_home = tmp_path / "codex-home"
        monkeypatch.setenv("CODEX_HOME", str(resolved_codex_home))
    else:
        monkeypatch.delenv("CODEX_HOME", raising=False)

    source_rollout_path = (
        resolved_codex_home
        / "sessions"
        / "2026"
        / "03"
        / "30"
        / f"rollout-2026-03-30T12-00-00-{_SOURCE_ID}.jsonl"
    )
    source_rollout_path.parent.mkdir(parents=True, exist_ok=True)
    source_rollout_path.write_text(
        "".join(
            (
                json.dumps(
                    {
                        "type": "session_meta",
                        "payload": {"id": _SOURCE_ID, "cwd": "/tmp/repo"},
                    }
                )
                + "\n",
                json.dumps(
                    {
                        "type": "response_item",
                        "payload": {"type": "message", "role": "assistant", "text": "hello"},
                    }
                )
                + "\n",
            )
        ),
        encoding="utf-8",
    )

    db_path = resolved_codex_home / "state_5.sqlite"
    db_path.parent.mkdir(parents=True, exist_ok=True)
    connection = sqlite3.connect(db_path)
    connection.execute(
        """
        CREATE TABLE threads (
            id TEXT PRIMARY KEY,
            rollout_path TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            source TEXT NOT NULL,
            title TEXT NOT NULL
        )
        """
    )
    connection.execute(
        """
        INSERT INTO threads (id, rollout_path, created_at, updated_at, source, title)
        VALUES (?, ?, ?, ?, ?, ?)
        """,
        (
            _SOURCE_ID,
            str(source_rollout_path),
            1710000000,
            1710000000,
            "exec",
            "source title",
        ),
    )
    connection.commit()
    connection.close()
    return db_path, source_rollout_path


@pytest.mark.parametrize("codex_state", ["default", "override"], indirect=True)
def test_codex_fork_session_copies_rollout_and_inserts_thread(
    codex_state: tuple[Path, Path],
) -> None:
    db_path, source_rollout_path = codex_state
    adapter = CodexAdapter()
    source_rollout_path.chmod(0o600)

    assert adapter.capabilities.supports_session_fork is True

    forked_session_id = _fork(adapter)
    assert forked_session_id != _SOURCE_ID
    assert str(UUID(forked_session_id)) == forked_session_id

    connection = sqlite3.connect(db_path)
    forked_row = connection.execute(
        "SELECT rollout_path, source, title FROM threads WHERE id = ?",
        (forked_session_id,),
    ).fetchone()
    total_rows = connection.execute("SELECT COUNT(*) FROM threads").fetchone()
    connection.close()

    assert forked_row is not None
    assert total_rows is not None and total_rows[0] == 2
    assert forked_row[1] == "exec"
    assert forked_row[2] == "source title"

    forked_rollout_path = Path(forked_row[0])
    assert forked_rollout_path != source_rollout_path
    assert forked_rollout_path.is_file()
    assert db_path.parent in forked_rollout_path.parents
    if not IS_WINDOWS:
        assert stat.S_IMODE(forked_rollout_path.stat().st_mode) == 0o600

    source_lines = source_rollout_path.read_text(encoding="utf-8").splitlines()
    forked_lines = forked_rollout_path.read_text(encoding="utf-8").splitlines()
    assert len(source_lines) == len(forked_lines) == 2
    assert json.loads(source_lines[0])["payload"]["id"] == _SOURCE_ID
    assert json.loads(forked_lines[0])["payload"]["id"] == forked_session_id
    assert json.loads(forked_lines[1]) == json.loads(source_lines[1])


def test_codex_fork_session_drops_partial_live_tail(
    monkeypatch: pytest.MonkeyPatch,
    codex_state: tuple[Path, Path],
) -> None:
    db_path, source_rollout_path = codex_state
    partial_written = threading.Event()
    finish_write = threading.Event()

    def paused_writer() -> None:
        with source_rollout_path.open("ab") as handle:
            handle.write(b'{"type":"response_item","payload":{"type":"message"')
            handle.flush()
            partial_written.set()
            assert finish_write.wait(timeout=2)

    writer = threading.Thread(target=paused_writer)
    writer.start()
    assert partial_written.wait(timeout=2)
    try:
        forked_session_id = _fork(CodexAdapter())
    finally:
        finish_write.set()
        writer.join(timeout=2)
    assert not writer.is_alive()

    connection = sqlite3.connect(db_path)
    forked_row = connection.execute(
        "SELECT rollout_path FROM threads WHERE id = ?", (forked_session_id,)
    ).fetchone()
    connection.close()
    assert forked_row is not None
    forked_lines = Path(forked_row[0]).read_bytes().splitlines(keepends=True)
    assert len(forked_lines) == 2
    assert all(line.endswith(b"\n") for line in forked_lines)
    assert all(isinstance(json.loads(line), dict) for line in forked_lines)


def test_codex_fork_session_reconciles_commit_ack_loss(
    monkeypatch: pytest.MonkeyPatch,
    codex_state: tuple[Path, Path],
) -> None:
    db_path, _source_rollout_path = codex_state
    real_connect = sqlite3.connect

    class CommitThenRaise(sqlite3.Connection):
        def commit(self) -> None:
            super().commit()
            raise sqlite3.OperationalError("ack lost after commit")

    connect_count = 0

    def connect(
        database: str,
        timeout: float = 5.0,
        **kwargs: Any,
    ) -> sqlite3.Connection:
        nonlocal connect_count
        connect_count += 1
        if connect_count == 1:
            kwargs["factory"] = CommitThenRaise
        return real_connect(database, timeout=timeout, **kwargs)

    monkeypatch.setattr(codex_module.sqlite3, "connect", connect)

    forked_session_id = _fork(CodexAdapter())

    connection = real_connect(db_path)
    forked_row = connection.execute(
        "SELECT rollout_path FROM threads WHERE id = ?", (forked_session_id,)
    ).fetchone()
    connection.close()
    assert forked_row is not None
    assert Path(forked_row[0]).is_file()


def test_codex_fork_session_rejects_invalid_complete_record(
    codex_state: tuple[Path, Path],
) -> None:
    db_path, source_rollout_path = codex_state
    with source_rollout_path.open("ab") as handle:
        handle.write(b"not-json\n")

    with pytest.raises(RuntimeError, match="line 3 is not valid JSON"):
        _fork(CodexAdapter())

    connection = sqlite3.connect(db_path)
    total_rows = connection.execute("SELECT COUNT(*) FROM threads").fetchone()
    connection.close()
    assert total_rows is not None and total_rows[0] == 1
    assert len(list(source_rollout_path.parent.glob("rollout-*.jsonl"))) == 1


@pytest.mark.parametrize("failure", ["replace", "insert"])
def test_codex_fork_session_rolls_back_file_and_db(
    monkeypatch: pytest.MonkeyPatch,
    codex_state: tuple[Path, Path],
    failure: str,
) -> None:
    forked_session_id = "22222222-2222-4222-8222-222222222222"
    db_path, source_rollout_path = codex_state
    expected_target_path = source_rollout_path.with_name(
        source_rollout_path.name.replace(_SOURCE_ID, forked_session_id, 1)
    )
    monkeypatch.setattr("meridian.lib.harness.codex.uuid4", lambda: UUID(forked_session_id))

    if failure == "replace":

        def _replace_raises(source: Path, target: Path) -> None:
            _ = source, target
            raise OSError("replace boom")

        monkeypatch.setattr("meridian.lib.harness.codex.os.replace", _replace_raises)

        error = "replace boom"
    else:
        connection = sqlite3.connect(db_path)
        connection.execute(
            f"""
            CREATE TRIGGER reject_fork_insert
            BEFORE INSERT ON threads
            WHEN NEW.id != '{_SOURCE_ID}'
            BEGIN
                SELECT RAISE(FAIL, 'insert blocked');
            END;
            """
        )
        connection.commit()
        connection.close()

        error = "insert blocked"

    with pytest.raises(RuntimeError, match=f"Failed to fork Codex session: {error}"):
        _fork(CodexAdapter())

    assert not expected_target_path.exists()
    assert not list(source_rollout_path.parent.glob(f".{expected_target_path.name}.*.tmp"))

    connection = sqlite3.connect(db_path)
    total_rows = connection.execute("SELECT COUNT(*) FROM threads").fetchone()
    connection.close()
    assert total_rows is not None and total_rows[0] == 1
