"""Serve the Meridian tool from this Python process.

Interactive agy needs it: the process also holds the session's rows. Every other launch runs
the Rust helper (``helper.py``) and comes here only when that binary is missing.
"""

from __future__ import annotations

import asyncio
import signal
from collections.abc import Awaitable, Callable, Mapping
from contextlib import AbstractAsyncContextManager
from pathlib import Path
from typing import Any

from anyio import CancelScope
from mcp.server.fastmcp import Context, FastMCP

from meridian.lib.core.logging import configure_logging
from meridian.lib.mcp.stdio import StdioMCP
from meridian.lib.mcp.tool import TOOL_NAME, prepare_command, tool_description
from meridian.lib.platform.python_module import module_argv

_OUTPUT_LIMIT = 256 * 1024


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
    resolve_call: Callable[[ToolContext], Awaitable[CallLocation]],
    lifespan: Callable[[FastMCP[Any]], AbstractAsyncContextManager[Any]] | None = None,
) -> FastMCP[Any]:
    server = StdioMCP("meridian", lifespan=lifespan)

    async def meridian(args: list[str], ctx: Context[Any, Any, Any]) -> str:
        command = prepare_command(args, tool_timeout_seconds=tool_timeout_seconds)
        env, cwd = await resolve_call(ctx)
        return await run_meridian(command, env=env, cwd=cwd)

    # Structured output repeats the text as structuredContent; Codex shows both to the model.
    server.add_tool(
        meridian,
        name=TOOL_NAME,
        description=tool_description(may_spawn=may_spawn),
        structured_output=False,
    )
    return server


def serve_stdio(server: FastMCP[Any]) -> None:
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

    asyncio.run(serve())
