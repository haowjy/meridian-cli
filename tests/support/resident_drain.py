from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator, Awaitable, Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any

from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import (
    ConnectionCapabilities,
    ConnectionConfig,
    ConnectionState,
    HarnessConnection,
    RawHarnessEvent,
    StopProgressCallback,
    StopResult,
)
from meridian.lib.harness.connections.liveness import LivenessDecision
from meridian.lib.harness.connections.resident_backend import ResidentBackendControl
from meridian.lib.harness.semantics import (
    NormalizedHarnessEvent,
    PrimaryEventScope,
    TerminalEventOutcome,
    normalize_event,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.streaming import spawn_manager
from meridian.lib.streaming.completion_contracts import WorkAssessment
from meridian.lib.streaming.drain_coordinator import DrainStep
from meridian.lib.streaming.drain_plan_factory import build_drain_plan
from meridian.lib.streaming.drain_policy import (
    TURN_BOUNDARY_EVENT_TYPE,
    DrainAction,
)
from meridian.lib.streaming.hold_state import IDLE_NUDGE_ANSWER_SECONDS
from meridian.lib.streaming.resident_drain import ResidentDrainCoordinator
from meridian.lib.streaming.spawn_manager import SpawnManager
from tests.support.fakes import FakeClock
from tests.support.history import warm_history_index
from tests.support.launch_paths import launch_paths
from tests.support.pi import NoopControlServer

if TYPE_CHECKING:
    import pytest


class FakeResidentBackendControl:
    def __init__(self) -> None:
        self.awaiting_done_values: list[bool] = []
        self.status: LivenessDecision = LivenessDecision.CONTINUE
        self.injected_messages: list[str] = []
        self.inject_error: Exception | None = None
        self.inject_attempts = 0

    def set_awaiting_done(self, awaiting_done: bool) -> None:
        self.awaiting_done_values.append(awaiting_done)

    def record_send(self, message: str) -> None:
        self.inject_attempts += 1
        if self.inject_error is not None:
            raise self.inject_error
        self.injected_messages.append(message)


class FakeResidentConnection(HarnessConnection[ResolvedLaunchSpec]):
    def __init__(self, harness_id: HarnessId) -> None:
        self._harness_id = harness_id
        self._spawn_id = SpawnId("")
        self._state: ConnectionState = "created"
        self.resident_events: asyncio.Queue[RawHarnessEvent | None] = asyncio.Queue()
        self._resident_backend = FakeResidentBackendControl()
        self.stop_reasons: list[str | None] = []

    @property
    def state(self) -> ConnectionState:
        return self._state

    @property
    def harness_id(self) -> HarnessId:
        return self._harness_id

    @property
    def spawn_id(self) -> SpawnId:
        return self._spawn_id

    @property
    def capabilities(self) -> ConnectionCapabilities:
        return ConnectionCapabilities(
            mid_turn_injection="queue",
            supports_steer=True,
            supports_cancel=True,
            runtime_model_switch=False,
        )

    @property
    def session_id(self) -> str | None:
        return "ses-resident"

    @property
    def primary_event_scope(self) -> PrimaryEventScope | None:
        if self._harness_id is HarnessId.OPENCODE:
            return PrimaryEventScope(HarnessId.OPENCODE, "ses-resident")
        return None

    @property
    def subprocess_pid(self) -> int | None:
        return 4242

    @property
    def fake_resident_backend(self) -> FakeResidentBackendControl:
        return self._resident_backend

    @property
    def resident_backend(self) -> ResidentBackendControl:
        return self._resident_backend

    async def start(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        _ = spec
        self._spawn_id = config.launch.spawn_id
        self._state = "connected"

    async def stop(
        self,
        *,
        reason: str | None = None,
        progress: StopProgressCallback | None = None,
    ) -> StopResult:
        _ = progress
        self.stop_reasons.append(reason)
        self._state = "stopped"
        return StopResult()

    def health(self) -> bool:
        return self._state == "connected"

    def backend_dead(self) -> bool:
        return self._resident_backend.status is LivenessDecision.BACKEND_DEAD

    async def send_user_message(self, text: str) -> DeliveryKind:
        self._resident_backend.record_send(text)
        return DeliveryKind.ACKNOWLEDGED

    async def send_cancel(self) -> None:
        return None

    async def events(self) -> AsyncIterator[RawHarnessEvent]:
        while True:
            event = await self.resident_events.get()
            if event is None:
                return
            yield event

    def emit(self, event: RawHarnessEvent) -> None:
        self.resident_events.put_nowait(event)

    def close_stream(self) -> None:
        self.resident_events.put_nowait(None)

    def fail_backend(self, message: str) -> None:
        """Reproduce a resident transport failure before iterator exhaustion."""

        self.mark_failed()
        self.emit(
            RawHarnessEvent(
                event_type="meridian/error/connectionClosed",
                payload={"message": message},
                harness_id=self.harness_id.value,
            )
        )
        self.close_stream()

    def mark_failed(self) -> None:
        self._state = "failed"
        self._resident_backend.status = LivenessDecision.BACKEND_DEAD


def descendant_cancellation_from_roots(
    project_root: Path,
    runtime_root: Path,
) -> Callable[[SpawnId], Awaitable[set[str]]]:
    """Build the same late-bound cancellation capability as the composition root."""

    async def _cancel_descendants(root_id: SpawnId) -> set[str]:
        from meridian.lib.bootstrap.services import (
            build_spawn_application_service_from_roots,
        )

        service = build_spawn_application_service_from_roots(project_root, runtime_root)
        return await service.cancel_descendants(root_id)

    return _cancel_descendants


def resident_event(
    harness_id: HarnessId,
    event_type: str,
    payload: dict[str, object],
) -> RawHarnessEvent:
    if harness_id is HarnessId.OPENCODE and "properties" not in payload:
        payload = {
            **payload,
            "type": event_type,
            "properties": {"sessionID": "ses-resident"},
        }
    return RawHarnessEvent(event_type=event_type, harness_id=harness_id.value, payload=payload)


async def start_turn(
    coordinator: ResidentDrainCoordinator,
    harness_id: HarnessId = HarnessId.CODEX,
) -> None:
    """The child starts a turn and works in it: the shape of an answer to a nudge."""
    for event_type, payload in (
        ("turn/started", {}),
        ("item/started", {"item": {"type": "agentMessage"}}),
    ):
        await coordinator.observe_event(
            normalize_event(resident_event(harness_id, event_type, payload))
        )


async def next_turn_boundary(
    subscriber: asyncio.Queue[NormalizedHarnessEvent | None],
) -> RawHarnessEvent:
    while True:
        event = await subscriber.get()
        assert event is not None
        if event.raw.event_type == TURN_BOUNDARY_EVENT_TYPE:
            return event.raw


class ResidentDrainHarness:
    def __init__(
        self,
        runtime_root: Path,
        harness_id: HarnessId = HarnessId.CODEX,
        *,
        spawn_id: SpawnId | None = None,
    ) -> None:
        self.runtime_root = runtime_root
        self.spawn_id = spawn_id or SpawnId("p1")
        self.connection = FakeResidentConnection(harness_id)
        self.clock = FakeClock(start=100.0)
        self.steps: asyncio.Queue[DrainStep] = asyncio.Queue()

    def coordinator(
        self,
        *,
        deadline_seconds: float = 30.0,
        poll_seconds: float = 0.01,
        rearm_budget: int | None = None,
    ) -> ResidentDrainCoordinator:
        warm_history_index(self.runtime_root)
        connection = self.connection
        return ResidentDrainCoordinator.build(
            launch=launch_paths(self.runtime_root, self.spawn_id),
            send_nudge=connection.send_user_message,
            backend=connection.resident_backend,
            backend_dead=connection.backend_dead,
            native=None,
            deadline_seconds=deadline_seconds,
            poll_seconds=poll_seconds,
            rearm_budget=rearm_budget,
            cancel_descendants=descendant_cancellation_from_roots(
                self.runtime_root, self.runtime_root
            ),
            clock=self.clock,
        )

    async def start_manager(
        self,
        monkeypatch: pytest.MonkeyPatch,
        *,
        observe_steps: bool = True,
        project_root: Path | None = None,
        resident_deadline_seconds: float = 30.0,
    ) -> SpawnManager:
        def build(**kwargs):
            plan = build_drain_plan(
                **kwargs,
                clock=self.clock,
                on_step=self.steps.put_nowait if observe_steps else None,
            )
            assert isinstance(plan.coordinator, ResidentDrainCoordinator)
            self._manager_coordinator = plan.coordinator
            return plan

        monkeypatch.setattr(spawn_manager, "build_drain_plan", build)
        warm_history_index(self.runtime_root)
        connection = self.connection

        async def start_connection(
            config: ConnectionConfig, spec: ResolvedLaunchSpec
        ) -> HarnessConnection[Any]:
            await connection.start(config, spec)
            return connection

        manager = SpawnManager(
            runtime_root=self.runtime_root,
            project_root=project_root or self.runtime_root,
            start_connection=start_connection,
            control_server_factory=lambda *_: NoopControlServer(),
        )
        await manager.start_spawn(
            ConnectionConfig(
                launch=launch_paths(self.runtime_root, self.spawn_id),
                harness_id=connection.harness_id,
                prompt="hello",
                control_root=self.runtime_root,
                child_env={},
                resident_deadline_seconds=resident_deadline_seconds,
                resident_poll_seconds=0.01,
            ),
            ResolvedLaunchSpec(harness=connection.harness_id.value, prompt="hello"),
        )
        return manager

    async def await_step(self, event_type: str) -> None:
        async with asyncio.timeout(10):
            while True:
                event = await self.steps.get()
                if (
                    event.event_type if isinstance(event, RawHarnessEvent) else event
                ) == event_type:
                    return

    async def initial_assessment(self) -> WorkAssessment:
        await self.await_step("aux")
        assessment = self._manager_coordinator.state.assessment
        assert assessment is not None
        return assessment

    def request_refresh(self) -> None:
        self._manager_coordinator._evidence._descendants.request()

    async def advance(self, seconds: float) -> None:
        await wait_until(lambda: self.clock.next_deadline() is not None)
        self.clock.advance(seconds)


async def wait_until(predicate: Callable[[], bool], *, description: str = "condition") -> None:
    """Observe a condition; the timer can only report a hung test."""
    try:
        async with asyncio.timeout(10):
            while not predicate():
                await asyncio.sleep(0.001)
    except TimeoutError:
        raise AssertionError(f"timed out waiting for {description}") from None


async def await_validation(coordinator: ResidentDrainCoordinator) -> None:
    request = coordinator._success_validation
    assert request is not None
    await asyncio.wait_for(
        coordinator._evidence._descendants.wait_until_validated(request), timeout=10
    )


async def refresh_descendants(coordinator: ResidentDrainCoordinator) -> None:
    owner = coordinator._evidence._descendants
    await asyncio.wait_for(owner.wait_until_validated(owner.request()), timeout=10)


async def expire_idle_window(coordinator: ResidentDrainCoordinator, clock: Any) -> Any:
    """Run a past-deadline timeout: the nudge it sends, then the unanswered cleanup."""
    nudged = await coordinator.handle_timeout()
    assert nudged.recorded_outcome is None
    clock.advance(IDLE_NUDGE_ANSWER_SECONDS + 1)
    return await coordinator.handle_timeout()


async def coordinator_with_candidate(harness: ResidentDrainHarness) -> ResidentDrainCoordinator:
    coordinator = harness.coordinator(deadline_seconds=10.0)
    event = resident_event(harness.connection.harness_id, "turn/completed", {})
    await coordinator.observe_event(normalize_event(event))
    await coordinator.handle_terminal_event(
        event,
        TerminalEventOutcome(status="succeeded", exit_code=0),
        DrainAction(terminate=True, emit_turn_boundary=False),
    )
    await refresh_descendants(coordinator)
    return coordinator
