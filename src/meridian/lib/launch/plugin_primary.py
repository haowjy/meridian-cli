"""Exec and option validation for plugin-held interactive primaries."""

from __future__ import annotations

import os
import sys
from collections.abc import Mapping, Sequence
from contextlib import suppress
from pathlib import Path

from meridian.lib.core.overrides import RUNTIME_OVERRIDE_ENV_VARS
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import PluginPrimaryPorts
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.constants import BLOCKED_CHILD_ENV_VARS
from meridian.lib.launch.env import inherit_child_env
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
    """Refuse before exec when the harness's TUI has no terminal to draw on."""

    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        raise ValueError(
            f"`meridian {harness}` needs a terminal: {harness} is an interactive session and "
            "fails without one. For headless work use `meridian spawn -a <agent>`."
        )


def exec_plugin_primary(
    harness: HarnessId, command: Sequence[str], *, cwd: Path, overlay: Mapping[str, str]
) -> None:
    """Replace this process with the harness's command.

    The environment is the one every runner launch gives its child, plus the adapter's
    overlay: ``MERIDIAN_SECRET_*``, the caller's session variables and a machine call's
    marker stay behind, and no descriptor beyond stdio (a machine call's carried-text file)
    reaches the harness.
    """

    adapter = get_default_harness_registry().get_subprocess_harness(harness)
    env = inherit_child_env(
        os.environ,
        overlay,
        blocked=(
            BLOCKED_CHILD_ENV_VARS | adapter.blocked_child_env_vars() | RUNTIME_OVERRIDE_ENV_VARS
        ),
    )
    for fd in (int(name) for name in os.listdir("/dev/fd")):
        if fd > 2:
            with suppress(OSError):  # the listing's own descriptor is already closed
                os.set_inheritable(fd, False)
    get_global_router().close()
    os.chdir(cwd)
    os.execvpe(command[0], list(command), env)


__all__ = [
    "exec_plugin_primary",
    "refuse_unreachable_options",
    "require_terminal",
]
