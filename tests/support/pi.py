"""Pi drain scenarios and shared spawn fixtures."""

from __future__ import annotations

import asyncio
import json
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness import pi_completion_profile as profile_module
from meridian.lib.harness.connections.base import (
    RawHarnessEvent,
)
from meridian.lib.harness.pi_completion_profile import PiRpcQuiescenceDrainPolicy
from meridian.lib.harness.pi_drain import (
    PI_MICRO_DRAIN_TIMEOUT_SECONDS,
    PiDrainCoordinator,
)
from meridian.lib.harness.semantics import TerminalEventOutcome, normalize_event
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.state.spawn.model import LaunchMode
from meridian.lib.state.spawn_signals import write_spawn_signal
from meridian.lib.streaming.control_socket import ControlSocketServer
from meridian.lib.streaming.drain_policy import DrainAction
from tests.support.fakes import FakeClock
from tests.support.history import warm_history_index
from tests.support.launch_paths import launch_paths

if TYPE_CHECKING:
    import pytest

_DEFAULT_SPAWN_ID = SpawnId("p1")


class NoopControlServer(ControlSocketServer):
    def __init__(self) -> None:
        return None

    @property
    def endpoint(self) -> str:
        return "noop://control"

    async def start(self) -> None:
        return None

    async def stop(self) -> None:
        return None


def pi_event(event_type: str, payload: dict[str, object] | None = None) -> RawHarnessEvent:
    return RawHarnessEvent(event_type=event_type, harness_id="pi", payload=payload or {})


@dataclass
class PiDrainScenario:
    """One scripted Pi coordinator with lifecycle, disk, and clock controls."""

    runtime_root: Path
    spawn_id: SpawnId
    coordinator: PiDrainCoordinator
    clock: FakeClock
    nudges: list[str]
    cleanups: list[str]

    @classmethod
    async def start(
        cls,
        runtime_root: Path,
        monkeypatch: pytest.MonkeyPatch,
        *,
        mark_idle: bool = False,
    ) -> PiDrainScenario:
        clock = FakeClock(start=100.0)
        warm_history_index(runtime_root)
        monkeypatch.setattr(profile_module, "PI_DONE_NUDGE_IDLE_DELAY_SECONDS", 5.0)
        nudges: list[str] = []
        cleanups: list[str] = []

        async def nudge(message: str) -> None:
            nudges.append(message)

        async def cleanup(reason: str) -> None:
            cleanups.append(reason)

        coordinator = PiDrainCoordinator.for_connection(
            launch=launch_paths(runtime_root, _DEFAULT_SPAWN_ID),
            session_role="spawned",
            child_wave_timeout_seconds=None,
            emit_phase=lambda **_: None,
            cancel_descendants=cleanup,
            send_done_nudge=nudge,
            clock=clock,
        )
        await coordinator.start()
        coordinator.set_policy(
            PiRpcQuiescenceDrainPolicy(quiescence_check=coordinator.is_quiescent)
        )
        scenario = cls(
            runtime_root,
            _DEFAULT_SPAWN_ID,
            coordinator,
            clock,
            nudges,
            cleanups,
        )
        await scenario.await_refresh(0)
        if mark_idle:
            await scenario.idle()
        return scenario

    async def stop(self) -> None:
        await self.coordinator.stop()

    async def observe(
        self,
        event_type: str,
        payload: dict[str, object] | None = None,
    ) -> None:
        event = pi_event(event_type, payload)
        normalized = normalize_event(event)
        await self.coordinator.observe_event(normalized)

    async def idle(self) -> None:
        await self.observe("agent_settled", {"aborted": False})

    async def terminal(self):  # type: ignore[no-untyped-def]
        attempt = pi_event(
            "agent_end",
            {"messages": [{"role": "assistant", "stopReason": "stop"}]},
        )
        await self.coordinator.observe_event(normalize_event(attempt))
        event = pi_event("agent_settled", {"aborted": False})
        normalized = await self.coordinator.observe_event(normalize_event(event))
        assert normalized is not None and normalized.semantics.terminal is not None
        return await self.coordinator.handle_terminal_event(
            event,
            normalized.semantics.terminal,
            DrainAction(terminate=True, emit_turn_boundary=False),
        )

    async def timeout(self, seconds: float = 0.0):  # type: ignore[no-untyped-def]
        self.clock.advance(seconds)
        return await self.coordinator.handle_timeout()

    def row(
        self,
        spawn_id: str,
        *,
        parent_id: str | None,
        status: SpawnStatus = "running",
        harness: HarnessId = HarnessId.CODEX,
        launch_mode: LaunchMode | None = None,
    ) -> None:
        start_row(
            self.runtime_root,
            spawn_id,
            harness,
            parent_id,
            status=status,
            launch_mode=launch_mode,
        )

    def request_refresh(self) -> int:
        return self.coordinator._evidence._refresh.request()

    async def await_refresh(self, request: int | None = None) -> None:
        refresh = self.coordinator._evidence._refresh
        await asyncio.wait_for(
            refresh.wait_until_validated(
                request if request is not None else self.request_refresh()
            ),
            timeout=10,
        )

    async def settle(self) -> TerminalEventOutcome | None:
        """Assess fresh evidence, pass stabilization, and validate any success."""
        await self.await_refresh()
        changed = await self.coordinator.handle_aux_wake()
        if changed.recorded_outcome is not None:
            return changed.recorded_outcome
        timed = await self.timeout(PI_MICRO_DRAIN_TIMEOUT_SECONDS + 0.001)
        if timed.recorded_outcome is not None:
            return timed.recorded_outcome
        request = self.coordinator._coordinator._success_validation
        if request is None:
            return None
        await self.await_refresh(request)
        return (await self.coordinator.handle_aux_wake()).recorded_outcome

    def done(self) -> None:
        write_spawn_signal(launch_paths(self.runtime_root, self.spawn_id), "done")


def start_row(
    runtime_root: Path,
    spawn_id: str,
    harness: HarnessId,
    parent_id: str | None,
    *,
    status: SpawnStatus = "running",
    launch_mode: LaunchMode | None = None,
    launch_lock: LaunchSlot | None = None,
) -> None:
    spawn_store.start_spawn(
        runtime_root,
        spawn_id=SpawnId(spawn_id),
        chat_id=f"c{spawn_id.removeprefix('p')}",
        parent_id=parent_id,
        model="test-model",
        agent="test-agent",
        harness=harness.value,
        prompt="hello",
        status=status,
        launch_mode=launch_mode,
        launch_lock=launch_lock,
    )


def write_json(path: Path, payload: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload), encoding="utf-8")
