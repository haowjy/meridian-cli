"""Argv entry for the ``agy`` commands that run before the full CLI loads.

``harness-hook`` runs before every model call and at the end of every turn of a person's
TUI, so it and ``harness-mcp`` are dispatched from ``cli/entrypoint.py`` (through
``harness/plugin_hosted.py``) like ``--version``, importing nothing beyond this package.
"""

from __future__ import annotations

import sys
from collections.abc import Sequence

HOOK_EVENTS = ("SessionStart", "PreInvocation", "Stop")
_HOOK_USAGE = f"usage: meridian harness-hook agy <{'|'.join(HOOK_EVENTS)}> --agy-pid PID\n"


def run_command(argv: Sequence[str]) -> int:
    if argv[0] == "harness-mcp":
        import os

        from meridian.lib.harness.agy.state import RUNNER_ENV

        if os.environ.get(RUNNER_ENV):
            _serve_runner_tool()
        else:
            from meridian.lib.harness.agy.mcp_server import run_server

            run_server()
        return 0
    return _run_hook(list(argv[2:]))


def _serve_runner_tool() -> None:
    """A spawn's runner holds its row, so its tool needs no server state."""

    from pathlib import Path

    from meridian.lib.harness.agy.state import TOOL_TIMEOUT_SECONDS
    from meridian.lib.mcp.helper import serve_launched_tool

    cwd = Path.cwd()
    # A project still carrying the legacy plugin starts its copy in .agy, not the workspace.
    fallback = cwd.parent if cwd.name == ".agy" else cwd
    serve_launched_tool(tool_timeout_seconds=TOOL_TIMEOUT_SECONDS, fallback_cwd=fallback)


def _run_hook(args: list[str]) -> int:
    event = args[0] if args else ""
    agy_pid = _flag(args, "--agy-pid")
    if event not in HOOK_EVENTS or agy_pid is None or not agy_pid.isdigit():
        sys.stderr.write(_HOOK_USAGE)
        return 2
    from meridian.lib.harness.agy.hook import run_hook

    reply = run_hook(event, int(agy_pid), sys.stdin.read())
    if reply is not None:
        sys.stdout.write(reply)
    return 0


def _flag(args: list[str], name: str) -> str | None:
    return args[args.index(name) + 1] if name in args[:-1] else None


__all__ = ["HOOK_EVENTS", "run_command"]
