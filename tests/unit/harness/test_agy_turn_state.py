"""Pins how ``agy``'s cancel is read from its conversation database, against real SQLite."""

import os
import sqlite3
import time
from pathlib import Path

import pytest

from meridian.lib.harness.agy.idle import turn_running
from meridian.lib.harness.agy.state import busy_path, native_store

CONVERSATION = "c1"
NORMAL_END, CANCEL = 4, 2


@pytest.fixture
def proc_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("HOME", str(tmp_path))
    proc = tmp_path / "proc"
    busy_path(proc, CONVERSATION).parent.mkdir(parents=True)
    return proc


def _varint(value: int) -> bytes:
    out = b""
    while value > 0x7F:
        out += bytes([value & 0x7F | 0x80])
        value >>= 7
    return out + bytes([value])


def _database(*, last_step: int, ends: list[tuple[int, int]], step_ended: int = 0) -> None:
    """``agy``'s store: steps up to ``last_step``, the newest one's end (Unix seconds), and
    each turn's (reason, last step)."""

    path = native_store().parent / "conversations" / f"{CONVERSATION}.db"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.unlink(missing_ok=True)
    stamp = b"\x08" + _varint(step_ended)
    metadata = bytes([0x42, len(stamp)]) + stamp
    with sqlite3.connect(path) as db:
        db.execute("CREATE TABLE executor_metadata (idx INTEGER, data BLOB)")
        db.execute("CREATE TABLE steps (idx INTEGER, metadata BLOB)")
        db.executemany(
            "INSERT INTO steps VALUES (?, ?)", [(n, metadata) for n in range(last_step + 1)]
        )
        db.executemany(
            "INSERT INTO executor_metadata VALUES (?, ?)",
            # Fields 1 and 3 are varints; field 9, a string, follows them in agy's rows.
            [
                (n, bytes([0x08, why, 0x18, step, 0x4A, 1, 0x61]))
                for n, (why, step) in enumerate(ends)
            ],
        )


def _touch(proc: Path, *, ago: int) -> int:
    path = busy_path(proc, CONVERSATION)
    path.touch()
    touched = int(time.time()) - ago
    os.utime(path, (touched, touched))
    return touched


@pytest.mark.parametrize("reason", [CANCEL, NORMAL_END])  # an Esc in the turn, or in its Stop hook
def test_a_turn_that_ended_after_its_mark_leaves_none(proc_dir: Path, reason: int) -> None:
    touched = _touch(proc_dir, ago=5)
    _database(last_step=4, ends=[(NORMAL_END, 2)])
    assert turn_running(proc_dir, CONVERSATION)

    _database(last_step=4, ends=[(NORMAL_END, 2), (reason, 4)], step_ended=touched + 2)
    assert not turn_running(proc_dir, CONVERSATION)
    assert not busy_path(proc_dir, CONVERSATION).exists()


def test_what_cannot_be_read_never_ends_a_running_turn(proc_dir: Path) -> None:
    _touch(proc_dir, ago=600)
    assert turn_running(proc_dir, CONVERSATION)  # no database
    _database(last_step=2, ends=[])
    assert turn_running(proc_dir, CONVERSATION)


def test_a_turn_with_a_step_of_its_own_runs_however_old_its_mark(proc_dir: Path) -> None:
    _touch(proc_dir, ago=600)
    _database(last_step=5, ends=[(CANCEL, 4)])  # step 5 is the prompt typed after the Esc
    assert turn_running(proc_dir, CONVERSATION)


def test_a_woken_turn_runs_before_its_first_step(proc_dir: Path) -> None:
    touched = _touch(proc_dir, ago=5)
    _database(last_step=4, ends=[(CANCEL, 4)], step_ended=touched - 2)
    assert turn_running(proc_dir, CONVERSATION)

    _touch(proc_dir, ago=60)  # its hook's time is up: an Esc came before any step
    assert not turn_running(proc_dir, CONVERSATION)
