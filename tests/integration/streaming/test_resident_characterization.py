"""Fake-clock characterization of resident completion precedence."""

from __future__ import annotations

from pathlib import Path

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.semantics import (
    TerminalEventOutcome,
    normalize_event,
)
from meridian.lib.state import spawn_store
from meridian.lib.state.spawn_signals import write_spawn_signal
from meridian.lib.streaming import resident_drain as resident_drain_module
from meridian.lib.streaming.drain_policy import DrainAction
from meridian.lib.streaming.resident_drain import ResidentDrainCoordinator
from tests.support.async_determinism import FakeClock
from tests.support.launch_paths import launch_paths
from tests.support.resident_drain import (
    FakeResidentConnection,
    descendant_cancellation_from_roots,
    expire_idle_window,
    resident_event,
    start_row,
    start_turn,
)

_SUCCESS = TerminalEventOutcome(status="succeeded", exit_code=0)
_TERMINATE = DrainAction(terminate=True, emit_turn_boundary=False)
_EVENT = resident_event(HarnessId.CODEX, "turn/completed", {})


def _coordinator(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    deadline_seconds: float = 10.0,
    rearm_budget: int | None = None,
) -> tuple[ResidentDrainCoordinator, FakeResidentConnection, FakeClock]:
    clock = FakeClock(start=100.0)
    monkeypatch.setattr(resident_drain_module.time, "monotonic", clock.monotonic)
    start_row(tmp_path, "p1", HarnessId.CODEX, None)
    connection = FakeResidentConnection(HarnessId.CODEX)
    coordinator = ResidentDrainCoordinator.build(
        launch=launch_paths(tmp_path, SpawnId("p1")),
        send_nudge=connection.send_user_message,
        backend=connection.resident_backend,
        backend_dead=connection.backend_dead,
        native=None,
        deadline_seconds=deadline_seconds,
        poll_seconds=1.0,
        rearm_budget=rearm_budget,
        cancel_descendants=descendant_cancellation_from_roots(tmp_path, tmp_path),
    )
    return coordinator, connection, clock


def _install_cleanup_recorder(
    monkeypatch: pytest.MonkeyPatch,
    calls: list[SpawnId],
) -> None:
    from meridian.lib.bootstrap import services as bootstrap_services

    class _CleanupService:
        async def cancel_descendants(self, root_id: SpawnId) -> set[str]:
            calls.append(root_id)
            return set()

    def _build_cleanup_service(
        _project_root: Path,
        _runtime_root: Path,
    ) -> _CleanupService:
        return _CleanupService()

    monkeypatch.setattr(
        bootstrap_services,
        "build_spawn_application_service_from_roots",
        _build_cleanup_service,
    )


async def _execute_latched_cleanup(
    coordinator: ResidentDrainCoordinator,
    outcome: TerminalEventOutcome | None,
) -> None:
    exit_decision = await coordinator.handle_stream_exit(outcome)
    request = exit_decision.post_publication_cleanup
    assert request is not None
    await coordinator.execute_post_publication_cleanup(request)


@pytest.mark.asyncio
async def test_resident_rearm_budget_exhaustion_ignores_signal_and_times_out_distinctly(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    coordinator, _connection, clock = _coordinator(
        tmp_path,
        monkeypatch,
        rearm_budget=1,
    )
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)

    clock.advance(5.0)
    await start_turn(coordinator)
    spawn_store.finalize_spawn(tmp_path, "p2", "succeeded", 0, origin="runner")
    write_spawn_signal(launch_paths(tmp_path, "p1"), "rearm")
    await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)

    clock.advance(10.0)
    write_spawn_signal(launch_paths(tmp_path, "p1"), "rearm")
    expired = await expire_idle_window(coordinator, clock)

    assert expired.recorded_outcome is not None
    assert expired.recorded_outcome.status == "timed_out"
    assert expired.recorded_outcome.error == "resident_rearm_budget_exhausted"
    row = spawn_store.get_spawn(tmp_path, SpawnId("p1"))
    assert row is not None
    assert row.resident_rearm_count == 1


@pytest.mark.parametrize(
    ("event_type", "payload", "in_turn", "renews"),
    [
        ("item/started", {"item": {"type": "agentMessage"}}, True, True),
        ("item/commandExecution/outputDelta", {}, True, True),
        ("item/commandExecution/outputDelta", {}, False, False),
        ("item/started", {"item": {"type": "userMessage"}}, True, False),
        ("turn/started", {}, False, False),
        ("thread/tokenUsage/updated", {}, True, False),
    ],
)
@pytest.mark.asyncio
async def test_codex_events_renew_the_idle_window_only_for_work(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    event_type: str,
    payload: dict[str, object],
    in_turn: bool,
    renews: bool,
) -> None:
    """Replay of live Codex frames: nudges, heartbeats and background output are not work."""
    coordinator, _, clock = _coordinator(tmp_path, monkeypatch)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
    clock.advance(5.0)
    if in_turn:
        await coordinator.observe_event(
            normalize_event(resident_event(HarnessId.CODEX, "turn/started", {}))
        )

    await coordinator.observe_event(
        normalize_event(resident_event(HarnessId.CODEX, event_type, payload))
    )

    timeout = coordinator.next_timeout()
    assert timeout is not None
    assert (timeout > 8.0) is renews


@pytest.mark.asyncio
async def test_wait_done_signal_beats_already_expired_deadline(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    coordinator, connection, clock = _coordinator(tmp_path, monkeypatch)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    terminal = await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
    assert terminal.emit_turn_boundary is True
    await coordinator.wait_for_aux_wake()
    assert (await coordinator.handle_aux_wake()).recorded_outcome is None

    cleanup_calls: list[SpawnId] = []
    _install_cleanup_recorder(monkeypatch, cleanup_calls)
    clock.advance(10.0)
    write_spawn_signal(launch_paths(tmp_path, "p1"), "done")
    decision = await coordinator.handle_timeout()

    # `done` closes over p2, and closing takes p2 with it.
    assert decision.recorded_outcome == _SUCCESS
    exit_decision = await coordinator.handle_stream_exit(decision.recorded_outcome)
    assert exit_decision.post_publication_cleanup is not None
    await coordinator.execute_post_publication_cleanup(exit_decision.post_publication_cleanup)
    assert cleanup_calls == [SpawnId("p1")]
    assert connection.fake_resident_backend.awaiting_done_values == [True, False]


@pytest.mark.asyncio
async def test_plain_terminal_deadline_is_not_reset_by_later_polls(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Current plain-terminal behavior sets one deadline; polls do not extend it."""
    coordinator, connection, clock = _coordinator(tmp_path, monkeypatch)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    terminal = await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
    assert terminal.emit_turn_boundary is True

    clock.advance(4.0)
    first_poll = await coordinator.handle_timeout()
    assert first_poll.recorded_outcome is None
    clock.advance(5.0)
    second_poll = await coordinator.handle_timeout()
    assert second_poll.recorded_outcome is None

    cleanup_calls: list[SpawnId] = []
    _install_cleanup_recorder(monkeypatch, cleanup_calls)
    clock.advance(1.0)
    deadline = await expire_idle_window(coordinator, clock)
    assert deadline.recorded_outcome is not None
    assert deadline.recorded_outcome.status == "timed_out"
    assert deadline.recorded_outcome.error == "resident_deadline_expired"
    assert cleanup_calls == []
    await _execute_latched_cleanup(coordinator, deadline.recorded_outcome)
    assert cleanup_calls == [SpawnId("p1")]
    assert connection.fake_resident_backend.awaiting_done_values == [True, False]

    later_poll = await coordinator.handle_timeout()
    assert later_poll.recorded_outcome is None
    assert cleanup_calls == [SpawnId("p1")]


@pytest.mark.asyncio
async def test_terminal_nonterminating_action_wins_and_clears_resident_wait(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    coordinator, connection, clock = _coordinator(tmp_path, monkeypatch)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    waiting = await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
    assert waiting.emit_turn_boundary is True

    clock.advance(1.0)
    cancelled = TerminalEventOutcome(
        status="cancelled",
        exit_code=130,
        error="cancelled",
    )
    decision = await coordinator.handle_terminal_event(
        _EVENT,
        cancelled,
        DrainAction(terminate=False, emit_turn_boundary=True),
    )

    assert decision.recorded_outcome is None
    assert decision.emit_turn_boundary is True
    assert coordinator.handle_close(intentional_stop=False) is None
    assert connection.fake_resident_backend.awaiting_done_values == [True, False]
