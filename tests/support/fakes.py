"""Test doubles for deterministic behavior in unit and integration tests."""

import asyncio
from datetime import UTC, datetime

_real_sleep = asyncio.sleep


class FakeClock:
    """Advance immediately when sleeping; concurrent sleepers share the same time."""

    def __init__(self, start: float = 0.0):
        self._now = start

    def monotonic(self) -> float:
        return self._now

    def time(self) -> float:
        return self._now

    def utc_now_iso(self) -> str:
        return (
            datetime.fromtimestamp(self._now, tz=UTC)
            .replace(microsecond=0)
            .isoformat()
            .replace("+00:00", "Z")
        )

    def advance(self, seconds: float) -> None:
        self._now += seconds

    async def sleep(self, seconds: float) -> None:
        await self.sleep_until(self.monotonic() + seconds)

    async def sleep_until(self, deadline: float) -> None:
        self._now = max(self._now, deadline)
        await _real_sleep(0)
