"""The ``meridian`` tool's contract: what it says, what it admits and where a command runs.

Every command call loads this module, so it never imports the MCP SDK.
"""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path

from pydantic import BaseModel, Field

from meridian.cli.bootstrap import extract_global_options
from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.command_resolution import InvocationResolutionError, resolve_invocation

TOOL_NAME = "meridian"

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


class CommandRefused(Exception):
    """The tool ran nothing; the text says why and is shown to the model."""


# The model sees this schema, and a docstring would be part of it. The titles are the ones the
# MCP SDK derives in ``server.py``.
class ToolArguments(BaseModel):
    model_config = {"title": "meridianArguments"}

    args: list[str] = Field(title="Args")


def tool_description(*, may_spawn: bool) -> str:
    spawn_hint = "Pass --bg when you spawn. " if may_spawn else ""
    return f"{_TOOL_DESCRIPTION_PREFIX}{spawn_hint}Returns stdout, stderr and exit code."


def command_dirs(env: Mapping[str, str], *, fallback: Path) -> tuple[Path, ...]:
    """Where a command runs: the first of these that is a directory when the call arrives.

    The task directory is a link that can appear, move or vanish while the server runs.
    """

    task_dir = env.get("MERIDIAN_TASK_DIR")
    return (Path(task_dir), fallback) if task_dir else (fallback,)


def prepare_command(args: list[str], *, tool_timeout_seconds: float) -> list[str]:
    args = args or ["-h"]
    try:
        invocation = resolve_invocation(args)
    except InvocationResolutionError as exc:
        raise CommandRefused(f"Nothing ran: {exc}") from None
    descriptor = invocation.descriptor
    if descriptor is None:
        raise CommandRefused(
            "Nothing ran: command has no catalog descriptor; ask the person running this session."
        )
    if not descriptor.tool_admits(invocation.arguments):
        raise CommandRefused(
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
