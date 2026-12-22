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

from meridian.cli.bootstrap import extract_global_options
from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.command_resolution import InvocationResolutionError, resolve_invocation
from meridian.lib.core.logging import configure_logging
from meridian.lib.mcp.memory_watch import ReportTargets, watch_memory
from meridian.lib.mcp.stdio import StdioMCP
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
    if not descriptor.tool_admits(invocation.arguments):
        raise ToolError(
            f"Nothing ran: this tool only allows {_ALLOWED_COMMANDS}. "
            "Run other commands in your shell. If its sandbox or permissions refuse them too, "
            "ask the person running this session; do not bypass the sandbox."
        )
    if invocation.kind == "command" and invocation.command_path == ("spawn", "wait"):
        # Leave time for subprocess startup, checkpoint rendering and transport.
        budget = tool_timeout_seconds - min(15.0, tool_timeout_seconds / 2)
        # Carry the budget with argv so waits forwarded to another machine keep it.
        end = args.index("--") if "--" in args else len(args)
        args = [*args[:end], f"--tool-wait-budget-secs={budget}", *args[end:]]
    # Only agents call this tool, and a session started by hand carries no managed-session
    # env to say so: without the flag the command would render for a person.
    _, parsed = extract_global_options(
        args, normalize_output_format=lambda requested, _: requested or ""
    )
    return args if parsed.forced_render_mode is not None else ["--mode", "agent", *args]


async def _read_output(stream: asyncio.StreamReader) -> str:
    data = bytearray()
    truncated = False
    while chunk := await stream.read(64 * 1024):
        remaining = _OUTPUT_LIMIT - len(data)
        if remaining:
            data.extend(chunk[:remaining])
        if len(chunk) > remaining:
            truncated = True
    text = data.decode(errors="replace")
    return text + "\n[output truncated]" if truncated else text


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
    assert process is not None and process.stdout is not None and process.stderr is not None
    stdout = asyncio.create_task(_read_output(process.stdout))
    stderr = asyncio.create_task(_read_output(process.stderr))
    readers = (stdout, stderr)
    try:
        # Unlike gather(), wait() leaves the readers running on cancellation.
        done, _ = await asyncio.wait(readers, return_when=asyncio.FIRST_EXCEPTION)
        for reader in done:
            reader.result()
        exit_code = await process.wait()
    except BaseException:
        with CancelScope(shield=True):
            if process.returncode is None:
                process.kill()
            # Keep draining while the child exits, even if one reader failed.
            await asyncio.gather(*readers, return_exceptions=True)
            await process.wait()
        raise
    return format_result(stdout.result(), stderr.result(), exit_code)


def build_server(
    *,
    tool_timeout_seconds: float,
    may_spawn: bool = True,
    resolve_call: Callable[[ToolContext], Awaitable[CallLocation]] = _stdio_location,
    lifespan: Callable[[FastMCP[Any]], AbstractAsyncContextManager[Any]] | None = None,
) -> FastMCP[Any]:
    server = StdioMCP("meridian", lifespan=lifespan)

    async def meridian(args: list[str], ctx: Context[Any, Any, Any]) -> str:
        command = prepare_command(args, tool_timeout_seconds=tool_timeout_seconds)
        env, cwd = await resolve_call(ctx)
        return await run_meridian(command, env=env, cwd=cwd)

    spawn_hint = "Pass --bg when you spawn. " if may_spawn else ""
    # Structured output repeats the text as structuredContent; Codex shows both to the model.
    server.add_tool(
        meridian,
        name="meridian",
        description=f"{_TOOL_DESCRIPTION_PREFIX}{spawn_hint}Returns stdout, stderr and exit code.",
        structured_output=False,
    )
    return server


def serve_stdio(
    server: FastMCP[Any],
    *,
    report_targets: ReportTargets | None = None,
) -> None:
    configure_logging()

    async def serve() -> bool:
        loop = asyncio.get_running_loop()
        serving = loop.create_task(server.run_stdio_async())

        memory_stop = False

        def request_shutdown() -> None:
            nonlocal memory_stop
            memory_stop = True
            loop.call_soon_threadsafe(serving.cancel)

        loop.add_signal_handler(signal.SIGTERM, serving.cancel)
        try:
            with watch_memory(report_targets, request_shutdown):
                await serving
        except asyncio.CancelledError:
            pass
        finally:
            loop.remove_signal_handler(signal.SIGTERM)
        return memory_stop

    if asyncio.run(serve()):
        raise SystemExit(1)
