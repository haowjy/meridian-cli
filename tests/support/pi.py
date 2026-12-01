"""Shared Pi drain scenarios, fakes, and history assertions."""

from __future__ import annotations

import asyncio
import json
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness import pi_completion_profile as profile_module
from meridian.lib.harness import pi_drain as drain_module
from meridian.lib.harness.connections.base import (
    ConnectionCapabilities,
    ConnectionConfig,
    ConnectionState,
    HarnessConnection,
    PiSessionRole,
    RawHarnessEvent,
    StopProgressCallback,
    StopResult,
)
from meridian.lib.harness.connections.pi_rpc import pi_subprocess_exit_error
from meridian.lib.harness.pi_completion_profile import PiRpcQuiescenceDrainPolicy
from meridian.lib.harness.pi_drain import PiDrainCoordinator, build_pi_drain_plan
from meridian.lib.harness.semantics import normalize_event
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.state.spawn.model import LaunchMode
from meridian.lib.state.spawn_signals import write_spawn_signal
from meridian.lib.streaming.control_socket import ControlSocketServer
from meridian.lib.streaming.drain_coordinator import DrainPlan
from meridian.lib.streaming.drain_plan_factory import DrainPlanContext
from meridian.lib.streaming.drain_policy import DrainAction
from meridian.lib.streaming.spawn_manager import SpawnManager
from tests.support.async_determinism import FakeClock, wait_until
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


class FakePiConnection(HarnessConnection[ResolvedLaunchSpec]):
    def __init__(self, events: list[RawHarnessEvent]) -> None:
        self._events = events
        self._spawn_id = SpawnId("")
        self._session_id = "ses-pi"
        self._state: ConnectionState = "created"
        self.stop_reasons: list[str | None] = []

    @property
    def state(self) -> ConnectionState:
        return self._state

    @property
    def harness_id(self) -> HarnessId:
        return HarnessId.PI

    def drain_plan(self, context: DrainPlanContext) -> DrainPlan:
        return build_pi_drain_plan(self, context)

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
        return self._session_id

    @property
    def subprocess_pid(self) -> int | None:
        return 4242

    async def start(self, config: ConnectionConfig, spec: ResolvedLaunchSpec) -> None:
        plan = spec.native_identity
        if plan is not None and plan.session_id is not None:
            self._session_id = plan.session_id
        self._spawn_id = config.launch.spawn_id
        self._state = "connected"

    async def stop(
        self,
        *,
        reason: str | None = None,
        progress: StopProgressCallback | None = None,
    ) -> StopResult:
        del progress
        self.stop_reasons.append(reason)
        self._state = "stopped"
        return StopResult()

    def health(self) -> bool:
        return self._state == "connected"

    async def send_user_message(self, text: str) -> DeliveryKind:
        del text
        return DeliveryKind.ACKNOWLEDGED

    async def send_cancel(self) -> None:
        return None

    async def events(self):  # type: ignore[no-untyped-def]
        for event in self._events:
            yield event


def pi_event(event_type: str, payload: dict[str, object] | None = None) -> RawHarnessEvent:
    return RawHarnessEvent(event_type=event_type, harness_id="pi", payload=payload or {})


def pi_process_exit_event(return_code: int) -> RawHarnessEvent:
    """Model the connection-close event emitted when the Pi process exits non-zero."""
    return pi_event(
        "meridian/error/connectionClosed",
        {
            "type": "meridian/error/connectionClosed",
            "message": pi_subprocess_exit_error(return_code),
        },
    )


def write_pi_bash_record(
    runtime_root: Path,
    spawn_id: SpawnId,
    *,
    running: bool = True,
    consumed: bool = False,
) -> None:
    """Write the managed-bash disk evidence used by the Pi extension."""
    path = runtime_root / "pi-bash" / str(spawn_id) / "bash-records.json"
    write_json(
        path,
        {
            "v": 1,
            "spawn_id": str(spawn_id),
            "updated_at_ms": 0.0,
            "records": {
                "b1": {
                    "bash_id": "b1",
                    "is_tracked": True,
                    "is_background": True,
                    "status": "running" if running else "exited",
                    "command": "echo result",
                    "cwd": str(runtime_root),
                    "pid": None,
                    "exit_code": None if running else 0,
                    "started_at_ms": 0.0,
                    "ended_at_ms": None if running else 1.0,
                    "log_path": "unused",
                    "stdout_log_path": "unused",
                    "stderr_log_path": "unused",
                    "log_bytes": 0,
                    "timeout_min": 1.0,
                    "originating_bash_id": None,
                    "notification_consumed_at_ms": 1.0 if consumed else None,
                }
            },
        },
    )


@dataclass
class PiDrainScenario:
    """One scripted Pi coordinator with lifecycle, disk, and clock controls."""

    runtime_root: Path
    spawn_id: SpawnId
    coordinator: PiDrainCoordinator
    connection: FakePiConnection
    clock: FakeClock
    phases: list[dict[str, object]]
    nudges: list[str]
    cleanups: list[str]
    phase_errors_enabled: asyncio.Event

    @classmethod
    async def start(
        cls,
        runtime_root: Path,
        monkeypatch: pytest.MonkeyPatch,
        *,
        spawn_id: SpawnId = _DEFAULT_SPAWN_ID,
        child_wave_timeout_seconds: float | None = None,
        nudge_idle_seconds: float = 5.0,
        nudge_interval_seconds: float = 5.0,
        nudge_raises: bool = False,
        sent_messages: list[str] | None = None,
        cleanup_configured: bool = True,
        start_micro_drain: bool = False,
        mark_idle: bool = False,
        cancel_descendants: Any = None,
        patch_clock: bool = True,
    ) -> PiDrainScenario:
        clock = FakeClock(start=100.0)
        if patch_clock:
            monkeypatch.setattr(drain_module.time, "monotonic", clock.monotonic)
        monkeypatch.setattr(profile_module, "PI_DONE_NUDGE_IDLE_DELAY_SECONDS", nudge_idle_seconds)
        monkeypatch.setattr(
            profile_module, "COMPLETION_NUDGE_INTERVAL_SECONDS", nudge_interval_seconds
        )
        phases: list[dict[str, object]] = []
        nudges = sent_messages if sent_messages is not None else []
        cleanups: list[str] = []
        phase_errors_enabled = asyncio.Event()
        connection = FakePiConnection([])
        await connection.start(_config(runtime_root, spawn_id), _spec())

        def emit_phase(*, phase: str, session_role: str | None, **payload: object) -> None:
            assert session_role == "spawned"
            phases.append({"phase": phase, **payload})
            if phase_errors_enabled.is_set():
                raise RuntimeError(f"phase emission failed: {phase}")

        async def nudge(message: str) -> None:
            nudges.append(message)
            if nudge_raises:
                raise RuntimeError("advisory nudge failed")

        async def cleanup(reason: str) -> None:
            cleanups.append(reason)

        cleanup_callback = cancel_descendants
        if cleanup_callback is None and cleanup_configured:
            cleanup_callback = cleanup
        coordinator = PiDrainCoordinator.for_connection(
            launch=launch_paths(runtime_root, spawn_id),
            receiver=connection,
            session_role="spawned",
            child_wave_timeout_seconds=child_wave_timeout_seconds,
            emit_phase=emit_phase,
            cancel_descendants=cleanup_callback,
            send_done_nudge=nudge,
        )
        await coordinator.start()
        coordinator.set_policy(
            PiRpcQuiescenceDrainPolicy(quiescence_check=coordinator.is_quiescent)
        )
        scenario = cls(
            runtime_root,
            spawn_id,
            coordinator,
            connection,
            clock,
            phases,
            nudges,
            cleanups,
            phase_errors_enabled,
        )
        if mark_idle or start_micro_drain:
            await scenario.idle()
        if start_micro_drain:
            for _ in range(3):
                if scenario.coordinator.is_quiescent():
                    break
                await scenario.coordinator.wait_for_aux_wake()
                await scenario.coordinator.handle_aux_wake()
            await scenario.terminal()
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

    def running_bash(self, *, running: bool = True) -> None:
        write_pi_bash_record(self.runtime_root, self.spawn_id, running=running)

    def done(self) -> None:
        write_spawn_signal(launch_paths(self.runtime_root, self.spawn_id), "done")


async def start_pi_manager(
    runtime_root: Path,
    connection: FakePiConnection,
    *,
    spawn_id: SpawnId,
    session_role: PiSessionRole = "spawned",
    child_wave_timeout_seconds: float | None = None,
    observed: list[RawHarnessEvent] | None = None,
) -> SpawnManager:
    """Start a SpawnManager around one scripted Pi connection."""

    if spawn_store.get_spawn(runtime_root, spawn_id) is None:
        start_row(runtime_root, str(spawn_id), HarnessId.PI, None)

    async def start_connection(
        config: ConnectionConfig, spec: ResolvedLaunchSpec
    ) -> HarnessConnection[ResolvedLaunchSpec]:
        await connection.start(config, spec)
        return connection

    manager = SpawnManager(
        runtime_root=runtime_root,
        project_root=runtime_root,
        start_connection=start_connection,
        control_server_factory=lambda _spawn_id, _socket_path, _manager: NoopControlServer(),
    )
    await manager.start_spawn(
        ConnectionConfig(
            launch=launch_paths(runtime_root, spawn_id),
            harness_id=HarnessId.PI,
            prompt="hello",
            control_root=runtime_root,
            child_env={},
            pi_session_role=session_role,
            pi_child_wave_timeout_seconds=child_wave_timeout_seconds,
        ),
        _spec(),
        event_hook=observed.append if observed is not None else None,
    )
    return manager


def event_phases(events: list[RawHarnessEvent]) -> list[str]:
    return [
        str(event.payload["phase"])
        for event in events
        if event.event_type == "meridian.pi.lifecycle.phase"
    ]


async def wait_for_phase(events: list[RawHarnessEvent], phase: str, *, count: int = 1) -> list[str]:
    await wait_until(
        lambda: event_phases(events).count(phase) >= count,
        timeout=5.0,
        description=f"{phase} lifecycle phase",
    )
    return event_phases(events)


def phase_events(events: list[RawHarnessEvent], phase: str) -> list[RawHarnessEvent]:
    return [
        event
        for event in events
        if event.event_type == "meridian.pi.lifecycle.phase" and event.payload.get("phase") == phase
    ]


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


def _config(runtime_root: Path, spawn_id: SpawnId) -> ConnectionConfig:
    return ConnectionConfig(
        launch=launch_paths(runtime_root, spawn_id),
        harness_id=HarnessId.PI,
        prompt="hello",
        control_root=runtime_root,
        child_env={},
        pi_session_role="spawned",
    )


def _spec() -> ResolvedLaunchSpec:
    return ResolvedLaunchSpec(
        codex_runtime=None,
        harness=HarnessId.PI,
        prompt="hello",
    )
