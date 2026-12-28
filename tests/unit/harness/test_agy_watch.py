"""Pins when the agy watcher exits, which is what wakes an idle session."""

import asyncio
import os
from collections.abc import AsyncIterator, Callable
from contextlib import asynccontextmanager, suppress
from pathlib import Path

import pytest

from meridian.lib.harness.agy import turn_queue, watch
from meridian.lib.harness.agy.state import (
    busy_path,
    child_stamp_path,
    inbox_stamp_path,
    process_dir,
)

CONVERSATION = "c1"


@pytest.fixture
def proc_dir(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(watch, "POLL_SECONDS", 0.01)
    proc = process_dir(os.getpid())
    assert proc is not None
    proc.mkdir(parents=True)
    watch.watcher_running(proc, CONVERSATION)  # Stop creates the lock before giving the command.
    return proc


@asynccontextmanager
async def _watcher(
    proc_dir: Path, *, report_polls: bool = False
) -> AsyncIterator[asyncio.subprocess.Process]:
    process = await asyncio.create_subprocess_exec(
        *watch._command(proc_dir.name, report_polls=report_polls),
        env={**os.environ, "ANTIGRAVITY_CONVERSATION_ID": CONVERSATION, "PATH": "/usr/bin:/bin"},
        stdout=asyncio.subprocess.PIPE,
    )
    try:
        async with asyncio.timeout(10):  # hang guard; no expected step waits it out
            yield process
    finally:
        if process.returncode is None:
            with suppress(ProcessLookupError):
                process.kill()
            await process.communicate()


async def _read_until(
    process: asyncio.subprocess.Process, expectation: Callable[[str], bool]
) -> None:
    assert process.stdout is not None
    async for raw in process.stdout:
        line = raw.decode().strip()
        assert "arrived" not in line and "was ready" not in line, line
        if expectation(line):
            return
    pytest.fail("watcher exited before acknowledging the observation")


async def _ready(process: asyncio.subprocess.Process) -> None:
    await _read_until(process, lambda line: line == "Meridian watcher started.")


async def _exit_line(process: asyncio.subprocess.Process, text: bytes) -> None:
    stdout, _ = await process.communicate()
    assert process.returncode == 0
    assert text in stdout


@pytest.mark.asyncio
async def test_idle_session_wakes_for_a_message_that_arrives_after_the_watcher_started(
    proc_dir: Path,
) -> None:
    async with _watcher(proc_dir) as watcher:
        await _ready(watcher)
        turn_queue.enqueue(CONVERSATION, "hello", None)
        await _exit_line(watcher, b"message arrived")


@pytest.mark.asyncio
async def test_busy_session_is_never_woken_and_a_stuck_old_entry_is_not_a_reason(
    proc_dir: Path,
) -> None:
    turn_queue.enqueue(CONVERSATION, "stuck before the watcher started", None)
    busy = busy_path(proc_dir, CONVERSATION)
    busy.parent.mkdir(parents=True)
    busy.touch()
    stamp = inbox_stamp_path(CONVERSATION)
    os.utime(stamp, ns=(1_000_000_000, 1_000_000_000))
    async with _watcher(proc_dir, report_polls=True) as watcher:
        await _ready(watcher)
        busy.unlink()
        await _read_until(watcher, lambda line: line == "idle poll")

        busy.touch()
        turn_queue.enqueue(CONVERSATION, "arrives mid-turn", None)
        inode = stamp.stat().st_ino
        await _read_until(watcher, lambda line: line.startswith(f"busy {inode}:"))
        await _read_until(watcher, lambda line: line.startswith(f"busy {inode}:"))

        busy.unlink()
        await _exit_line(watcher, b"message arrived")


@pytest.mark.asyncio
async def test_second_watcher_says_one_runs_and_exits(proc_dir: Path) -> None:
    async with _watcher(proc_dir) as first:
        await _ready(first)
        async with _watcher(proc_dir) as second:
            await _exit_line(second, b"already runs")
        assert watch.watcher_running(proc_dir, CONVERSATION)
        turn_queue.enqueue(CONVERSATION, "ends the first watcher with the test", None)
        await _exit_line(first, b"message arrived")


@pytest.mark.asyncio
async def test_child_result_wakes_only_its_own_idle_conversation_and_releases_lock(
    proc_dir: Path,
) -> None:
    busy = busy_path(proc_dir, CONVERSATION)
    busy.parent.mkdir(parents=True)
    busy.touch()
    async with _watcher(proc_dir, report_polls=True) as watcher:
        await _ready(watcher)
        own_stamp = child_stamp_path(proc_dir, CONVERSATION)
        own_stamp.parent.mkdir(parents=True)
        child_stamp_path(proc_dir, "different-conversation").touch()
        busy.unlink()
        await _read_until(watcher, lambda line: line == "idle poll")

        busy.touch()
        own_stamp.touch()
        inode = own_stamp.stat().st_ino
        await _read_until(watcher, lambda line: line.startswith(f"busy  {inode}:"))
        await _read_until(watcher, lambda line: line.startswith(f"busy  {inode}:"))
        busy.unlink()
        await _exit_line(watcher, b"child result was ready")
        assert not watch.watcher_running(proc_dir, CONVERSATION)
