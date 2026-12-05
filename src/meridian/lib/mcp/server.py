"""Run the allowed Meridian commands over MCP without a shell."""

from __future__ import annotations

import asyncio
import os
import signal
from collections.abc import Awaitable, Callable, Mapping
from contextlib import AbstractAsyncContextManager
from pathlib import Path
from typing import Any

from anyio import CancelScope
from mcp.server.fastmcp import Context, FastMCP
from mcp.server.fastmcp.exceptions import ToolError

from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.command_resolution import InvocationResolutionError, resolve_invocation
from meridian.lib.core.logging import configure_logging
from meridian.lib.mcp.memory_watch import HeldConversation, watch_memory
from meridian.lib.platform.python_module import module_argv

_ACTION_GROUPS = ", ".join(
    dict.fromkeys(
        descriptor.command_path[0]
        for descriptor in COMMAND_CATALOG.all_descriptors()
        if descriptor.tool_allowed and descriptor.effect == "acts"
    )
)
_ALLOWED_COMMANDS = f"reads, help, and selected actions under {_ACTION_GROUPS}"
_TOOL_DESCRIPTION_PREFIX = (
    f"Run Meridian outside the harness sandbox. Allowed: {_ALLOWED_COMMANDS}. "
    'Pass the argument list after `meridian`; start with ["-h"]. '
)
_OUTPUT_LIMIT = 256 * 1024


def prepare_command(args: list[str], *, tool_timeout_seconds: float) -> list[str]:
    args = args or ["-h"]
    try:
        invocation = resolve_invocation(args)
    except InvocationResolutionError as exc:
        raise ToolError(f"Nothing ran: {exc}") from None
    descriptor = invocation.descriptor
    if descriptor is None:
        raise ToolError(
            "Nothing ran: command has no catalog descriptor; ask the person running this session."
        )
    if not descriptor.tool_allowed or any(
        name in invocation.arguments for name in descriptor.tool_excluded_options
    ):
        raise ToolError(
            f"Nothing ran: this tool only allows {_ALLOWED_COMMANDS} outside the harness sandbox. "
            "Ask the person running this session to run other commands; do not bypass the sandbox."
        )
    if invocation.kind == "command" and invocation.command_path == ("spawn", "wait"):
        # Leave time for subprocess startup, checkpoint rendering and transport.
        budget = tool_timeout_seconds - min(15.0, tool_timeout_seconds / 2)
        # Carry the budget with argv so waits forwarded to another machine keep it.
        end = args.index("--") if "--" in args else len(args)
        return [*args[:end], f"--tool-wait-budget-secs={budget}", *args[end:]]
    return args


def _clip(data: bytes) -> str:
    text = data[:_OUTPUT_LIMIT].decode(errors="replace")
    return text + "\n[output truncated]" if len(data) > _OUTPUT_LIMIT else text


def format_result(stdout: str, stderr: str, exit_code: int) -> str:
    parts = [stdout.rstrip("\n")] if stdout.strip() else []
    if stderr.strip():
        parts.append(f"[stderr]\n{stderr.rstrip(chr(10))}")
    parts.append(f"[exit code {exit_code}]")
    return "\n".join(parts)


type ToolContext = Context[Any, Any, Any]
type CallLocation = tuple[Mapping[str, str], Path]


def task_cwd(env: Mapping[str, str], *, fallback: Path) -> Path:
    if (task_dir := env.get("MERIDIAN_TASK_DIR")) and (path := Path(task_dir)).is_dir():
        return path
    return fallback


async def _stdio_location(_: ToolContext) -> CallLocation:
    return os.environ, task_cwd(os.environ, fallback=Path.cwd())


async def run_meridian(args: list[str], *, env: Mapping[str, str], cwd: Path) -> str:
    # MCP cancels through AnyIO scopes. Get the child handle before accepting
    # cancellation and reap the child before leaving the cancelled scope.
    process: asyncio.subprocess.Process | None = None
    with CancelScope(shield=True):
        process = await asyncio.create_subprocess_exec(
            *module_argv("meridian", *args),
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            env=dict(env),
            cwd=cwd,
        )
    assert process is not None
    try:
        out, err = await process.communicate()
    except BaseException:
        with CancelScope(shield=True):
            if process.returncode is None:
                process.kill()
            await process.communicate()
        raise
    return format_result(_clip(out), _clip(err), process.returncode or 0)


def build_server(
    *,
    tool_timeout_seconds: float,
    may_spawn: bool = True,
    resolve_call: Callable[[ToolContext], Awaitable[CallLocation]] = _stdio_location,
    lifespan: Callable[[FastMCP[Any]], AbstractAsyncContextManager[Any]] | None = None,
) -> FastMCP[Any]:
    server = FastMCP("meridian", lifespan=lifespan)

    async def meridian(args: list[str], ctx: Context[Any, Any, Any]) -> str:
        command = prepare_command(args, tool_timeout_seconds=tool_timeout_seconds)
        env, cwd = await resolve_call(ctx)
        return await run_meridian(command, env=env, cwd=cwd)

    spawn_hint = "Pass --bg when you spawn. " if may_spawn else ""
    server.add_tool(
        meridian,
        name="meridian",
        description=f"{_TOOL_DESCRIPTION_PREFIX}{spawn_hint}Returns stdout, stderr and exit code.",
    )
    return server


def serve_stdio(
    server: FastMCP[Any],
    *,
    held_conversations: Callable[[], tuple[HeldConversation, ...]] | None = None,
) -> None:
    configure_logging()

    async def serve() -> None:
        loop = asyncio.get_running_loop()
        serving = loop.create_task(server.run_stdio_async())
        loop.add_signal_handler(signal.SIGTERM, serving.cancel)
        try:
            await serving
        except asyncio.CancelledError:
            pass
        finally:
            loop.remove_signal_handler(signal.SIGTERM)

    with watch_memory(held_conversations):
        asyncio.run(serve())
