"""Terminal execution and option validation for plugin-held interactive primaries."""

from __future__ import annotations

import os
import signal
import subprocess
import sys
import time
from collections.abc import Callable, Mapping, Sequence
from contextlib import suppress
from pathlib import Path

import psutil

from meridian.lib.core.overrides import RUNTIME_OVERRIDE_ENV_VARS
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import PluginPrimaryPorts
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.constants import BLOCKED_CHILD_ENV_VARS
from meridian.lib.launch.env import inherit_child_env
from meridian.lib.platform.signals import STOP_SIGNALS, SignalCallbackReceiver, signal_coordinator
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
    resume_chat: Callable[[int], str | None],
) -> tuple[int, str | None]:
    """Run the TUI in the shell's foreground job, without a Meridian runner."""

    adapter = get_default_harness_registry().get_subprocess_harness(harness)
    env = inherit_child_env(
        os.environ,
        overlay,
        blocked=(
            BLOCKED_CHILD_ENV_VARS | adapter.blocked_child_env_vars() | RUNTIME_OVERRIDE_ENV_VARS
        ),
    )
    get_global_router().close()

    child_pid: int | None = None
    pending_stop: signal.Signals | None = None

    def receive(signum: signal.Signals) -> None:
        # Ctrl-C belongs to the TUI. Catch rather than ignore it so exec resets the
        # child's disposition. HUP/TERM sent to Meridian alone must also reach the TUI.
        if signum == signal.SIGINT:
            return
        nonlocal pending_stop
        if child_pid is None:
            pending_stop = signum
            return
        with suppress(ProcessLookupError):
            os.kill(child_pid, signum)

    receiver = SignalCallbackReceiver(
        target_signals=(signal.SIGINT, *STOP_SIGNALS), callback=receive
    )
    coordinator = signal_coordinator()
    coordinator.register_receiver(receiver)
    try:
        with subprocess.Popen(command, cwd=cwd, env=env, close_fds=True) as child:
            child_pid = child.pid
            try:
                if pending_stop is not None:
                    receive(pending_stop)
                _wait_for_exit(child.pid)
                chat_id = resume_chat(child.pid)
            finally:
                child_pid = None
            return child.wait(), chat_id
    finally:
        coordinator.unregister_receiver(receiver)


def _wait_for_exit(pid: int) -> None:
    # The plugin's sweep can delete an exited process's records as soon as the
    # PID/birth disappears. Read them before reaping, while that identity still exists.
    if sys.platform == "darwin":
        # Python on macOS has no waitid.
        process = psutil.Process(pid)
        while process.status() != psutil.STATUS_ZOMBIE:
            time.sleep(0.05)
    else:
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)


__all__ = [
    "refuse_unreachable_options",
    "require_terminal",
    "run_plugin_primary",
]
