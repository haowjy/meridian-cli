"""Hand the ``meridian`` tool to the Rust helper, and admit and run each call it makes.

The helper (``crates/meridian-sync/src/bin/meridian-mcp.rs``) stays for the whole session. It
speaks MCP and starts one fixed command per call, ``meridian harness-mcp call``. That process
decides here whether the command may run, then becomes it, so the admission rules exist
only in Python.
"""

from __future__ import annotations

import json
import os
import sys
from collections.abc import Sequence
from pathlib import Path
from typing import NoReturn

from meridian.lib.platform import IS_WINDOWS
from meridian.lib.platform.python_module import installed_executable, module_argv

# A helper outlives an upgrade and calls the Python installed then. Bump this when the
# arguments or the answer change meaning; an unknown version is refused.
_CALL_VERSION = "1"


def serve_launched_tool(*, tool_timeout_seconds: float, fallback_cwd: Path) -> None:
    """Serve the tool with the identity this process inherited, until the harness closes stdin."""

    from meridian.lib.core.caller_boundary import launcher_may_spawn
    from meridian.lib.mcp.tool import command_dirs

    may_spawn = launcher_may_spawn()
    dirs = command_dirs(os.environ, fallback=fallback_cwd)
    problem = _become_helper(
        tool_timeout_seconds=tool_timeout_seconds, may_spawn=may_spawn, dirs=dirs
    )
    print(f"meridian: {problem}; serving the tool from Python.", file=sys.stderr)

    from meridian.lib.mcp.server import CallLocation, ToolContext, build_server, serve_stdio

    async def location(_: ToolContext) -> CallLocation:
        return os.environ, next((path for path in dirs if path.is_dir()), fallback_cwd)

    serve_stdio(
        build_server(
            tool_timeout_seconds=tool_timeout_seconds, may_spawn=may_spawn, resolve_call=location
        )
    )


def _become_helper(*, tool_timeout_seconds: float, may_spawn: bool, dirs: tuple[Path, ...]) -> str:
    """Replace this process with the helper; returns only when it can't, saying why."""

    from meridian.lib.mcp.tool import TOOL_NAME, ToolArguments, tool_description

    binary = None if IS_WINDOWS else installed_executable("meridian-mcp")
    if binary is None:
        return "meridian-mcp is not installed beside this Python"
    # Any local user can read these arguments: never put environment values here.
    config = {
        "tool": {
            "name": TOOL_NAME,
            "description": tool_description(may_spawn=may_spawn),
            "inputSchema": ToolArguments.model_json_schema(),
        },
        "command": module_argv(
            "meridian", "harness-mcp", "call", _CALL_VERSION, str(tool_timeout_seconds)
        ),
        "dirs": [str(path) for path in dirs],
    }
    try:
        os.execv(binary, [binary.encode(), json.dumps(config, ensure_ascii=False).encode()])
    except (OSError, UnicodeEncodeError) as exc:  # The latter: a directory name that isn't UTF-8.
        return f"{binary} can't start ({exc})"


def admit_call(argv: Sequence[str]) -> list[str]:
    """The CLI arguments of an admitted call; a refused one is answered and exits.

    ``argv`` is ``VERSION TIMEOUT args -- ARG...``, or ``VERSION TIMEOUT invalid -- JSON`` for
    input that is no list of strings, which only gets its error explained. Stdin is a socket that
    carries the answer to the helper and nothing back. If the answer can't be written the
    helper is gone, and the error ends this process before the command starts.
    """

    from pydantic import ValidationError

    from meridian.lib.mcp.tool import CommandRefused, ToolArguments, prepare_command

    match list(argv):
        case [version, timeout, "args", "--", *args] if version == _CALL_VERSION:
            try:
                command = prepare_command(args, tool_timeout_seconds=float(timeout))
            except CommandRefused as exc:
                _refuse(str(exc))
        case [version, _, "invalid", "--", raw] if version == _CALL_VERSION:
            try:
                ToolArguments.model_validate(json.loads(raw))
            except ValidationError as exc:
                _refuse(str(exc))
            _refuse("Nothing ran: args must be a list of strings.")
        case _:
            _refuse(
                "Nothing ran: Meridian changed since this session's tool started. "
                "Ask the person running this session to restart it."
            )
    _answer({})
    devnull = os.open(os.devnull, os.O_RDONLY)
    os.dup2(devnull, 0)
    os.close(devnull)
    return command


def _refuse(text: str) -> NoReturn:
    _answer({"refused": text})
    raise SystemExit(1)


def _answer(answer: dict[str, str]) -> None:
    with os.fdopen(os.dup(0), "wb") as channel:
        channel.write(json.dumps(answer).encode())


__all__ = ["admit_call", "serve_launched_tool"]
