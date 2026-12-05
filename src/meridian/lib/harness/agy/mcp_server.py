"""``meridian harness-mcp agy``: the one-tool server registered in agy's user MCP config.

``agy`` is the server's parent and closes its stdin on exit. If a project still loads the
old plugin server, both servers use the same rows (``holds.py``). Each tool call runs as
its conversation's row.
Stdout is the MCP transport: nothing here prints, and each command runs with stdio piped.
"""

from __future__ import annotations

import asyncio
import os
import threading
from collections.abc import AsyncGenerator, Mapping
from contextlib import asynccontextmanager
from pathlib import Path
from typing import TYPE_CHECKING, Any

from mcp.server.fastmcp.exceptions import ToolError

from meridian.lib.core.caller_boundary import launcher_may_spawn
from meridian.lib.harness.agy.holds import ConversationHolds, HoldError, call_env
from meridian.lib.harness.agy.notices import send_owed_notices
from meridian.lib.harness.agy.state import (
    CONVERSATION_ID_KEY,
    ROOT_CONVERSATION_ID_KEY,
    RUNNER_ENV,
    is_safe_id,
    process_dir,
)
from meridian.lib.mcp.server import (
    CallLocation,
    ToolContext,
    build_server,
    serve_stdio,
    task_cwd,
)

if TYPE_CHECKING:
    from mcp.server.fastmcp import FastMCP

_ADOPT_POLL_SECONDS = 1.0
_TOOL_TIMEOUT_SECONDS = 180.0


def _request_meta(ctx: ToolContext) -> dict[str, Any]:
    meta = ctx.request_context.meta
    return dict(meta.model_extra or {}) if meta is not None else {}


def root_conversation(meta: Mapping[str, Any]) -> str | None:
    """The root conversation of a tool call: a native subagent's call names its parent's."""

    root = meta.get(ROOT_CONVERSATION_ID_KEY) or meta.get(CONVERSATION_ID_KEY)
    return root if is_safe_id(root) else None


def _build_held_server(holds: ConversationHolds | None) -> FastMCP[Any]:
    @asynccontextmanager
    async def lifespan(_: FastMCP[Any]) -> AsyncGenerator[None]:
        async def adopt_new() -> None:
            while holds is not None:
                await asyncio.to_thread(holds.sync)
                await asyncio.sleep(_ADOPT_POLL_SECONDS)

        poller = asyncio.create_task(adopt_new())
        try:
            yield
        finally:
            poller.cancel()

    async def resolve_call(ctx: ToolContext) -> CallLocation:
        # No row, no run: a command without the session's identity would start children
        # with no parent and a session nobody can message, and say nothing.
        root = root_conversation(_request_meta(ctx))
        if root is None:
            raise ToolError("agy sent no conversation ID with this call, so nothing ran.")
        if holds is None:
            raise ToolError(
                "This agy process has no Meridian session, so nothing ran. In a Meridian "
                "project, run `meridian mars sync` and restart agy to load its hooks."
            )
        try:
            row = await asyncio.to_thread(holds.row_for, root)
        except HoldError as exc:
            raise ToolError(str(exc)) from None
        return call_env(row), row.cwd

    return build_server(
        tool_timeout_seconds=_TOOL_TIMEOUT_SECONDS, resolve_call=resolve_call, lifespan=lifespan
    )


async def _runner_location(_: ToolContext) -> CallLocation:
    cwd = Path.cwd()
    # A project still carrying the legacy plugin starts its copy in .agy, not the workspace.
    fallback = cwd.parent if cwd.name == ".agy" else cwd
    return os.environ, task_cwd(os.environ, fallback=fallback)


def run_server() -> None:
    """Serve until ``agy`` closes stdin; then end this process's rows before SIGKILL arrives."""

    if os.environ.get(RUNNER_ENV):
        serve_stdio(
            build_server(
                tool_timeout_seconds=_TOOL_TIMEOUT_SECONDS,
                resolve_call=_runner_location,
                may_spawn=launcher_may_spawn(),
            )
        )
        return
    proc_dir = process_dir(os.getppid())
    holds = ConversationHolds(proc_dir) if proc_dir is not None else None
    # Notices can block for as long as a message send; do not hold up the first tool call.
    threading.Thread(target=send_owed_notices, name="meridian-agy-notices", daemon=True).start()

    try:
        serve_stdio(
            _build_held_server(holds),
            held_conversations=holds.held_conversations if holds is not None else None,
        )
    finally:
        if holds is not None:
            holds.close()


__all__ = ["run_server"]
