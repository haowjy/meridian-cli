"""Regression #655: a turn result is not completion while native tasks run."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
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

_SPAWN_ID = SpawnId("p-claude-bg")


def _frame(kind: str, **payload: object) -> RawHarnessEvent:
    return RawHarnessEvent(event_type=kind, harness_id="claude", payload=payload)


class ClaudeDrain:
    """A Claude drain loop fed scripted frames, on a clock only the test moves.

    ``send`` returns once the drain has handled the frame, so an assertion after it
    sees the drain's decision. The native stream stays open until ``close``.
    """

    def __init__(self, root: Path, monkeypatch: pytest.MonkeyPatch) -> None:
        self.root = root
        self.clock = FakeClock(1000.0)
        self.frames: asyncio.Queue[RawHarnessEvent | None] = asyncio.Queue()
        self.handled: asyncio.Queue[DrainStep] = asyncio.Queue()
        self.nudges: list[str] = []
        self.nudge_sent = asyncio.Event()
        self.delivered: list[NormalizedHarnessEvent] = []
        self.outcomes: list[DrainOutcome] = []
        self.projection_allowed = Event()
        self.projection_allowed.set()
        start_row(root, str(_SPAWN_ID), HarnessId.CLAUDE, None)
        warm_history_index(root)

        project = ReconciledDescendantEvidence.project

        def gated_project(evidence: ReconciledDescendantEvidence):
            assert self.projection_allowed.wait(10), "descendant refresh was never released"
            return project(evidence)

        monkeypatch.setattr(ReconciledDescendantEvidence, "project", gated_project)

        async def deliver(
            _id: SpawnId, message: str, *, source: str = "control_socket"
        ) -> DeliveryKind:
            self.nudges.append(message)
            self.nudge_sent.set()
            return DeliveryKind.ACKNOWLEDGED

        frames = self.frames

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

        self.receiver = cast("HarnessConnection[Any]", Receiver())
        self.plan = build_drain_plan(
            launch=launch_paths(root, _SPAWN_ID),
            project_root=root,
            emit_event=lambda *_: None,
            deliver=deliver,
            clock=self.clock,
            on_step=self.handled.put_nowait,
            build_spawn_application_service=cast("Any", None),
            receiver=self.receiver,
            config=ConnectionConfig(
                launch=launch_paths(root, _SPAWN_ID),
                harness_id=HarnessId.CLAUDE,
                prompt="probe",
                control_root=root,
                child_env={},
                resident_poll_seconds=0.01,
                resident_deadline_seconds=2.0,
            ),
        )
        assert isinstance(self.plan.coordinator, ResidentDrainCoordinator)
        self.coordinator: ResidentDrainCoordinator = self.plan.coordinator

    @asynccontextmanager
    async def running(self) -> AsyncIterator[asyncio.Task[None]]:
        """Run the drain; leaving the block waits for it to finish on its own."""

        def publish(
            _id: SpawnId, _session: SpawnSession, outcome: DrainOutcome, _cleanup: object
        ) -> DrainOutcome:
            self.outcomes.append(outcome)
            return outcome

        loop = SpawnDrainLoop(
            sessions={
                _SPAWN_ID: cast(
                    "SpawnSession", SimpleNamespace(cancel_sent=False, started_monotonic=0.0)
                )
            },
            run_event_hooks=lambda *_: None,
            publish_terminal=publish,
            fan_out_event=lambda _, event: self.delivered.append(event),
            fan_out_turn_boundary=AsyncMock(),
        )
        drain = asyncio.create_task(
            loop.run(spawn_id=_SPAWN_ID, receiver=self.receiver, drain_plan=self.plan, tracer=None)
        )
        try:
            async with asyncio.timeout(15):
                yield drain
                await drain
        finally:
            self.projection_allowed.set()
            drain.cancel()
            await asyncio.gather(drain, return_exceptions=True)

    async def send(self, kind: str, **payload: object) -> None:
        event = _frame(kind, **payload)
        self.frames.put_nowait(event)
        while await self.handled.get() is not event:
            pass

    def send_final(self, kind: str, **payload: object) -> None:
        """Send a frame the drain ends on; ``running`` waits for the end."""
        self.frames.put_nowait(_frame(kind, **payload))

    async def close(self) -> None:
        self.frames.put_nowait(None)
        while await self.handled.get() != "eof":
            pass

    async def start_background_task(self) -> None:
        """The turn starts a background task and ends with a result while it runs."""
        await self.send(
            "system",
            subtype="background_tasks_changed",
            tasks=[{"task_id": "bg", "description": "Write marker", "task_type": "local_bash"}],
        )
        await self.send("result", subtype="success", result="Still running")
        assert not self.nudges
        assert not self.outcomes

    def signal(self, kind: str) -> Path:
        path = spawn_signal_path(launch_paths(self.root, _SPAWN_ID), kind)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
        return path

    async def advance(self, seconds: float) -> None:
        await wait_until(lambda: self.clock.next_deadline() is not None)
        self.clock.advance(seconds)

    def reports(self) -> list[object]:
        return [
            event.raw.payload["result"]
            for event in self.delivered
            if event.raw.event_type == "result"
        ]


@pytest.mark.asyncio
async def test_claude_waits_for_the_followup_result_after_background_work_ends(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    drain = ClaudeDrain(tmp_path, monkeypatch)
    async with drain.running():
        await drain.start_background_task()
        await refresh_descendants(drain.coordinator)
        await drain.send("system", subtype="task_notification", task_id="bg", status="completed")
        await drain.send("system", subtype="background_tasks_changed", tasks=[])
        # Task completion is not success: Claude's automatic follow-up turn owes a result.
        assert not drain.outcomes
        await drain.send("result", subtype="success", result="Marker read: done")
        # No wake came after that turn's result, so the settle runs out and it closes.
        assert not drain.outcomes
        await drain.advance(NATIVE_WAKE_SETTLE_SECONDS + 0.001)

    assert drain.reports()[-1] == "Marker read: done"
    assert not drain.nudges
    assert [(outcome.status, outcome.authoritative) for outcome in drain.outcomes] == [
        ("succeeded", True)
    ]


@pytest.mark.asyncio
async def test_done_waits_for_the_active_turn_result(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    drain = ClaudeDrain(tmp_path, monkeypatch)
    async with drain.running():
        await drain.start_background_task()
        await refresh_descendants(drain.coordinator)
        await drain.send("assistant", message={"content": []})
        done = drain.signal("done")
        await drain.send("assistant", message={"content": []})
        assert not done.exists()  # consumed
        # The done signal alone must not publish while the turn is active.
        assert not drain.outcomes
        # The native stream stays open after this result.
        drain.send_final("result", subtype="success", result="Final done report")

    assert drain.reports()[-1] == "Final done report"
    assert not drain.nudges
    assert [(outcome.status, outcome.authoritative) for outcome in drain.outcomes] == [
        ("succeeded", True)
    ]


@pytest.mark.asyncio
@pytest.mark.parametrize("done", [False, True], ids=["no-done", "done"])
async def test_an_active_turn_without_a_result_is_nudged_once_then_timed_out(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, done: bool
) -> None:
    drain = ClaudeDrain(tmp_path, monkeypatch)
    async with drain.running():
        await drain.start_background_task()
        await refresh_descendants(drain.coordinator)
        await drain.send("assistant", message={"content": []})
        if done:
            signal = drain.signal("done")
            await drain.send("assistant", message={"content": []})
            assert not signal.exists()
        assert not drain.outcomes
        await drain.advance(3600)
        await drain.nudge_sent.wait()
        assert not drain.outcomes
        await drain.advance(IDLE_NUDGE_ANSWER_SECONDS + 1)

    assert len(drain.nudges) == 1
    assert [outcome.status for outcome in drain.outcomes] == ["timed_out"]
    assert drain.reports() == ["Still running"]


@pytest.mark.asyncio
async def test_an_intentional_stop_while_awaiting_done_closes_once(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    drain = ClaudeDrain(tmp_path, monkeypatch)
    # Hold the descendant refresh so the close outcome waits on its projection.
    drain.projection_allowed.clear()
    async with drain.running():
        await drain.start_background_task()
        close = drain.coordinator.handle_close(intentional_stop=True)
        assert close is not None and close.error == "stream_closed_while_awaiting_done"
        await drain.close()
        assert not drain.outcomes
        drain.projection_allowed.set()

    assert [outcome.error for outcome in drain.outcomes] == ["stream_closed_while_awaiting_done"]


@pytest.mark.asyncio
async def test_rearm_keeps_later_turn_ends_quiet_while_the_task_runs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#872: a rearm while the task still runs keeps later turn ends quiet."""
    drain = ClaudeDrain(tmp_path, monkeypatch)
    async with drain.running():
        await drain.start_background_task()
        await refresh_descendants(drain.coordinator)
        rearm = drain.signal("rearm")
        for _ in range(5):
            await drain.send("assistant", message={"content": []})
            assert not rearm.exists()  # consumed
            await drain.send("result", subtype="success", result="Still running")
        assert not drain.nudges
        assert not drain.outcomes
        await drain.close()
