"""SSH under the primary PTY launcher, with terminal ownership until reap."""

from __future__ import annotations

import os
import signal
import subprocess
import sys
import time
from contextlib import suppress
from pathlib import Path

from meridian.lib.launch.process.ports import TerminalFds
from meridian.lib.launch.process.pty_launcher import _sync_pty_winsize, start_pty
from meridian.lib.machines.ssh import BACKGROUND_OPTIONS, SshUnavailable
from meridian.lib.platform import termios, tty


class TerminalSshProcess:
    def __init__(self, target: str, path: str) -> None:
        self._stdin_fd = sys.stdin.fileno()
        self._stdout_fd = sys.stdout.fileno()
        self._status: int | None = None
        self._resize_handler = signal.getsignal(signal.SIGWINCH)
        self._attrs = None
        self._running = False
        read_fd, write_fd = os.pipe()
        self.stderr = os.fdopen(read_fd, "rb", buffering=0)
        try:
            self._attrs = termios.tcgetattr(self._stdin_fd)
            value = self._attrs[6][termios.VINTR]
            self.interrupt = bytes([value]) if isinstance(value, int) else value
            tty.setraw(self._stdin_fd, termios.TCSANOW)
            self._gate, self._identity, self.master_fd = start_pty(
                command=(
                    "ssh",
                    "-tt",
                    "-e",
                    "none",
                    *BACKGROUND_OPTIONS[1:],
                    "--",
                    target,
                    path,
                    "machine",
                    "run",
                ),
                cwd=Path.cwd(),
                env=dict(os.environ),
                terminal_fds=TerminalFds(self._stdin_fd, self._stdout_fd, sys.stderr.fileno()),
                stderr_fd=write_fd,
            )
            self._running = True
            signal.signal(
                signal.SIGWINCH,
                lambda _n, _f: _sync_pty_winsize(
                    source_fd=self._stdout_fd, target_fd=self.master_fd
                ),
            )
            self._gate.open()
        except BaseException as exc:
            self.reap()
            if isinstance(exc, (OSError, termios.error)):
                raise SshUnavailable(f"can't start terminal SSH: {exc}") from exc
            raise
        finally:
            os.close(write_fd)

    def poll(self) -> int | None:
        if self._status is None:
            pid, status = os.waitpid(self._identity.pid, os.WNOHANG)
            if pid:
                self._status = os.waitstatus_to_exitcode(status)
                self._gate.stop()
        return self._status

    def wait(self, timeout: float | None = None) -> int:
        deadline = time.monotonic() + timeout if timeout is not None else float("inf")
        while (status := self.poll()) is None:
            if time.monotonic() >= deadline:
                raise subprocess.TimeoutExpired("ssh", timeout or 0)
            time.sleep(0.01)
        return status

    def close_stdin(self) -> None:
        # A PTY has no half-close. The terminal attachment keeps it until SSH exits.
        pass

    def reap(self) -> None:
        try:
            if self._running:
                if self.poll() is None:
                    os.kill(self._identity.pid, signal.SIGKILL)
                self.wait()
        finally:
            if self._running:
                self._gate.close()
                os.close(self.master_fd)
            self.stderr.close()
            signal.signal(signal.SIGWINCH, self._resize_handler)
            if self._attrs is not None:
                with suppress(OSError, termios.error):
                    termios.tcsetattr(self._stdin_fd, termios.TCSANOW, self._attrs)
