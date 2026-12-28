"""Pins how ``agy``'s cancel is read from its conversation database, against real SQLite."""

import os
import sqlite3
from pathlib import Path

import pytest

from meridian.lib.harness.agy.idle import TurnState
from meridian.lib.harness.agy.state import busy_path, native_store

CONVERSATION = "c1"
NORMAL_END, CANCEL = 4, 2


@pytest.fixture
def proc_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("HOME", str(tmp_path))
    proc = tmp_path / "proc"
    busy_path(proc, CONVERSATION).parent.mkdir(parents=True)
    return proc


def _database(*, last_step: int, ends: list[tuple[int, int]], step_ended: int = 0) -> None:
    """``agy``'s store: steps up to ``last_step``, the newest one's end (seconds, 0 for none),
    and each turn's (reason, last step)."""

    path = native_store().parent / "conversations" / f"{CONVERSATION}.db"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.unlink(missing_ok=True)
    with sqlite3.connect(path) as db:
        db.execute("CREATE TABLE executor_metadata (idx INTEGER, data BLOB)")
        db.execute("CREATE TABLE steps (idx INTEGER, metadata BLOB)")
        db.executemany(
            "INSERT INTO steps VALUES (?, ?)",
            [(n, bytes([0x42, 2, 0x08, step_ended])) for n in range(last_step + 1)],
        )
        db.executemany(
            "INSERT INTO executor_metadata VALUES (?, ?)",
            # Fields 1 and 3 are varints; field 9, a string, follows them in agy's rows.
            [
                (n, bytes([0x08, why, 0x18, step, 0x4A, 1, 0x61]))
                for n, (why, step) in enumerate(ends)
            ],
        )


def _touch(proc: Path, *, turn: int = 1) -> None:
    path = busy_path(proc, CONVERSATION)
    path.touch()
    stamp = turn * 1_000_000_000
    os.utime(path, ns=(stamp, stamp))


def test_a_cancel_ends_the_turn_and_removes_its_mark(proc_dir: Path) -> None:
    turn = TurnState(proc_dir, CONVERSATION)
    _touch(proc_dir)
    _database(last_step=3, ends=[(NORMAL_END, 2)])
    assert turn.running()

    _database(last_step=4, ends=[(NORMAL_END, 2), (CANCEL, 4)])
    assert not turn.running()
    assert not busy_path(proc_dir, CONVERSATION).exists()


def test_what_cannot_be_read_never_ends_a_running_turn(proc_dir: Path) -> None:
    turn = TurnState(proc_dir, CONVERSATION)
    _touch(proc_dir)
    assert turn.running()  # no database
    _database(last_step=2, ends=[])
    assert turn.running()
    _database(last_step=2, ends=[(NORMAL_END, 2)])  # Stop's to report
    assert turn.running()


def test_an_esc_and_a_retyped_prompt_between_polls_read_as_the_new_turn_running(
    proc_dir: Path,
) -> None:
    turn = TurnState(proc_dir, CONVERSATION)
    _touch(proc_dir, turn=2)
    _database(last_step=5, ends=[(CANCEL, 4)])  # step 5 is the new prompt
    assert turn.running()


def test_a_turn_woken_after_an_esc_is_running_before_its_first_step(proc_dir: Path) -> None:
    turn = TurnState(proc_dir, CONVERSATION)
    _touch(proc_dir)
    _database(last_step=4, ends=[(CANCEL, 4)])
    assert not turn.running()

    _touch(proc_dir, turn=2)
    assert turn.running()
    _database(last_step=4, ends=[(CANCEL, 4), (CANCEL, 4)])  # a second Esc, just as early
    assert not turn.running()


def test_a_mark_left_by_an_esc_during_the_stop_hook_ends_with_its_own_turn(
    proc_dir: Path,
) -> None:
    turn = TurnState(proc_dir, CONVERSATION)
    _touch(proc_dir, turn=5)
    _database(last_step=4, ends=[(NORMAL_END, 4)], step_ended=3)
    assert turn.running()  # a woken turn: its mark is newer than the last turn's end

    _database(last_step=6, ends=[(NORMAL_END, 4), (NORMAL_END, 6)], step_ended=7)
    assert not turn.running()
