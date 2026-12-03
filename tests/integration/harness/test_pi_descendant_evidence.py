"""Pi completion waits on reconciled descendants and its private work evidence."""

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
from tests.support.pi import PiDrainScenario, pi_event, start_row, write_json

_AGENT_END = pi_event("agent_settled")
_SUCCESS = TerminalEventOutcome(status="succeeded", exit_code=0)
_TERMINATE = DrainAction(terminate=True, emit_turn_boundary=False)
_start_pi = PiDrainScenario.start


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
        await started.await_refresh()
        unpublished = await started.coordinator.handle_aux_wake()
        assert unpublished.recorded_outcome is None
        assert any(
            blocker.identity == "p2"
            for blocker in started.coordinator._coordinator.state.assessment.blockers
        )
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        child_runner.close()
        watcher = started.coordinator._evidence.quiescence_tracker._disk_watcher
        assert watcher is not None
        waiting = asyncio.Event()

        async def wait_for_disk_change() -> None:
            waiting.set()
            await watcher.wait_for_change()

        wake = asyncio.create_task(wait_for_disk_change())
        try:
            await waiting.wait()
            write_json(
                tmp_path / "spawns" / "p1" / "observed-spawns.json",
                {
                    "v": 1,
                    "spawn_id": "p1",
                    "observed_spawn_ids": ["p2"],
                },
            )
            await watcher.force_rescan()
            await asyncio.wait_for(wake, 10)
        finally:
            wake.cancel()
            await asyncio.gather(wake, return_exceptions=True)

        waiting.clear()
        next_wake = asyncio.create_task(wait_for_disk_change())
        try:
            await waiting.wait()
            assert not next_wake.done(), "the watcher delivered the same change twice"
        finally:
            next_wake.cancel()
            await asyncio.gather(next_wake, return_exceptions=True)

        assert await started.settle() == _SUCCESS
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


@pytest.mark.asyncio
async def test_pi_eof_during_stabilization_cannot_bypass_child_validation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    live_launches,
) -> None:
    started = await _start_pi(tmp_path, monkeypatch)
    coordinator = started.coordinator
    try:
        await started.await_refresh()
        await coordinator.handle_aux_wake()
        terminal = await _assess_terminal(started)
        start_row(tmp_path, "p-after-candidate", HarnessId.CODEX, "p1", launch_lock=live_launches())

        assert terminal.recorded_outcome is None
        assert coordinator.handle_close(intentional_stop=False) == _SUCCESS
        assert coordinator.should_defer_close() is True

        started.clock.advance(0.05)
        requested = await coordinator.handle_timeout()
        assert requested.recorded_outcome is None
        await started.await_refresh()
        refreshed = await coordinator.handle_aux_wake()
        started.clock.advance(0.001)
        rejected = await coordinator.handle_timeout()

        assert refreshed.recorded_outcome is None
        assert rejected.recorded_outcome is None
        assert coordinator.classify_outstanding_work().spawn_children is True
    finally:
        await coordinator.stop()
