"""Keep MCP's stdio protocol but let shutdown cancel a pending pipe read."""

from __future__ import annotations

import asyncio
import os
import stat
import sys
from typing import Any, override

from anyio import AsyncFile
from mcp.server.fastmcp import FastMCP
from mcp.server.stdio import stdio_server


class _PipeInput(AsyncFile[str]):
    def __init__(self, reader: asyncio.StreamReader) -> None:
        super().__init__(sys.stdin)
        self._reader = reader

    @override
    async def readline(self) -> str:
        chunks: list[bytes] = []
        while True:
            try:
                chunks.append(await self._reader.readuntil(b"\n"))
            except asyncio.LimitOverrunError as exc:
                # Keep read-ahead bounded without capping an individual MCP message.
                chunks.append(await self._reader.readexactly(exc.consumed))
                continue
            except asyncio.IncompleteReadError as exc:
                chunks.append(exc.partial)
            return b"".join(chunks).decode("utf-8", errors="replace")


class StdioMCP(FastMCP[Any]):
    @override
    async def run_stdio_async(self) -> None:
        fd = sys.stdin.fileno()
        if not stat.S_ISFIFO(os.fstat(fd).st_mode):
            await super().run_stdio_async()
            return

        # The SDK's worker-thread readline waits for the client to send input or EOF
        # even after serving is cancelled. Use readiness-based reads for harness pipes.
        loop = asyncio.get_running_loop()
        reader = asyncio.StreamReader()
        blocking = os.get_blocking(fd)
        try:
            with os.fdopen(os.dup(fd), "rb") as pipe:
                transport, _ = await loop.connect_read_pipe(
                    lambda: asyncio.StreamReaderProtocol(reader), pipe
                )
                try:
                    async with stdio_server(stdin=_PipeInput(reader)) as (incoming, outgoing):
                        await self._mcp_server.run(
                            incoming,
                            outgoing,
                            self._mcp_server.create_initialization_options(),
                        )
                finally:
                    transport.close()
        finally:
            os.set_blocking(fd, blocking)
