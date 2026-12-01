"""Pins when the ``agy`` watcher exits, which is what wakes an idle session."""

import os
import threading
from pathlib import Path

import pytest

from meridian.lib.harness.agy import inbox, watch
from meridian.lib.harness.agy.state import busy_path, process_dir, watch_lock_path

CONVERSATION = "c1"


@pytest.fixture(autouse=True)
def proc_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(watch, "POLL_SECONDS", 0.02)
    proc = process_dir(os.getpid())
    assert proc is not None
    proc.mkdir(parents=True)
    watch.watcher_running(proc, CONVERSATION)  # the Stop hook's test creates the lock file
    return proc


class _Watcher:
    """Runs the watcher in a thread so a test can change the files it reads."""

    def __init__(self, capsys: pytest.CaptureFixture[str], proc_dir: Path) -> None:
        self.capsys = capsys
        self.returned: list[int] = []
        self.thread = threading.Thread(
            target=lambda: self.returned.append(watch.run(proc_dir.name, CONVERSATION)), daemon=True
        )
        self.thread.start()

    def wait(self, seconds: float) -> bool:
        self.thread.join(seconds)
        return not self.thread.is_alive()


def test_idle_session_wakes_for_a_message_that_arrives_after_the_watcher_started(
    proc_dir: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    watcher = _Watcher(capsys, proc_dir)
    assert not watcher.wait(0.2)

    inbox.enqueue(CONVERSATION, "hello", None)

    assert watcher.wait(3)
    assert watcher.returned == [0]
    out = capsys.readouterr().out
    assert "message arrived" in out
    assert f"meridian harness-watch agy --process {proc_dir.name} --conversation c1" in out


def test_busy_session_is_never_woken_and_a_stuck_old_entry_is_not_a_reason(
    proc_dir: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    inbox.enqueue(CONVERSATION, "stuck before the watcher started", None)
    busy = busy_path(proc_dir, CONVERSATION)
    busy.parent.mkdir(parents=True)
    busy.touch()
    watcher = _Watcher(capsys, proc_dir)
    assert not watcher.wait(0.2)  # it has noted the inbox as it stands

    inbox.enqueue(CONVERSATION, "arrives mid-turn", None)
    assert not watcher.wait(0.3)

    busy.unlink()
    assert watcher.wait(3)


def test_second_watcher_says_one_runs_and_exits(
    proc_dir: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    first = _Watcher(capsys, proc_dir)
    assert not first.wait(0.2)

    assert watch.run(proc_dir.name, CONVERSATION) == 0

    assert "already runs" in capsys.readouterr().out
    assert not first.wait(0.1)
    inbox.enqueue(CONVERSATION, "ends the first watcher with the test", None)
    assert first.wait(3)


def test_watcher_without_its_lock_file_prints_the_notice(
    proc_dir: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    watch_lock_path(proc_dir, CONVERSATION).unlink()

    assert watch.run(proc_dir.name, CONVERSATION) == 0

    assert "has not set up the lock" in capsys.readouterr().out


def test_child_result_wakes_only_its_own_idle_conversation_and_releases_lock(
    proc_dir: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    from meridian.lib.harness.agy.state import child_stamp_path

    busy = busy_path(proc_dir, CONVERSATION)
    busy.parent.mkdir(parents=True)
    busy.touch()
    watcher = _Watcher(capsys, proc_dir)
    own_stamp = child_stamp_path(proc_dir, CONVERSATION)
    own_stamp.parent.mkdir(parents=True)
    child_stamp_path(proc_dir, "different-conversation").touch()
    busy.unlink()
    assert not watcher.wait(0.2)

    busy.touch()
    own_stamp.touch()
    assert not watcher.wait(0.2)
    busy.unlink()

    assert watcher.wait(1)
    assert watcher.returned == [0]
    assert "child result was ready" in capsys.readouterr().out
    assert not watch.watcher_running(proc_dir, CONVERSATION)
