"""Live regressions for pre-exec ownership and runner-death containment."""

from __future__ import annotations

import errno
import os
import select
import signal
import subprocess
import sys
from contextlib import suppress
from pathlib import Path

import psutil
import pytest

from tests.conftest import posix_only
from tests.support.process_observation import (
    HANG_GUARD,
    alive,
    named_pipe,
    read_ready,
    until,
    wait_exit,
)

pytestmark = posix_only

# Runs in a separate runner: fault injection pauses exactly at scope registration,
# not at an arbitrary sleep after exec. Main and the branch use the same seams.
RUNNER = r"""
import asyncio, os, signal, sys
from pathlib import Path
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections import managed_backend, managed_stdio
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.state.spawn_store import start_spawn
from meridian.lib.state.paths import resolve_project_runtime_root_for_write

root = Path(sys.argv[1])
mode = sys.argv[2]
pause = sys.argv[3] == "pause"
runtime = resolve_project_runtime_root_for_write(root)
spawn = SpawnId("p1")
launch = start_spawn(
    runtime,
    spawn_id=spawn,
    chat_id="c1",
    model="test",
    agent="test",
    harness="pi",
    prompt="test",
    status="running",
)
command = (
    "/bin/sh",
    "-c",
    'trap "" HUP; "$1" -c "import signal; signal.pause()" & echo "$$ $!" > executed; wait',
    "harness", sys.executable,
)


def boundary(pid):
    with (root / "boundary").open("w") as pipe:
        print(pid, file=pipe)
    if pause:
        signal.pause()


async def register(**kwargs):
    boundary(kwargs["process"].pid)
    return await original(**kwargs)


async def run():
    global original
    if mode == "stdio":
        original = managed_stdio.register_spawn_owned_process
        managed_stdio.register_spawn_owned_process = register
        handle = await managed_stdio.launch_managed_stdio(
            config=ConnectionConfig(
                harness_id=HarnessId.PI,
                prompt="",
                control_root=root,
                child_env={},
                launch=launch,
            ),
            harness_id=HarnessId.PI,
            command=command,
            env=os.environ.copy(),
            cwd=str(root),
            stdin=asyncio.subprocess.PIPE,
            stdout_limit=65536,
            kill_grace_seconds=0.1,
            terminate_reason="test",
        )
    else:
        # The native server is a child of a wrapper, inside the guarded process group.
        backend_command = (sys.executable, '-c',
            'import subprocess; subprocess.Popen(' + repr(command) + ').wait()')
        original = managed_backend.register_spawn_owned_process
        managed_backend.register_spawn_owned_process = register
        handle = await managed_backend.launch_managed_backend(
            managed_backend.ManagedBackendConfig(
                launch, HarnessId.CODEX, backend_command, root,
                os.environ.copy(), 0.1,
            ),
            stderr=asyncio.subprocess.DEVNULL,
        )
    await handle.process.wait()


if mode in ("primary", "native"):
    from meridian.lib.launch.process.runner import run_primary_process_with_capture
    from meridian.lib.launch.process.native_launcher import NativeProcessLauncher
    from meridian.lib.launch.process.subprocess_launcher import SubprocessProcessLauncher

    def started(identity):
        boundary(identity.pid)

    run_primary_process_with_capture(
        command, root, os.environ.copy(), None,
        (NativeProcessLauncher() if mode == "native" else SubprocessProcessLauncher()),
        started, root / "launcher.log"
    )
else:
    asyncio.run(run())
"""


@pytest.mark.parametrize(
    ("mode", "pause"),
    [
        pytest.param("stdio", True, id="stdio-before-registration"),
        pytest.param("stdio", False, id="stdio-executed"),
        pytest.param("backend", False, id="backend-executed"),
        pytest.param("primary", True, id="primary-before-registration"),
        pytest.param("native", True, id="native-before-registration"),
    ],
)
def test_runner_death_contains_harness(tmp_path: Path, mode: str, pause: bool) -> None:
    with (
        named_pipe(tmp_path / "boundary") as registered,
        named_pipe(tmp_path / "executed") as executed,
    ):
        _runner_case(tmp_path, mode=mode, pause=pause, registered=registered, executed=executed)


def _runner_case(
    tmp_path: Path,
    *,
    mode: str,
    pause: bool,
    registered: int,
    executed: int,
) -> None:
    env = {
        **os.environ,
        "MERIDIAN_HOME": str(tmp_path / "home"),
        "_MERIDIAN_RUNTIME_DIR": str(tmp_path / "runtime"),
    }
    runner = subprocess.Popen(
        [sys.executable, "-c", RUNNER, str(tmp_path), mode, "pause" if pause else "go"],
        env=env,
        start_new_session=True,
    )
    child = None
    try:
        child = int(read_ready(registered, 128))
        pids = {child}
        if not pause:
            pids.update(map(int, read_ready(executed, 128).split()))
        runner.kill()
        runner.wait(timeout=HANG_GUARD)
        for pid in pids:
            wait_exit(pid)
        if pause:
            # Before-go EOF reaps the gate stub, so no writer can still announce exec.
            assert not select.select([executed], [], [], 0)[0], (
                "harness executed before registration"
            )
    finally:
        if child is not None:
            with suppress(ProcessLookupError):
                os.killpg(child, signal.SIGKILL)
        with suppress(ProcessLookupError):
            os.killpg(runner.pid, signal.SIGKILL)
        runner.wait(timeout=5)


def test_guardian_not_a_child_of_harness(tmp_path: Path) -> None:
    from meridian.lib.platform.launch_gate import LaunchGate

    gate = LaunchGate()
    child = subprocess.Popen(
        gate.command(
            (
                sys.executable,
                "-c",
                "import os\ntry:\n while True: os.waitpid(-1, 0)\n"
                "except ChildProcessError: print('done')",
            )
        ),
        env=gate.environment(os.environ),
        pass_fds=(gate.read_fd,),
        stdout=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        gate.adopt(child.pid)
        gate.open()
        output, _ = child.communicate(timeout=5)
        assert output == b"done\n"
        members = until(
            lambda: [
                p
                for p in psutil.process_iter(["pid", "ppid", "status"])
                if p.info["status"] != psutil.STATUS_ZOMBIE and _pgid(p.pid) == child.pid
            ]
        )
        assert all(p.ppid() != child.pid for p in members)
        gate.stop()
        for member in members:
            wait_exit(member.pid)
    finally:
        gate.close()
        with suppress(ProcessLookupError):
            os.killpg(child.pid, signal.SIGKILL)
        child.wait(timeout=5)


def _pgid(pid: int) -> int | None:
    with suppress(ProcessLookupError):
        return os.getpgid(pid)
    return None


FD_PROBE = r"""
import os, subprocess, sys
from meridian.lib.platform.launch_gate import LaunchGate

# Deliberately allocate around 9 and above dash's redirection range.
opened = [os.open("/dev/null", os.O_RDONLY) for _ in range(15)]
from tests.support.launch_gate import gate_at_fd
gate = gate_at_fd(int(sys.argv[1]))
p = subprocess.Popen(
    gate.command(("/bin/sh", "-c",
        'test -z "$_MERIDIAN_GATE_FD$_MERIDIAN_GATE_SCOPE$_MERIDIAN_GATE_GRACE" && echo ok')),
    env=gate.environment(os.environ),
    pass_fds=(gate.read_fd,),
    stdout=subprocess.PIPE,
    start_new_session=True,
)
gate.adopt(p.pid)
gate.open()
out, _ = p.communicate(timeout=5)
gate.stop()
assert p.returncode == 0 and out == b"ok\n", (p.returncode, out)
"""


@pytest.mark.parametrize("pty_output", [False, True])
def test_harness_exit_gives_eof_before_stop(pty_output: bool, tmp_path: Path) -> None:
    from concurrent.futures import ThreadPoolExecutor

    from meridian.lib.launch.process.ports import TerminalFds
    from meridian.lib.launch.process.pty_launcher import PtyProcessLauncher
    from meridian.lib.platform import pty
    from meridian.lib.platform.launch_gate import LaunchGate

    unrelated_fd = os.open(sys.executable, os.O_RDONLY)
    os.set_inheritable(unrelated_fd, True)
    master, slave = pty.openpty() if pty_output else os.pipe()
    command = ("/bin/sh", "-c", "echo ready; read x; echo done")
    pool = ThreadPoolExecutor(max_workers=1)
    process = None
    if pty_output:
        running = PtyProcessLauncher().start(
            command=command,
            cwd=tmp_path,
            env=dict(os.environ),
            output_log_path=None,
            terminal_fds=TerminalFds(slave, slave, slave),
        )
        child_pid, gate = running.identity.pid, running.gate
        done, notify = os.pipe()

        def wait_and_signal():
            try:
                return running.wait()
            finally:
                os.close(notify)

        completed = pool.submit(wait_and_signal)
        input_fd = master
    else:
        gate = LaunchGate()
        process = subprocess.Popen(
            **gate.spawn_kwargs(command, os.environ),
            stdin=subprocess.PIPE,
            stdout=slave,
            stderr=slave,
        )
        child_pid = process.pid
        gate.adopt(child_pid)
        assert process.stdin is not None
        input_fd = process.stdin.fileno()
        gate.open()
    os.close(slave)
    try:
        assert select.select([master], [], [], 5)[0]
        assert b"ready" in os.read(master, 4096)
        guardians = until(
            lambda: [
                p
                for p in psutil.process_iter(["pid", "ppid", "status"])
                if p.pid != child_pid
                and p.info["status"] != psutil.STATUS_ZOMBIE
                and _pgid(p.pid) == child_pid
                and p.ppid() != child_pid
            ]
        )
        if sys.platform == "linux":
            for guardian in guardians:
                links = [os.readlink(fd) for fd in Path(f"/proc/{guardian.pid}/fd").iterdir()]
                pipes = {link for link in links if link.startswith("pipe:")}
                assert len(pipes) == 1
                assert all(link == "/dev/null" or link in pipes for link in links), links
        os.write(input_fd, b"quit\n")
        if pty_output:
            # The relay waits for PTY EOF before reaping and sending stop, then restores
            # the caller's tty with TCSADRAIN. On macOS that waits until this master is
            # read, as a real terminal always reads it.
            readers = [master, done]
            while True:
                ready, _, _ = select.select(readers, [], [], HANG_GUARD)
                assert ready, "PTY wait did not finish"
                if done in ready:
                    break
                try:
                    if os.read(master, 4096):
                        continue
                except OSError as exc:
                    if exc.errno != errno.EIO:
                        raise
                readers.remove(master)
            assert completed.result().exit_code == 0
        else:
            assert process is not None
            process.wait(timeout=5)
            while True:
                assert select.select([master], [], [], 5)[0], "output held open before stop"
                if not os.read(master, 4096):
                    break
            gate.release_after_reap(process.returncode)
        for guardian in guardians:
            wait_exit(guardian.pid)
    finally:
        gate.close()
        os.close(unrelated_fd)
        os.close(master)
        with suppress(ProcessLookupError):
            os.killpg(child_pid, signal.SIGKILL)
        if process is not None:
            process.wait(timeout=5)
        pool.shutdown(wait=True)
        if pty_output:
            os.close(done)


@pytest.mark.parametrize("launcher", ["SubprocessProcessLauncher", "NativeProcessLauncher"])
def test_tty_stdin_primary_root_only(tmp_path: Path, launcher: str) -> None:
    # A separate session is the shell pipeline: sibling must survive, harness
    # deliberately survives TERM so the single-signal/no-delayed-KILL rule is visible.
    script = r"""
import os, pty, subprocess, sys
from pathlib import Path
from meridian.lib.launch.process.subprocess_launcher import SubprocessProcessLauncher
from meridian.lib.launch.process.native_launcher import NativeProcessLauncher
from meridian.lib.launch.process.ports import TerminalFds

root = Path(sys.argv[1])
master, slave = pty.openpty()
os.dup2(slave, 0)
sibling = subprocess.Popen([sys.executable, "-c", "import signal; signal.pause()"])
running = globals()[sys.argv[2]]().start(
    command=(
        sys.executable,
        "-c",
        "import signal\n"
        "signal.signal(signal.SIGTERM, lambda *_: open('terms', 'a').write('term\\n'))\n"
        "open('harness', 'w').write('ready\\n')\n"
        "while True: signal.pause()\n",
    ),
    cwd=root,
    env=os.environ.copy(),
    output_log_path=None, terminal_fds=TerminalFds(0, 1, 2),
)
with (root / "ids").open("w") as ready:
    print(running.identity.pid, sibling.pid, file=ready)
assert running.identity.pgid is None
assert os.getpgid(running.identity.pid) == os.getpgrp()
running.wait()
"""
    with (
        named_pipe(tmp_path / "harness") as ready,
        named_pipe(tmp_path / "ids") as ids,
    ):
        runner = subprocess.Popen(
            [sys.executable, "-c", script, str(tmp_path), launcher], start_new_session=True
        )
        try:
            assert read_ready(ready, 128) == b"ready\n"
            child, sibling = map(int, read_ready(ids, 128).split())
            guardian = until(
                lambda: next(
                    (
                        p
                        for p in psutil.process_iter(["cmdline"])
                        if _pgid(p.pid) == runner.pid
                        and "meridian-launch-gate" in (p.info["cmdline"] or [])
                        and p.pid != child
                    ),
                    None,
                )
            )
            runner.kill()
            runner.wait(timeout=HANG_GUARD)
            # Root mode is finished once the guardian exits; there is no future escalation.
            wait_exit(guardian.pid)
            terms = tmp_path / "terms"
            until(lambda: terms.exists() and terms.read_text())
            assert terms.read_text() == "term\n"
            assert alive(child) and alive(sibling)
        finally:
            with suppress(ProcessLookupError):
                os.killpg(runner.pid, signal.SIGKILL)
            runner.wait(timeout=HANG_GUARD)


def test_native_cancel_leaves_one_term_to_scope_owner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from concurrent.futures import ThreadPoolExecutor

    from meridian.lib.launch.process.native_launcher import NativeProcessLauncher
    from meridian.lib.launch.process.ports import TerminalFds
    from meridian.lib.platform.process_scope.base import POST_KILL_WAIT_SECS, scope_from_identity
    from meridian.lib.platform.process_scope.dispatch import terminate_scope_sync
    from tests.support.fakes import FakeClock

    signals = tmp_path / "signals"
    ready = tmp_path / "ready"
    grace = 0.3
    clock = FakeClock()
    exit_observed = False
    command = (
        sys.executable,
        "-c",
        "import signal\nfrom pathlib import Path\n"
        f"log = Path({str(signals)!r})\n"
        f"notice = Path({str(ready)!r})\n"
        "def term(*_):\n    log.open('a').write('TERM\\n')\n    notice.write_text('TERM\\n')\n"
        "signal.signal(signal.SIGTERM, term)\n"
        "notice.write_text('ready\\n')\n"
        "while True: signal.pause()\n",
    )
    with named_pipe(ready) as ready_fd:
        with open(os.devnull, "r+b") as terminal:
            running = NativeProcessLauncher().start(
                command=command,
                cwd=tmp_path,
                env=dict(os.environ),
                output_log_path=None,
                terminal_fds=TerminalFds(terminal.fileno(), terminal.fileno(), terminal.fileno()),
            )
        scope = scope_from_identity(
            running.identity,
            scope_id="tui",
            role="harness_tui",
            owner_policy="session_owned",
            owner_id="native-cancel",
        )

        def wait_processes(
            processes: list[psutil.Process], *, timeout: float
        ) -> tuple[list[psutil.Process], list[psutil.Process]]:
            nonlocal exit_observed
            if clock.monotonic() == 0:
                assert timeout == grace
                assert read_ready(ready_fd, 128) == b"TERM\n"
                assert alive(running.identity.pid)
                clock.advance(timeout)
                return [], processes
            assert timeout == POST_KILL_WAIT_SECS
            wait_exit(running.identity.pid)
            exit_observed = True
            return processes, []

        monkeypatch.setattr(psutil, "wait_procs", wait_processes)
        with ThreadPoolExecutor(max_workers=1) as worker:
            waiting = worker.submit(running.wait)
            try:
                assert read_ready(ready_fd, 128) == b"ready\n"
                running.cancel_wait()
                assert waiting.result(timeout=5).exit_code == 130
                cleanup = terminate_scope_sync(
                    scope, grace_seconds=grace, reason="signal_cancelled"
                )
                assert cleanup.skip_reason is None and cleanup.kill_escalated
                assert exit_observed, "scope cleanup returned without observing exit"
                running.terminate()
                assert running.process.poll() == -signal.SIGKILL
                assert signals.read_text().splitlines() == ["TERM"]
            finally:
                with suppress(ProcessLookupError):
                    running.process.kill()
                running.process.wait(timeout=5)
                running.terminate()
