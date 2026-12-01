"""Run the allowed Meridian commands over MCP without a shell."""

from __future__ import annotations

import asyncio
import os
import signal
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from anyio import CancelScope
from mcp.server.fastmcp import FastMCP
from mcp.server.fastmcp.exceptions import ToolError

from meridian.command_resolution import InvocationResolutionError, resolve_invocation
from meridian.lib.config.loader import load_config
from meridian.lib.core.logging import configure_logging
from meridian.lib.core.permission_policy import OUTSIDE_SANDBOX_COMMANDS
from meridian.lib.platform.python_module import module_argv

_ESCAPING_COMMANDS = ", ".join(grant.command for grant in OUTSIDE_SANDBOX_COMMANDS)
_ALLOWED_COMMANDS = (
    f"{_ESCAPING_COMMANDS}, commands that only read (list, show, status, check), and help"
)
TOOL_DESCRIPTION = (
    f"Run Meridian outside the harness sandbox. Allowed: {_ALLOWED_COMMANDS}. "
    'Pass the argument list after `meridian`; start with ["-h"]. '
    "Spawning and messaging are real actions. Returns stdout, stderr and exit code."
)
_OUTPUT_LIMIT = 256 * 1024


@dataclass(frozen=True)
class CheckedCommand:
    args: tuple[str, ...]
    auto_bg_candidate: bool


def check_command(args: list[str]) -> CheckedCommand:
    try:
        invocation = resolve_invocation(args)
    except InvocationResolutionError as exc:
        raise ToolError(f"Nothing ran: {exc}") from None
    descriptor = invocation.descriptor
    if descriptor is None:
        raise ToolError(
            "Nothing ran: command has no catalog descriptor; ask the person running this session."
        )
    path = ("meridian", *descriptor.command_path)
    if descriptor.effect != "none" and not any(
        path == (words := tuple(grant.command.split()))
        or (grant.match == "prefix" and path[: len(words)] == words)
        for grant in OUTSIDE_SANDBOX_COMMANDS
    ):
        raise ToolError(
            f"Nothing ran: this tool only allows {_ALLOWED_COMMANDS} outside the harness sandbox. "
            "Ask the person running this session to run other commands; do not bypass the sandbox."
        )
    return CheckedCommand(
        tuple(args),
        auto_bg_candidate=(
            invocation.kind == "command"
            and invocation.command_path == ("spawn",)
            and not invocation.arguments.get("dry_run")
            and "background" not in invocation.arguments
        ),
    )


def _clip(data: bytes) -> str:
    text = data[:_OUTPUT_LIMIT].decode(errors="replace")
    return text + "\n[output truncated]" if len(data) > _OUTPUT_LIMIT else text


def format_result(stdout: str, stderr: str, exit_code: int) -> str:
    parts = [stdout.rstrip("\n")] if stdout.strip() else []
    if stderr.strip():
        parts.append(f"[stderr]\n{stderr.rstrip(chr(10))}")
    parts.append(f"[exit code {exit_code}]")
    return "\n".join(parts)


def _resolve_cwd(env: Mapping[str, str]) -> Path:
    if (task_dir := env.get("MERIDIAN_TASK_DIR")) and (path := Path(task_dir)).is_dir():
        return path
    cwd = Path.cwd()
    return cwd.parent if cwd.name == ".agy" else cwd


async def run_meridian(
    command: CheckedCommand, *, env: Mapping[str, str], cwd: Path | None = None
) -> str:
    cwd = cwd if cwd is not None else _resolve_cwd(env)
    args = list(command.args)
    detached = False
    if command.auto_bg_candidate:
        project_dir = env.get("MERIDIAN_PROJECT_DIR")
        if load_config(Path(project_dir) if project_dir else cwd).mcp_auto_bg:
            # Any args after the separator belong to the harness, not to Meridian.
            args.insert(args.index("--") if "--" in args else len(args), "--bg")
            detached = True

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
    code = process.returncode or 0
    result = format_result(_clip(out), _clip(err), code)
    if detached and code == 0:
        return (
            "Spawn detached so this tool call does not block. "
            "Collect it with `meridian spawn wait <id>`.\n" + result
        )
    return result


def build_stdio_server() -> FastMCP[Any]:
    server = FastMCP("meridian")

    async def meridian(args: list[str]) -> str:
        return await run_meridian(check_command(args), env=os.environ)

    server.add_tool(meridian, name="meridian", description=TOOL_DESCRIPTION)
    return server


def serve_stdio(server: FastMCP[Any]) -> None:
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


def run_stdio_server() -> None:
    configure_logging()
    serve_stdio(build_stdio_server())
