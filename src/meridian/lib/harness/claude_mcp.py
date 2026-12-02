"""Claude Code's Meridian MCP registration and client deadline."""

import os

from meridian.lib.platform.python_module import module_argv

MERIDIAN_MCP_TOOL = "mcp__meridian__meridian"
_CLAUDE_TOOL_DEFAULT_MS = 100_000_000
_CLAUDE_STDIO_IDLE_DEFAULT_MS = 1_800_000


CLAUDE_MCP_ARGS = ("harness-mcp", "stdio", "claude")


def claude_stdio_argv() -> list[str]:
    return module_argv("meridian", *CLAUDE_MCP_ARGS)


def claude_tool_timeout_seconds() -> float:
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
