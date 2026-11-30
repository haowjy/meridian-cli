from __future__ import annotations

import os
import re
import struct
import sys
import threading
from contextlib import ExitStack, suppress
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, BinaryIO

from meridian.lib.platform import IS_WINDOWS, fcntl, pty, select, termios, tty
from meridian.lib.platform.launch_gate import LaunchGate, ProcessIdentity

from .ports import TUI_TERMINATE_GRACE_SECONDS, LaunchedProcess, ProcessLauncher, TerminalFds

_MOUSE_MODE_RESET_SEQUENCE = b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l"
_ALTERNATE_SCREEN_EXIT_SEQUENCE = b"\x1b[?1049l"
_CURSOR_SHOW_SEQUENCE = b"\x1b[?25h"
_ALTERNATE_SCREEN_TRANSITION = re.compile(rb"\x1b\[\?(?:47|1047|1049)([hl])")
_ALTERNATE_SCREEN_TAIL_LENGTH = len(_ALTERNATE_SCREEN_EXIT_SEQUENCE) - 1


@dataclass
class _AlternateScreenState:
    """Track the child's alternate-screen state across PTY read boundaries."""

    enabled: bool = False
    _tail: bytes = b""

    def observe(self, chunk: bytes) -> None:
        data = self._tail + chunk
        for match in _ALTERNATE_SCREEN_TRANSITION.finditer(data):
            self.enabled = match.group(1) == b"h"
        self._tail = data[-_ALTERNATE_SCREEN_TAIL_LENGTH:]


def can_use_pty() -> bool:
    return not IS_WINDOWS and sys.stdin.isatty() and sys.stdout.isatty()


def _close_terminal_fds(terminal_fds: TerminalFds) -> None:
    for fd in (terminal_fds.stdin, terminal_fds.stdout, terminal_fds.stderr):
        with suppress(OSError):
            os.close(fd)


def _duplicate_terminal_fds(terminal_fds: TerminalFds) -> TerminalFds:
    duplicates: list[int] = []
    try:
        for fd in (terminal_fds.stdin, terminal_fds.stdout, terminal_fds.stderr):
            duplicates.append(os.dup(fd))
    except BaseException:
        for fd in duplicates:
            with suppress(OSError):
                os.close(fd)
        raise
    return TerminalFds(
        stdin=duplicates[0],
        stdout=duplicates[1],
        stderr=duplicates[2],
    )


def _read_winsize(fd: int) -> bytes | None:

    try:
        return fcntl.ioctl(fd, termios.TIOCGWINSZ, struct.pack("HHHH", 0, 0, 0, 0))
    except OSError:
        return None


def _sync_pty_winsize(*, source_fd: int, target_fd: int) -> None:

    winsize = _read_winsize(source_fd)
    if winsize is None:
        return
    try:
        fcntl.ioctl(target_fd, termios.TIOCSWINSZ, winsize)
    except OSError:
        return


def _copy_primary_pty_output(
    *,
    child_pid: int,
    master_fd: int,
    output_log_path: Path | None,
    terminal_fds: TerminalFds,
    wait_cancelled: threading.Event | None = None,
) -> int | None:
    stdin_fd = terminal_fds.stdin
    stdout_fd = terminal_fds.stdout
    stdin_open = True
    saved_tty_attrs: Any = None
    last_forwarded_winsize: bytes | None = None
    alternate_screen = _AlternateScreenState()

    try:
        try:
            if os.isatty(stdin_fd):
                saved_tty_attrs = termios.tcgetattr(stdin_fd)
                tty.setraw(stdin_fd)
        except (OSError, termios.error):
            stdin_open = False
        with ExitStack() as stack:
            output_handle: BinaryIO | None = None
            if output_log_path is not None:
                output_log_path.parent.mkdir(parents=True, exist_ok=True)
                output_handle = stack.enter_context(output_log_path.open("wb"))

            while True:
                if wait_cancelled is not None and wait_cancelled.is_set():
                    return None
                winsize = _read_winsize(stdout_fd)
                if winsize is not None and winsize != last_forwarded_winsize:
                    try:
                        fcntl.ioctl(master_fd, termios.TIOCSWINSZ, winsize)
                    except OSError:
                        pass
                    else:
                        last_forwarded_winsize = winsize
                fds = [master_fd]
                if stdin_open:
                    fds.append(stdin_fd)
                try:
                    ready, _, _ = select.select(fds, [], [], 0.1)
                except OSError:
                    if stdin_open:
                        stdin_open = False
                        continue
                    break

                if master_fd in ready:
                    try:
                        chunk = os.read(master_fd, 4096)
                    except OSError:
                        chunk = b""
                    if not chunk:
                        break
                    if output_handle is not None:
                        output_handle.write(chunk)
                        output_handle.flush()
                    alternate_screen.observe(chunk)
                    try:
                        os.write(stdout_fd, chunk)
                    except OSError:
                        break

                if stdin_open and stdin_fd in ready:
                    try:
                        data = os.read(stdin_fd, 1024)
                    except OSError:
                        stdin_open = False
                        continue
                    if not data:
                        stdin_open = False
                    else:
                        try:
                            os.write(master_fd, data)
                        except OSError:
                            stdin_open = False
                            continue
    finally:
        if saved_tty_attrs is not None:
            with suppress(OSError, termios.error):
                termios.tcsetattr(stdin_fd, termios.TCSADRAIN, saved_tty_attrs)
        with suppress(OSError):
            if os.isatty(stdout_fd):
                os.write(
                    stdout_fd,
                    _MOUSE_MODE_RESET_SEQUENCE
                    + (_ALTERNATE_SCREEN_EXIT_SEQUENCE if alternate_screen.enabled else b"")
                    + _CURSOR_SHOW_SEQUENCE,
                )

    if wait_cancelled is not None and wait_cancelled.is_set():
        return None
    _, status = os.waitpid(child_pid, 0)
    return os.waitstatus_to_exitcode(status)


@dataclass
class _RunningPtyProcess:
    identity: ProcessIdentity
    master_fd: int
    output_log_path: Path | None
    relay_terminal_fds: TerminalFds
    gate: LaunchGate
    wait_cancelled: threading.Event = field(default_factory=threading.Event)

    def wait(self) -> LaunchedProcess:
        reaped_code: int | None = None
        try:
            if self.wait_cancelled.is_set():
                self.gate.close()
                _, status = os.waitpid(self.identity.pid, 0)
                reaped_code = os.waitstatus_to_exitcode(status)
                return LaunchedProcess(exit_code=reaped_code, pid=self.identity.pid)
            self.gate.open()
            reaped_code = _copy_primary_pty_output(
                child_pid=self.identity.pid,
                master_fd=self.master_fd,
                output_log_path=self.output_log_path,
                terminal_fds=self.relay_terminal_fds,
                wait_cancelled=self.wait_cancelled,
            )
            return LaunchedProcess(
                exit_code=reaped_code if reaped_code is not None else 130, pid=self.identity.pid
            )
        finally:
            self.gate.release_after_reap(reaped_code)
            with suppress(OSError):
                os.close(self.master_fd)
            _close_terminal_fds(self.relay_terminal_fds)

    def terminate(self) -> None:
        self.gate.close()

    def cancel_wait(self) -> None:
        self.wait_cancelled.set()


def start_pty(
    *,
    command: tuple[str, ...],
    cwd: Path,
    env: dict[str, str],
    terminal_fds: TerminalFds,
    stderr_fd: int | None = None,
) -> tuple[LaunchGate, ProcessIdentity, int]:
    """Start a gated child on a controlling PTY; its owner relays and reaps it."""
    gate = LaunchGate(grace_seconds=TUI_TERMINATE_GRACE_SECONDS)
    try:
        launch = gate.spawn_kwargs(command, env, cwd=cwd)
        command, env = launch["args"], launch["env"]
        master_fd, slave_fd = pty.openpty()
    except BaseException:
        gate.close()
        raise
    try:
        _sync_pty_winsize(source_fd=terminal_fds.stdout, target_fd=master_fd)
        child_pid = os.fork()
    except BaseException:
        os.close(master_fd)
        os.close(slave_fd)
        gate.close()
        raise
    if child_pid == 0:
        try:
            os.close(master_fd)
            os.login_tty(slave_fd)
            if stderr_fd is not None:
                os.dup2(stderr_fd, 2)
            os.chdir(cwd)
            gate.prepare_pty_exec()
            os.execvpe(command[0], command, env)
        except FileNotFoundError:
            os._exit(127)
        except Exception:
            os._exit(1)

    os.close(slave_fd)
    try:
        identity = gate.adopt(child_pid)
    except BaseException:
        os.close(master_fd)
        gate.close()
        raise
    return gate, identity, master_fd


class PtyProcessLauncher(ProcessLauncher):
    """Unix PTY launcher with optional output capture."""

    def start(
        self,
        *,
        command: tuple[str, ...],
        cwd: Path,
        env: dict[str, str],
        output_log_path: Path | None,
        terminal_fds: TerminalFds,
    ) -> _RunningPtyProcess:
        if IS_WINDOWS:
            raise RuntimeError("PTY launcher is not available on Windows")

        relay_terminal_fds = _duplicate_terminal_fds(terminal_fds)
        try:
            gate, identity, master_fd = start_pty(
                command=command,
                cwd=cwd,
                env=env,
                terminal_fds=terminal_fds,
            )
            return _RunningPtyProcess(
                identity=identity,
                gate=gate,
                master_fd=master_fd,
                output_log_path=output_log_path,
                relay_terminal_fds=relay_terminal_fds,
            )
        except BaseException:
            _close_terminal_fds(relay_terminal_fds)
            raise


__all__ = [
    "PtyProcessLauncher",
    "_sync_pty_winsize",
    "can_use_pty",
    "start_pty",
]
