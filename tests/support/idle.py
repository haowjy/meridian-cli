from __future__ import annotations

from collections.abc import Callable
from threading import Lock
from typing import TypeVar

from meridian.lib.config.models import MeridianConfig
from meridian.lib.harness.idle_types import DetectIdleTtl
from meridian.lib.idle.service import IdleService
from meridian.lib.notify import RouteReport, RouteResult
from meridian.lib.state.idle_store import IdleState, KeepwarmState
from meridian.plugin_api.types import HookEventName, Notification
from tests.support.fakes import FakeClock

T = TypeVar("T")


class IdleClock(FakeClock):
    def now_ms(self) -> int:
        return round(self.time() * 1_000)

    @property
    def value(self) -> int:
        return self.now_ms()

    @value.setter
    def value(self, value: int) -> None:
        self.advance((value - self.now_ms()) / 1_000)


class MemoryStore[S: (IdleState, KeepwarmState)]:
    def __init__(self) -> None:
        self.states: dict[tuple[str, str], S] = {}
        self.lock = Lock()

    def read(self, harness: str, session: str) -> S | None:
        return self.states.get((harness, session))

    def mutate(
        self,
        harness: str,
        session: str,
        mutation: Callable[[S | None], tuple[S | None, T]],
    ) -> T:
        with self.lock:
            key = (harness, session)
            state, result = mutation(self.states.get(key))
            if state is not None:
                self.states[key] = state
            return result

    def list_states(self) -> tuple[S, ...]:
        return tuple(self.states.values())


class Sender:
    def __init__(self, *, ok: bool = True) -> None:
        self.ok = ok
        self.notices: list[Notification] = []

    def __call__(self, event: HookEventName, notice: Notification) -> RouteReport:
        _ = event
        self.notices.append(notice)
        status = "sent" if self.ok else "failed"
        return RouteReport(results=(RouteResult(route="test", status=status),))


def service(
    *,
    sender: Sender | None = None,
    detect_ttl: DetectIdleTtl | None = None,
    config: MeridianConfig | None = None,
    env: dict[str, str] | None = None,
    clock: IdleClock | None = None,
) -> tuple[IdleService, IdleClock, MemoryStore[IdleState], Sender]:
    resolved_clock = clock if clock is not None else IdleClock()
    resolved_store = MemoryStore[IdleState]()
    resolved_sender = sender or Sender()
    resolved_env = {"MERIDIAN_SESSION_ROLE": "primary", **(env or {})}
    return (
        IdleService(
            store=resolved_store,
            keepwarm_store=MemoryStore[KeepwarmState](),
            config=config or MeridianConfig(),
            env=resolved_env,
            now_ms=resolved_clock.now_ms,
            notify_sender=resolved_sender,
            detect_ttl=detect_ttl,
        ),
        resolved_clock,
        resolved_store,
        resolved_sender,
    )
