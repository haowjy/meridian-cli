"""Test doubles for deterministic behavior in unit and integration tests."""

import asyncio
import heapq
import itertools
from datetime import UTC, datetime

_real_sleep = asyncio.sleep


class FakeClock:
    """A clock only the test moves.

    A sleeper blocks until ``advance`` moves time to its deadline; sleepers wake in
    deadline order. Time never moves on its own, so concurrent sleepers can't skip
    each other's deadlines.
    """

    def __init__(self, start: float = 0.0):
        self._now = start
        self._sleepers: list[tuple[float, int, asyncio.Future[None]]] = []
        self._seq = itertools.count()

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
        """Move time forward and wake every sleeper whose deadline has passed.

        Safe from any thread; woken tasks run at their loop's next turn.
        """
        self._now += seconds
        while self._sleepers and self._sleepers[0][0] <= self._now:
            _, _, future = heapq.heappop(self._sleepers)
            future.get_loop().call_soon_threadsafe(_wake, future)

    def next_deadline(self) -> float | None:
        """The earliest deadline a sleeper waits for, or None when nothing sleeps."""
        return self._sleepers[0][0] if self._sleepers else None

    async def sleep(self, seconds: float) -> None:
        await self.sleep_until(self._now + seconds)

    async def sleep_until(self, deadline: float) -> None:
        if deadline <= self._now:
            await _real_sleep(0)
            return
        future = asyncio.get_running_loop().create_future()
        entry = (deadline, next(self._seq), future)
        heapq.heappush(self._sleepers, entry)
        try:
            await future
        finally:
            if entry in self._sleepers:
                self._sleepers.remove(entry)
                heapq.heapify(self._sleepers)


def _wake(future: asyncio.Future[None]) -> None:
    if not future.done():
        future.set_result(None)
