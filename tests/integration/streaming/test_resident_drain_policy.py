"""Resident hold precedence, refresh validation and cleanup."""

from __future__ import annotations

from pathlib import Path

import pytest

from meridian.lib.core.delivery import DeliveryError
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.semantics import (
    TerminalEventOutcome,
    normalize_event,
)
from meridian.lib.state import spawn_store
from meridian.lib.state.history_index import HistoryIndexIncomplete
from meridian.lib.state.spawn_signals import write_spawn_signal
from meridian.lib.streaming import descendant_evidence as descendant_evidence_module
from meridian.lib.streaming.drain_policy import (
    DrainAction,
)
from meridian.lib.streaming.resident_drain import ResidentDrainCoordinator
from tests.support.fakes import FakeClock
from tests.support.launch_paths import launch_paths
from tests.support.pi import start_row
from tests.support.resident_drain import (
    FakeResidentConnection,
    ResidentDrainHarness,
    await_validation,
    coordinator_with_candidate,
    expire_idle_window,
    refresh_descendants,
    resident_event,
    start_turn,
)

_SUCCESS = TerminalEventOutcome(status="succeeded", exit_code=0)
_TERMINATE = DrainAction(terminate=True, emit_turn_boundary=False)
_EVENT = resident_event(HarnessId.CODEX, "turn/completed", {})


def _coordinator(
    tmp_path: Path,
    *,
    deadline_seconds: float = 10.0,
    rearm_budget: int | None = None,
) -> tuple[ResidentDrainCoordinator, FakeResidentConnection, FakeClock]:
    start_row(tmp_path, "p1", HarnessId.CODEX, None)
    harness = ResidentDrainHarness(tmp_path)
    return (
        harness.coordinator(
            deadline_seconds=deadline_seconds, poll_seconds=1.0, rearm_budget=rearm_budget
        ),
        harness.connection,
        harness.clock,
    )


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
    coordinator, _, clock = _coordinator(tmp_path)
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
    coordinator, connection, clock = _coordinator(tmp_path)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    terminal = await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
    assert terminal.emit_turn_boundary is True
    await refresh_descendants(coordinator)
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
    coordinator, connection, clock = _coordinator(tmp_path)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    terminal = await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
    assert terminal.emit_turn_boundary is True

    await refresh_descendants(coordinator)
    assert (await coordinator.handle_aux_wake()).recorded_outcome is None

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
    coordinator, connection, clock = _coordinator(tmp_path)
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


@pytest.mark.asyncio
@pytest.mark.parametrize("recovers", [False, True], ids=["unreadable", "recovers"])
async def test_terminal_done_depends_on_readable_descendant_evidence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    recovers: bool,
) -> None:
    start_row(tmp_path, "p1", HarnessId.CODEX, None)
    harness = ResidentDrainHarness(tmp_path)
    coordinator = harness.coordinator()
    readable = False
    snapshot = descendant_evidence_module.HistoryIndex.snapshot

    def read_snapshot(index, *, deadline=None):
        if not readable:
            raise HistoryIndexIncomplete("descendant evidence unavailable")
        return snapshot(index, deadline=deadline)

    monkeypatch.setattr(descendant_evidence_module.HistoryIndex, "snapshot", read_snapshot)
    try:
        waiting = await coordinator.handle_terminal_event(_EVENT, _SUCCESS, _TERMINATE)
        assert waiting.recorded_outcome is None and waiting.emit_turn_boundary
        assert harness.connection.fake_resident_backend.awaiting_done_values == [True]
        await refresh_descendants(coordinator)
        assert (await coordinator.handle_aux_wake()).recorded_outcome is None
        assert coordinator.state.assessment.disposition == "unknown"

        write_spawn_signal(launch_paths(tmp_path, "p1"), "done")
        assert (await coordinator.handle_timeout()).recorded_outcome is None
        if recovers:
            readable = True
            await refresh_descendants(coordinator)
            assert (await coordinator.handle_aux_wake()).recorded_outcome == _SUCCESS
        else:
            harness.clock.advance(30.0)
            expired = (await coordinator.handle_timeout()).recorded_outcome
            assert expired is not None
            assert (expired.status, expired.exit_code, expired.error) == (
                "failed",
                1,
                "resident_evidence_unreadable",
            )
    finally:
        await coordinator.stop()


@pytest.mark.asyncio
async def test_rejected_success_validation_preserves_resident_wait_protection(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    live_launches,
) -> None:

    start_row(tmp_path, "p1", HarnessId.CODEX, None, launch_lock=live_launches())
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1", launch_lock=live_launches())
    harness = ResidentDrainHarness(tmp_path)
    connection = harness.connection
    coordinator = harness.coordinator()
    terminal = _SUCCESS
    from threading import Event

    gate = Event()
    block_validation = False
    project = descendant_evidence_module.ReconciledDescendantEvidence.project

    def project_after_child(evidence):
        if block_validation:
            assert gate.wait(10), "child was not published before validation"
        return project(evidence)

    monkeypatch.setattr(
        descendant_evidence_module.ReconciledDescendantEvidence, "project", project_after_child
    )
    try:
        await coordinator.start()
        await coordinator.handle_terminal_event(
            resident_event(HarnessId.CODEX, "turn/completed", {}),
            terminal,
            DrainAction(terminate=True, emit_turn_boundary=False),
        )
        assert connection.fake_resident_backend.awaiting_done_values == [True]

        await refresh_descendants(coordinator)
        await coordinator.handle_aux_wake()
        await start_turn(coordinator)
        await coordinator.handle_terminal_event(_EVENT, terminal, _TERMINATE)

        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        await refresh_descendants(coordinator)
        block_validation = True
        proposed = await coordinator.handle_aux_wake()
        assert proposed.recorded_outcome is None
        assert coordinator.state.phase == "validating"

        start_row(tmp_path, "p3", HarnessId.CODEX, "p1", launch_lock=live_launches())
        gate.set()
        await await_validation(coordinator)
        rejected = await coordinator.handle_aux_wake()

        assert rejected.recorded_outcome is None
        assert connection.fake_resident_backend.awaiting_done_values
        assert connection.fake_resident_backend.awaiting_done_values[-1] is True
    finally:
        gate.set()
        await coordinator.stop()


@pytest.mark.asyncio
async def test_deadline_returns_timed_out_when_descendant_reap_fails(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from meridian.lib.bootstrap import services as bootstrap_services

    start_row(tmp_path, "p1", HarnessId.CODEX, None)
    harness = ResidentDrainHarness(tmp_path)
    clock = harness.clock
    coordinator = await coordinator_with_candidate(harness)
    cleanup_calls = 0

    class _FailingService:
        async def cancel_descendants(self, root_id: SpawnId) -> set[str]:
            nonlocal cleanup_calls
            _ = root_id
            cleanup_calls += 1
            raise RuntimeError("teardown failed")

    monkeypatch.setattr(
        bootstrap_services,
        "build_spawn_application_service_from_roots",
        lambda _project_root, _runtime_root: _FailingService(),
    )
    clock.advance(10.0)

    decision = await expire_idle_window(coordinator, clock)

    assert decision.recorded_outcome is not None
    assert decision.recorded_outcome.status == "timed_out"
    assert decision.recorded_outcome.error == "resident_deadline_expired"
    assert cleanup_calls == 0
    await _execute_latched_cleanup(coordinator, decision.recorded_outcome)
    assert cleanup_calls == 1

    later_decision = await coordinator.handle_timeout()
    assert later_decision.recorded_outcome is None
    assert cleanup_calls == 1


@pytest.mark.asyncio
@pytest.mark.timeout(10)
async def test_rearm_granted_at_first_candidate_does_not_deadlock_on_spawn_lock(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Persisting the grant takes the spawn lock, so no caller of `decide` may hold it."""

    start_row(tmp_path, "p1", HarnessId.CODEX, None)
    harness = ResidentDrainHarness(tmp_path)
    clock = harness.clock
    coordinator = await coordinator_with_candidate(harness)
    terminal = TerminalEventOutcome(status="succeeded", exit_code=0)
    turn_end = DrainAction(terminate=True, emit_turn_boundary=False)
    event = resident_event(HarnessId.CODEX, "turn/completed", {})

    await coordinator.handle_terminal_event(event, terminal, turn_end)
    write_spawn_signal(launch_paths(tmp_path, "p1"), "rearm")
    await coordinator.handle_timeout()  # rearm drops the candidate
    clock.advance(10.0)
    await coordinator.handle_timeout()  # the idle limit expires: an ask, no candidate
    write_spawn_signal(launch_paths(tmp_path, "p1"), "rearm")

    await coordinator.handle_terminal_event(event, terminal, turn_end)

    row = spawn_store.get_spawn(tmp_path, SpawnId("p1"))
    assert row is not None
    assert row.resident_rearm_count == 2


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "error",
    [DeliveryError("no answer"), ValueError("journal write failed after the send")],
    ids=["delivery_error", "other_exception"],
)
async def test_unknown_nudge_gets_the_grace_and_is_never_resent(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    error: Exception,
) -> None:
    from meridian.lib.streaming import resident_drain as resident_drain_module

    start_row(tmp_path, "p1", HarnessId.CODEX, None)
    monkeypatch.setattr(resident_drain_module, "ASK_GRACE_SECONDS", 5.0)
    harness = ResidentDrainHarness(tmp_path)
    connection, clock = harness.connection, harness.clock
    connection.fake_resident_backend.inject_error = error
    coordinator = harness.coordinator(deadline_seconds=3300.0, poll_seconds=5.0)
    success = TerminalEventOutcome(status="succeeded", exit_code=0)

    await coordinator.handle_terminal_event(
        resident_event(HarnessId.CODEX, "turn/completed", {}),
        success,
        DrainAction(terminate=True, emit_turn_boundary=False),
    )
    await refresh_descendants(coordinator)
    assert (await coordinator.handle_aux_wake()).recorded_outcome is None
    clock.advance(4.9)
    assert (await coordinator.after_event()).recorded_outcome is None
    # Publishing has not started: no validation is pending to hold a close open.
    assert coordinator.should_defer_close() is False

    clock.advance(0.1)
    await coordinator.handle_timeout()
    await await_validation(coordinator)
    decision = await coordinator.handle_aux_wake()

    assert decision.recorded_outcome == success
    assert connection.fake_resident_backend.inject_attempts == 1
