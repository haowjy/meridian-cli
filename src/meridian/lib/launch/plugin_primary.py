"""Terminal execution and option validation for plugin-held interactive primaries."""

from __future__ import annotations

import errno
import os
import select
import signal
import subprocess
import sys
from collections.abc import Callable, Mapping, Sequence
from contextlib import closing, suppress
from pathlib import Path

from meridian.lib.core.overrides import RUNTIME_OVERRIDE_ENV_VARS
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import PluginPrimaryPorts
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.constants import BLOCKED_CHILD_ENV_VARS
from meridian.lib.launch.env import inherit_child_env
from meridian.lib.platform.python_module import isolated_script_argv
from meridian.lib.platform.signals import (
    STOP_SIGNALS,
    SignalCallbackReceiver,
    signal_coordinator,
    signal_to_exit_code,
)
from meridian.lib.telemetry.router import get_global_router


def refuse_unreachable_options(
    harness: str,
    given: Mapping[str, bool],
    passthrough: tuple[str, ...],
    ports: PluginPrimaryPorts,
) -> None:
    """Refuse the options the harness's launch command cannot honour, each with its reason."""

    problems = [
        f"{flag}: {ports.refused_options[flag]}"
        for flag, present in given.items()
        if present and flag in ports.refused_options
    ]
    problems.extend(
        f"{flag}: {reason}"
        for flag, reason in ports.refused_passthrough.items()
        if any(arg.split("=", 1)[0] == flag for arg in passthrough)
    )
    if problems:
        raise ValueError(
            f"`meridian {harness}` uses a plugin-held session and cannot honour:\n  "
            + "\n  ".join(problems)
        )


def require_terminal(harness: str) -> None:
    """Refuse before launch when the harness's TUI has no terminal to draw on."""

    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        raise ValueError(
            f"`meridian {harness}` needs a terminal: {harness} is an interactive session and "
            "fails without one. For headless work use `meridian spawn -a <agent>`."
        )


def run_plugin_primary(
    harness: HarnessId,
    command: Sequence[str],
    *,
    cwd: Path,
    overlay: Mapping[str, str],
    resume_chats: Callable[[int], tuple[str, ...]],
) -> tuple[int, tuple[str, ...]]:
    """Run the TUI in the shell's foreground job, without a Meridian runner."""

    adapter = get_default_harness_registry().get_subprocess_harness(harness)
    env = inherit_child_env(
        os.environ,
        overlay,
        blocked=(
            BLOCKED_CHILD_ENV_VARS | adapter.blocked_child_env_vars() | RUNTIME_OVERRIDE_ENV_VARS
        ),
    )
    read_fd, write_fd = os.pipe()
    gate_writer = [write_fd]
    pending_stop: signal.Signals | None = None
    child_pid: int | None = None
    owns_linux_terminal = sys.platform == "linux" and os.getsid(0) == os.getpid()
    sent_hangup = False

    def close_gate() -> None:
        # Take the fd once even if a signal interrupts the regular close path.
        with suppress(IndexError):
            os.close(gate_writer.pop())

    def receive(signum: signal.Signals) -> None:
        # Catch Ctrl-C rather than leave it ignored across exec.
        nonlocal pending_stop, sent_hangup
        if signum in STOP_SIGNALS and gate_writer:
            pending_stop = pending_stop or signum
            close_gate()

        # Linux sends a PTY close to its session leader. With no shell or bridge to
        # relay that HUP to the job, the unreaped child otherwise never receives it.
        if (
            signum == signal.SIGHUP
            and owns_linux_terminal
            and child_pid is not None
            and not sent_hangup
            and not os.isatty(1)
        ):
            sent_hangup = True
            with suppress(ProcessLookupError):
                os.kill(child_pid, signum)

    receiver = SignalCallbackReceiver(
        target_signals=(signal.SIGINT, *STOP_SIGNALS), callback=receive
    )
    coordinator = signal_coordinator()
    try:
        with os.fdopen(read_fd, "rb", buffering=0) as gate_reader:
            coordinator.register_receiver(receiver)
            if pending_stop is not None:
                return signal_to_exit_code(pending_stop), ()
            with subprocess.Popen(
                isolated_script_argv(
                    Path(__file__).with_name("foreground_exec.py"),
                    str(read_fd),
                    str(os.getpid()),
                    *command,
                ),
                cwd=cwd,
                env=env,
                pass_fds=(read_fd,),
            ) as child:
                child_pid = child.pid
                released = False
                try:
                    try:
                        gate_reader.close()
                        if pending_stop is None:
                            os.write(write_fd, b"1")
                            released = True
                    except OSError as exc:
                        if not (
                            exc.errno == errno.EPIPE
                            or (exc.errno == errno.EBADF and pending_stop is not None)
                        ):
                            raise
                    finally:
                        close_gate()

                    _wait_for_exit(child.pid)
                    chats = resume_chats(child.pid) if released else ()
                finally:
                    child_pid = None
                status = child.wait()
                if not released and pending_stop is not None:
                    return signal_to_exit_code(pending_stop), ()
                return status, chats
    finally:
        close_gate()
        coordinator.unregister_receiver(receiver)
        get_global_router().close()


def _wait_for_exit(pid: int) -> None:
    # The plugin's sweep can delete an exited process's records as soon as the
    # PID/birth disappears. Read them before reaping, while that identity still exists.
    if sys.platform == "darwin":
        # select.kqueue is not a context manager.
        with closing(select.kqueue()) as queue:
            event = select.kevent(pid, filter=select.KQ_FILTER_PROC, fflags=select.KQ_NOTE_EXIT)
            with suppress(ProcessLookupError):  # The child may already be a zombie.
                queue.control([event], 1)
    else:
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)


__all__ = [
    "refuse_unreachable_options",
    "require_terminal",
    "run_plugin_primary",
]
