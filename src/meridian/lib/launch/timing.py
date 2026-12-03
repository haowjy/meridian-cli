"""Launch timeout scopes that can use a caller's monotonic clock."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncGenerator
from contextlib import asynccontextmanager

from meridian.lib.core.clock import Clock


@asynccontextmanager
async def launch_timeout(seconds: float, *, clock: Clock | None) -> AsyncGenerator[None]:
    if clock is None:
        async with asyncio.timeout(seconds):
            yield
        return

    async with asyncio.timeout(None) as timeout:

        async def expire() -> None:
            await clock.sleep(seconds)
            timeout.reschedule(0)

        timer = asyncio.create_task(expire())
        try:
            yield
        finally:
            timer.cancel()
            await asyncio.wait((timer,))
            if not timer.cancelled():
                timer.result()
