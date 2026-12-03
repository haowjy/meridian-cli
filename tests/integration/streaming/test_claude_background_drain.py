"""Regression #655: a turn result is not completion while native tasks run."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from pathlib import Path
from threading import Event
from types import SimpleNamespace
from typing import Any, cast
from unittest.mock import AsyncMock

import pytest

from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import (
    ConnectionConfig,
    HarnessConnection,
    RawHarnessEvent,
)
from meridian.lib.harness.connections.claude_ws import ClaudeConnection
from meridian.lib.harness.semantics import NormalizedHarnessEvent
from meridian.lib.state.spawn_signals import spawn_signal_path
from meridian.lib.streaming.descendant_evidence import ReconciledDescendantEvidence
from meridian.lib.streaming.drain_coordinator import DrainStep
from meridian.lib.streaming.drain_plan_factory import build_drain_plan
from meridian.lib.streaming.hold_state import (
    IDLE_NUDGE_ANSWER_SECONDS,
    NATIVE_WAKE_SETTLE_SECONDS,
)
from meridian.lib.streaming.resident_drain import ResidentDrainCoordinator
from meridian.lib.streaming.spawn_drain_loop import SpawnDrainLoop
from meridian.lib.streaming.spawn_session import DrainOutcome, SpawnSession
from tests.support.fakes import FakeClock
from tests.support.history import warm_history_index
from tests.support.launch_paths import launch_paths
from tests.support.pi import start_row
from tests.support.resident_drain import refresh_descendants, wait_until


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "scenario",
    ["natural", "done_poll", "done_no_result", "no_result", "stop", "rearm_quiet"],
)
async def test_claude_waits_for_background_snapshot_and_followup_result(
    tmp_path: Path,
    scenario: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clock = FakeClock(1000.0)
    frames: asyncio.Queue[RawHarnessEvent | None] = asyncio.Queue()
    handled: asyncio.Queue[DrainStep] = asyncio.Queue()
    nudge_sent = asyncio.Event()
    delivered: list[NormalizedHarnessEvent] = []
    outcomes: list[DrainOutcome] = []
    spawn_id = SpawnId("p-claude-bg")
    messages: list[str] = []
    start_row(tmp_path, str(spawn_id), HarnessId.CLAUDE, None)
    warm_history_index(tmp_path)
    project_allowed = Event()
    if scenario != "stop":
        project_allowed.set()
    project = ReconciledDescendantEvidence.project

    def gated_project(evidence: ReconciledDescendantEvidence):
        assert project_allowed.wait(10), "refresh was not released after EOF"
        return project(evidence)

    monkeypatch.setattr(ReconciledDescendantEvidence, "project", gated_project)

    async def deliver(
        _id: SpawnId, message: str, *, source: str = "control_socket"
    ) -> DeliveryKind:
        messages.append(message)
        nudge_sent.set()
        return DeliveryKind.ACKNOWLEDGED

    def frame(kind: str, **payload: object) -> RawHarnessEvent:
        return RawHarnessEvent(event_type=kind, harness_id="claude", payload=payload)

    class Receiver:
        harness_id = HarnessId.CLAUDE
        resident_backend = None
        native_task_source = ClaudeConnection.native_task_source
        primary_event_scope = None

        def health(self) -> bool:
            return True

        def backend_dead(self) -> bool:
            return False

        def observe_event_semantics(self, semantics: object) -> None:
            pass

        async def events(self) -> AsyncIterator[RawHarnessEvent]:
            while (event := await frames.get()) is not None:
                yield event

    async def send(kind: str, **payload: object) -> None:
        event = frame(kind, **payload)
        frames.put_nowait(event)
        while await handled.get() is not event:
            pass

    async def advance(seconds: float) -> None:
        await wait_until(lambda: clock.next_deadline() is not None)
        clock.advance(seconds)

    receiver = cast("HarnessConnection[Any]", Receiver())
    plan = build_drain_plan(
        launch=launch_paths(tmp_path, spawn_id),
        project_root=tmp_path,
        emit_event=lambda *_: None,
        deliver=deliver,
        clock=clock,
        on_step=handled.put_nowait,
        build_spawn_application_service=cast("Any", None),
        receiver=receiver,
        config=ConnectionConfig(
            launch=launch_paths(tmp_path, spawn_id),
            harness_id=HarnessId.CLAUDE,
            prompt="probe",
            control_root=tmp_path,
            child_env={},
            resident_poll_seconds=0.01,
            resident_deadline_seconds=2.0,
        ),
    )
    session = cast("SpawnSession", SimpleNamespace(cancel_sent=False, started_monotonic=0.0))

    def publish(
        _id: SpawnId,
        _session: SpawnSession,
        outcome: DrainOutcome,
        _cleanup: object,
    ) -> DrainOutcome:
        outcomes.append(outcome)
        return outcome

    loop = SpawnDrainLoop(
        sessions={spawn_id: session},
        run_event_hooks=lambda *_: None,
        publish_terminal=publish,
        fan_out_event=lambda _, event: delivered.append(event),
        fan_out_turn_boundary=AsyncMock(),
    )
    async with asyncio.timeout(15):
        drain_task = asyncio.create_task(
            loop.run(spawn_id=spawn_id, receiver=receiver, drain_plan=plan, tracer=None)
        )
        try:
            await send(
                "system",
                subtype="background_tasks_changed",
                tasks=[{"task_id": "bg", "description": "Write marker", "task_type": "local_bash"}],
            )
            await send("result", subtype="success", result="Still running")
            assert not messages
            assert not outcomes
            assert isinstance(plan.coordinator, ResidentDrainCoordinator)
            if scenario == "stop":
                close = plan.coordinator.handle_close(intentional_stop=True)
                assert close is not None and close.error == "stream_closed_while_awaiting_done"
                frames.put_nowait(None)
                while await handled.get() != "eof":
                    pass
                assert not outcomes
                project_allowed.set()
            else:
                await refresh_descendants(plan.coordinator)

            if scenario == "rearm_quiet":
                rearm = spawn_signal_path(launch_paths(tmp_path, spawn_id), "rearm")
                rearm.parent.mkdir(parents=True, exist_ok=True)
                rearm.touch()
                for _ in range(5):
                    await send("assistant", message={"content": []})
                    assert not rearm.exists()
                    await send("result", subtype="success", result="Still running")
                assert not messages
                assert not outcomes
                frames.put_nowait(None)
            elif scenario in {"no_result", "done_no_result", "done_poll"}:
                await send("assistant", message={"content": []})
                if scenario.startswith("done"):
                    signal = spawn_signal_path(launch_paths(tmp_path, spawn_id), "done")
                    signal.parent.mkdir(parents=True, exist_ok=True)
                    signal.touch()
                    await send("assistant", message={"content": []})
                    assert not signal.exists()
                assert not outcomes
                if scenario == "done_poll":
                    frames.put_nowait(
                        frame("result", subtype="success", result="Final done report")
                    )
                else:
                    await advance(3600)
                    await nudge_sent.wait()
                    assert not outcomes
                    await advance(IDLE_NUDGE_ANSWER_SECONDS + 1)
            elif scenario == "natural":
                await send("system", subtype="task_notification", task_id="bg", status="completed")
                await send("system", subtype="background_tasks_changed", tasks=[])
                assert not outcomes
                await send("result", subtype="success", result="Marker read: done")
                assert not outcomes
                await advance(NATIVE_WAKE_SETTLE_SECONDS + 0.001)
            await drain_task
        finally:
            project_allowed.set()
            if not drain_task.done():
                drain_task.cancel()
                await asyncio.gather(drain_task, return_exceptions=True)
    if scenario == "rearm_quiet":
        return
    if scenario == "stop":
        assert len(outcomes) == 1
        assert outcomes[0].error == "stream_closed_while_awaiting_done"
        return
    if scenario in {"done_no_result", "no_result"}:
        assert len(outcomes) == 1
        assert outcomes[0].status == "timed_out"
        reports = [
            event.raw.payload["result"] for event in delivered if event.raw.event_type == "result"
        ]
        assert reports == ["Still running"]
        return
    assert delivered[-1].raw.payload["result"] == (
        "Final done report" if scenario.startswith("done") else "Marker read: done"
    )
    assert not messages
    assert len(outcomes) == 1
    assert outcomes[0].status == "succeeded"
    assert outcomes[0].authoritative
