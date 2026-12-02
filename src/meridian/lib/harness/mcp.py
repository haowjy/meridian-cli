"""Select the client deadline for a stand-alone Meridian stdio server."""

from collections.abc import Sequence


def run_stdio_command(args: Sequence[str]) -> None:
    from meridian.lib.core.caller_boundary import launcher_may_spawn
    from meridian.lib.mcp.server import build_server, serve_stdio

    match list(args):
        case [] | ["codex"]:
            from meridian.lib.harness.codex_settings import CODEX_TOOL_TIMEOUT_SECONDS

            timeout = CODEX_TOOL_TIMEOUT_SECONDS
        case ["claude"]:
            from meridian.lib.harness.claude_mcp import claude_tool_timeout_seconds

            timeout = claude_tool_timeout_seconds()
        case _:
            raise SystemExit("Usage: meridian harness-mcp stdio [codex|claude]")

    serve_stdio(
        build_server(
            tool_timeout_seconds=timeout,
            may_spawn=launcher_may_spawn(),
        )
    )
