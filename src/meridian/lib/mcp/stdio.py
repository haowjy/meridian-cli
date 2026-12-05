"""Keep MCP's stdio protocol but let shutdown cancel a pending stdin read."""

from __future__ import annotations

import asyncio
import os
import stat
import sys
from collections.abc import AsyncIterator
from typing import TYPE_CHECKING, Any, cast, override

from mcp.server.fastmcp import FastMCP
from mcp.server.stdio import stdio_server

if TYPE_CHECKING:
    from anyio import AsyncFile


async def _stdin_lines(reader: asyncio.StreamReader) -> AsyncIterator[str]:
    chunks: list[bytes] = []
    while True:
        try:
            chunks.append(await reader.readuntil(b"\n"))
        except asyncio.LimitOverrunError as exc:
            # Keep read-ahead bounded without capping an individual MCP message.
            chunks.append(await reader.readexactly(exc.consumed))
            continue
        except asyncio.IncompleteReadError as exc:
            chunks.append(exc.partial)
            if line := b"".join(chunks):
                yield line.decode("utf-8", errors="replace")
            return
        yield b"".join(chunks).decode("utf-8", errors="replace")
        chunks.clear()


class StdioMCP(FastMCP[Any]):
    @override
    async def run_stdio_async(self) -> None:
        fd = sys.stdin.fileno()
        mode = os.fstat(fd).st_mode
        if not (stat.S_ISFIFO(mode) or stat.S_ISSOCK(mode)):
            await super().run_stdio_async()
            return

        # The SDK's worker-thread readline waits for the client to send input or EOF
        # even after cancellation. Harnesses give us pipes or sockets. Leave terminals
        # alone so a hard exit cannot leave the shell's stdin nonblocking.
        loop = asyncio.get_running_loop()
        reader = asyncio.StreamReader()
        blocking = os.get_blocking(fd)
        try:
            with os.fdopen(os.dup(fd), "rb") as pipe:
                transport, _ = await loop.connect_read_pipe(
                    lambda: asyncio.StreamReaderProtocol(reader), pipe
                )
                try:
                    # The SDK types this as AsyncFile, but only iterates over it.
                    stdin = cast("AsyncFile[str]", _stdin_lines(reader))
                    async with stdio_server(stdin=stdin) as (incoming, outgoing):
                        await self._mcp_server.run(
                            incoming,
                            outgoing,
                            self._mcp_server.create_initialization_options(),
                        )
                finally:
                    transport.close()
        finally:
            os.set_blocking(fd, blocking)
