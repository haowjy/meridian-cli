"""Characterize Pi's reconciled-descendant and private-work authority."""

from __future__ import annotations

import asyncio
from pathlib import Path

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.semantics import TerminalEventOutcome, normalize_event
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.streaming.drain_coordinator import DrainTerminalDecision
from meridian.lib.streaming.drain_policy import DrainAction
from tests.support import legacy_rows
from tests.support.launch_paths import launch_paths
from tests.support.pi import PiDrainScenario, pi_event, write_json
from tests.support.resident_drain import start_row

_AGENT_END = pi_event("agent_settled")
_SUCCESS = TerminalEventOutcome(status="succeeded", exit_code=0)
_TERMINATE = DrainAction(terminate=True, emit_turn_boundary=False)
_start_pi = PiDrainScenario.start


async def _finish_after_refresh(started: PiDrainScenario):  # type: ignore[no-untyped-def]
    decision = None
    for _ in range(5):
        await asyncio.wait_for(started.coordinator.wait_for_aux_wake(), timeout=5)
        decision = await started.coordinator.handle_aux_wake()
        if decision.recorded_outcome is not None:
            return decision
        started.clock.advance(0.05)
        decision = await started.coordinator.handle_timeout()
        if decision.recorded_outcome is not None:
            return decision
    assert decision is not None
    return decision


async def _assess_terminal(started: PiDrainScenario) -> DrainTerminalDecision:
    await started.coordinator.observe_event(normalize_event(_AGENT_END))
    return await started.coordinator.handle_terminal_event(_AGENT_END, _SUCCESS, _TERMINATE)


@pytest.mark.asyncio
async def test_pi_tree_authority_waits_for_finalizing_child_publication_and_consumption(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    start_row(tmp_path, "p1", HarnessId.PI, None)
    # The finalizing child's runner is live: it holds the launch lock until it
    # writes its outcome. A report alone publishes nothing.
    child_runner = LaunchSlot()
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1", launch_lock=child_runner)
    legacy_rows.mark_finalizing(tmp_path, "p2")
    started = await _start_pi(tmp_path, monkeypatch)
    try:
        await _assess_terminal(started)
        launch_paths(tmp_path, "p2").report.write_text(
            "# Report\n\nChild completed.\n",
            encoding="utf-8",
        )
        started.clock.advance(0.25)
        await started.coordinator.handle_timeout()
        await started.coordinator.wait_for_aux_wake()
        unpublished = await started.coordinator.handle_aux_wake()
        assert unpublished.recorded_outcome is None
        assert any(
            blocker.identity == "p2"
            for blocker in started.coordinator._coordinator.state.assessment.blockers
        )
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        child_runner.close()
        write_json(
            tmp_path / "spawns" / "p1" / "observed-spawns.json",
            {
                "v": 1,
                "spawn_id": "p1",
                "observed_spawn_ids": ["p2"],
            },
        )
        started.clock.advance(0.25)
        ready = await started.coordinator.handle_timeout()
        started.clock.advance(0.05)
        await started.coordinator.handle_timeout()
        stabilized = await _finish_after_refresh(started)

        assert ready.recorded_outcome is None
        assert stabilized.recorded_outcome == _SUCCESS
    finally:
        child_runner.close()
        await started.coordinator.stop()


@pytest.mark.asyncio
async def test_pi_tree_only_descendant_triggers_process_exit_cleanup(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    start_row(tmp_path, "p1", HarnessId.PI, None)
    start_row(tmp_path, "p2", HarnessId.CODEX, "p1")
    spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
    start_row(tmp_path, "p3", HarnessId.CODEX, "p2")
    started = await _start_pi(tmp_path, monkeypatch)
    try:
        await _assess_terminal(started)

        exited = await started.coordinator.handle_stream_exit(None)

        assert exited.recorded_outcome is not None
        assert exited.recorded_outcome.error == "pi_process_exited_with_tracked_children"
        assert started.cleanups == []
        request = exited.post_publication_cleanup
        assert request is not None
        await started.coordinator.execute_post_publication_cleanup(request)
        assert started.cleanups == ["pi_process_exit_with_tracked_children"]
    finally:
        await started.coordinator.stop()
