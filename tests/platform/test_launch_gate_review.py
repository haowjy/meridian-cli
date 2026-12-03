"""Named review regressions exercised at the real launcher seams."""

from __future__ import annotations

import asyncio
import os
import signal
import subprocess
import sys
from contextlib import suppress
from pathlib import Path

import psutil
import pytest

from meridian.lib.launch.process.ports import TerminalFds
from meridian.lib.launch.process.pty_launcher import PtyProcessLauncher
from meridian.lib.launch.process.subprocess_launcher import SubprocessProcessLauncher
from meridian.lib.platform.launch_gate import LaunchGate
from tests.conftest import posix_only
from tests.support.fakes import FakeClock
from tests.support.process_observation import HANG_GUARD, named_pipe, read_ready, wait_exit

pytestmark = posix_only


@pytest.mark.parametrize("launcher_type", [PtyProcessLauncher, SubprocessProcessLauncher])
@pytest.mark.parametrize("action", ["kill", "cancel"])
def test_wait_before_go_reaps_without_exec(tmp_path: Path, launcher_type, action: str) -> None:
    marker = tmp_path / "executed"
    with open(os.devnull, "r+b") as terminal:
        running = launcher_type().start(
            command=("/bin/sh", "-c", f"echo ran > {marker}"),
            cwd=tmp_path,
            env=dict(os.environ),
            output_log_path=tmp_path / "output",
            terminal_fds=TerminalFds(terminal.fileno(), terminal.fileno(), terminal.fileno()),
        )
        pid = running.identity.pid
        try:
            if action == "kill":
                os.kill(pid, signal.SIGKILL)
                wait_exit(pid)
            else:
                running.cancel_wait()
            result = running.wait()
            assert result.exit_code == (-signal.SIGKILL if action == "kill" else 125)
            with pytest.raises(ChildProcessError):
                os.waitpid(pid, os.WNOHANG)
            assert not marker.exists()
        finally:
            running.terminate()
            with suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)
            with suppress(ChildProcessError):
                os.waitpid(pid, 0)


@pytest.mark.asyncio
async def test_guardian_grace_ignores_hostile_path(tmp_path: Path) -> None:
    grace = 0.6
    clock = FakeClock()
    entered = tmp_path / "grace-entered"
    release = tmp_path / "grace-release"
    ready = tmp_path / "ready"
    helper = tmp_path / "guardian-wait"
    helper.write_text(
        f"#!/bin/sh\ncommand -v sleep >/dev/null || exit 86\n"
        f"printf '%s\\n' \"$1\" > '{entered}'\n"
        f"read -r release < '{release}'\n"
    )
    helper.chmod(0o755)
    gate = LaunchGate(grace_seconds=grace, _grace_wait=(str(helper),))
    with (
        named_pipe(entered) as waiting,
        named_pipe(release) as release_fd,
        named_pipe(ready) as live,
    ):
        child = subprocess.Popen(
            **gate.spawn_kwargs(
                (
                    sys.executable,
                    "-c",
                    "import signal,pathlib; signal.signal(signal.SIGTERM,signal.SIG_IGN); "
                    f"pathlib.Path({str(ready)!r}).write_text('ready'); signal.pause()",
                ),
                {"PATH": "/nonexistent"},
            ),
        )
        gate.adopt(child.pid)
        try:
            gate.open()
            assert read_ready(live, 128) == b"ready"
            gate.close()
            assert float(read_ready(waiting, 128)) == grace
            assert child.poll() is None, "KILL preceded the grace expiry"

            sleeping = asyncio.Event()

            async def expire() -> None:
                sleeping.set()
                await clock.sleep(grace)
                os.write(release_fd, b"expired\n")

            task = asyncio.create_task(expire())
            try:
                await sleeping.wait()
                clock.advance(grace)
                await task
            finally:
                task.cancel()
            assert child.wait(timeout=HANG_GUARD) == -signal.SIGKILL
        finally:
            gate.close()
            with suppress(ProcessLookupError):
                os.killpg(child.pid, signal.SIGKILL)
            child.wait(timeout=HANG_GUARD)


def test_live_runner_with_only_stale_files_survives_reconciliation(tmp_path: Path) -> None:
    from meridian.lib.spawn.reaper import reconcile_active_spawn
    from meridian.lib.state import spawn_store
    from meridian.lib.state.spawn_status import read_derived

    runtime = tmp_path / "runtime"
    spawn_id = spawn_store.start_spawn(
        runtime,
        spawn_id="p1",
        chat_id="c1",
        model="test",
        agent="test",
        harness="claude",
        prompt="test",
        status="running",
        kind="child",
        started_at="2000-01-01T00:00:00Z",
    ).spawn_id
    spawn_dir = runtime / "spawns" / str(spawn_id)
    lock_path = spawn_dir / "launch.lock"
    lock_path.touch()
    holder = subprocess.Popen(
        [
            sys.executable,
            "-c",
            (
                "import fcntl,os,sys; "
                "fd=os.open(sys.argv[1],os.O_RDWR); "
                "fcntl.flock(fd,fcntl.LOCK_EX); "
                "print('held',flush=True); sys.stdin.buffer.read()"
            ),
            str(lock_path),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    try:
        assert holder.stdout is not None
        assert read_ready(holder.stdout.fileno(), 128) == b"held\n"
        spawn_store.update_spawn(
            runtime,
            spawn_id=spawn_id,
            runner_pid=holder.pid,
            runner_created_at_epoch=psutil.Process(holder.pid).create_time(),
        )
        (spawn_dir / "stderr.log").write_text("old output\n", encoding="utf-8")
        for path in spawn_dir.rglob("*"):
            if path.is_file():
                os.utime(path, (1, 1))
        record = spawn_store.get_spawn(runtime, spawn_id)
        assert record is not None
        projected = read_derived(runtime, spawn_id)
        reconciled = reconcile_active_spawn(tmp_path, runtime, record)

        assert projected is not None and projected.status == "running"
        assert reconciled.status == "running"
        persisted = spawn_store.get_spawn(runtime, spawn_id)
        assert persisted is not None and persisted.status == "running"
        assert holder.poll() is None
    finally:
        if holder.poll() is None:
            holder.kill()
        holder.wait(timeout=5)
