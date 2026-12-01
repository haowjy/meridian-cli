"""Client tool deadlines for the stdio server used by Claude and Codex."""

from __future__ import annotations

import math
import os
from collections.abc import Sequence

from meridian.lib.platform.python_module import module_argv

_CODEX_DEFAULT_SECONDS = 60.0
_CLAUDE_TOOL_DEFAULT_MS = 100_000_000
_CLAUDE_STDIO_IDLE_DEFAULT_MS = 1_800_000


def claude_stdio_argv() -> list[str]:
    return module_argv("meridian", "harness-mcp", "stdio", "claude")


def codex_stdio_argv(timeout_seconds: float | None = None) -> list[str]:
    argv = module_argv("meridian", "harness-mcp", "stdio")
    if timeout_seconds is not None:
        argv.append(str(timeout_seconds))
    return argv


def _claude_timeout_seconds() -> float:
    try:
        total = int(os.getenv("MCP_TOOL_TIMEOUT", ""))
    except ValueError:
        total = _CLAUDE_TOOL_DEFAULT_MS
    if total <= 0:
        total = _CLAUDE_TOOL_DEFAULT_MS
    try:
        idle = int(os.getenv("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", ""))
    except ValueError:
        idle = _CLAUDE_STDIO_IDLE_DEFAULT_MS
    return min(total, max(1000, idle)) / 1000 if idle != 0 else total / 1000


def run_stdio_command(args: Sequence[str]) -> None:
    from meridian.lib.mcp.server import run_stdio_server

    if not args:
        timeout_seconds = _CODEX_DEFAULT_SECONDS
    elif list(args) == ["claude"]:
        timeout_seconds = _claude_timeout_seconds()
    else:
        try:
            timeout_seconds = float(args[0])
        except ValueError:
            timeout_seconds = 0
        if len(args) != 1 or not math.isfinite(timeout_seconds) or timeout_seconds <= 0:
            raise SystemExit("Usage: meridian harness-mcp stdio [claude|TOOL_TIMEOUT_SECONDS]")
    run_stdio_server(tool_timeout_seconds=timeout_seconds)
