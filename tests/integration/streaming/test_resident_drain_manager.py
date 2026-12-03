from __future__ import annotations

import asyncio
import json
from pathlib import Path

import pytest

import meridian.lib.ops.spawn.control as spawn_control
from meridian.lib.bootstrap.services import prepare_for_runtime_write
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.extractors.codex import CODEX_EXTRACTOR
from meridian.lib.launch.report import extract_or_fallback_report
from meridian.lib.ops.spawn.models import SpawnRearmInput
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.streaming import resident_drain
from meridian.lib.streaming.hold_state import IDLE_NUDGE_ANSWER_SECONDS
from tests.support import legacy_rows
from tests.support.launch_paths import launch_paths
from tests.support.pi import start_row
from tests.support.resident_drain import (
    ResidentDrainHarness,
    next_turn_boundary,
    resident_event,
    wait_until,
)


@pytest.mark.asyncio
async def test_codex_failed_turn_completed_preserves_terminal_error(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    harness = ResidentDrainHarness(tmp_path, HarnessId.CODEX)
    connection = harness.connection
    manager = await harness.start_manager(monkeypatch)

    connection.emit(
        resident_event(
            HarnessId.CODEX,
            "turn/completed",
            {
                "turn": {
                    "status": "failed",
                    "error": {"message": "The requested model is not supported."},
                }
            },
        )
    )

    try:
        outcome = await asyncio.wait_for(manager.wait_for_completion(spawn_id), 10)
        assert outcome is not None
        assert outcome.status == "failed"
        assert outcome.exit_code == 1
        assert outcome.error == "The requested model is not supported."
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("harness_id", "event_type", "close_diagnostic"),
    (
        pytest.param(
            HarnessId.CODEX,
            "turn/completed",
            "no close frame received or sent",
            id="codex",
        ),
        pytest.param(
            HarnessId.OPENCODE,
            "session.idle",
            "OpenCode subprocess exited with code 17.\n\n"
            "OpenCode subprocess stderr:\n"
            "fatal backend detail",
            id="opencode",
        ),
    ),
)
async def test_codex_backend_death_with_pending_success_waits_for_child(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    harness_id: HarnessId,
    event_type: str,
    close_diagnostic: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), harness_id, None)
    start_row(tmp_path, "p2", HarnessId.CODEX, str(spawn_id))
    harness = ResidentDrainHarness(tmp_path, harness_id)
    connection = harness.connection
    manager = await harness.start_manager(monkeypatch)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(resident_event(harness_id, event_type, {}))
    await next_turn_boundary(subscriber)
    connection.fail_backend(close_diagnostic)
    completion = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await harness.await_step("meridian/error/connectionClosed")
        assert not completion.done()
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        harness.request_refresh()
        outcome = await asyncio.wait_for(completion, 10)
        assert outcome is not None
        assert outcome.status == "succeeded", outcome
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "event_type",
    [pytest.param("session.idle", id="idle"), pytest.param("session.error", id="error")],
)
async def test_opencode_child_session_idle_does_not_finalize_parent(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    event_type: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None)
    harness = ResidentDrainHarness(tmp_path, HarnessId.OPENCODE)
    connection = harness.connection
    manager = await harness.start_manager(monkeypatch)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    child_event = resident_event(
        HarnessId.OPENCODE,
        event_type,
        {"type": event_type, "properties": {"sessionID": "ses-child"}},
    )
    connection.emit(child_event)

    try:
        observed = await subscriber.get()
        assert observed is not None
        assert observed.raw == child_event
        assert observed.semantics.terminal is None
        await harness.await_step(event_type)
        row = spawn_store.get_spawn(tmp_path, spawn_id)
        assert row is not None and row.status == "running"

        connection.emit(
            resident_event(
                HarnessId.OPENCODE,
                "session.idle",
                {"type": "session.idle", "properties": {"sessionID": "ses-resident"}},
            )
        )
        await wait_until(lambda: bool(connection.fake_resident_backend.injected_messages))
        await harness.advance(resident_drain.ASK_GRACE_SECONDS + 0.001)
        outcome = await asyncio.wait_for(manager.wait_for_completion(spawn_id), 10)
        assert outcome is not None
        assert outcome.status == "succeeded"
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_resident_reconciles_finalizing_child_with_durable_report_as_done(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spawn_id = SpawnId("p1")
    child_id = SpawnId("p2")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None)
    with LaunchSlot() as child_launch:
        start_row(tmp_path, str(child_id), HarnessId.CODEX, str(spawn_id), launch_lock=child_launch)
    legacy_rows.mark_finalizing(tmp_path, str(child_id))
    launch_paths(tmp_path, str(child_id)).report.write_text(
        "# Report\n\nChild completed.\n",
        encoding="utf-8",
    )
    harness = ResidentDrainHarness(tmp_path, HarnessId.OPENCODE)
    connection = harness.connection
    manager = await harness.start_manager(monkeypatch)

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))

    try:
        assessment = await harness.initial_assessment()
        assert assessment.disposition == "ready", assessment
        await wait_until(lambda: bool(connection.fake_resident_backend.injected_messages))
        await harness.advance(resident_drain.ASK_GRACE_SECONDS + 0.001)
        outcome = await asyncio.wait_for(manager.wait_for_completion(spawn_id), 10)
        assert outcome is not None
        assert outcome.status == "succeeded"
        assert connection.fake_resident_backend.awaiting_done_values[-1] is False
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_rearm_at_terminal_event_rejects_done_and_first_candidate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    live_launches,
) -> None:
    from meridian.lib.state.spawn_signals import write_spawn_signal

    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None, launch_lock=live_launches())
    start_row(tmp_path, "p2", HarnessId.CODEX, str(spawn_id), launch_lock=live_launches())
    harness = ResidentDrainHarness(tmp_path, HarnessId.OPENCODE)
    connection = harness.connection
    manager = await harness.start_manager(monkeypatch)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))
    await next_turn_boundary(subscriber)
    write_spawn_signal(launch_paths(tmp_path, spawn_id), "done")
    write_spawn_signal(launch_paths(tmp_path, spawn_id), "rearm")
    harness.request_refresh()
    completion = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await wait_until(
            lambda: (
                (row := spawn_store.get_spawn(tmp_path, spawn_id)) is not None
                and row.resident_rearm_count == 1
            ),
            description="candidate-scoped rearm consumption",
        )
        assert not completion.done()
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        harness.request_refresh()
        # p2 was all the rearm held, and there is no candidate, so row C1c asks.
        backend = connection.fake_resident_backend
        await wait_until(
            lambda: len(backend.injected_messages) == 1,
            description="the ask once the rearm's blocker clears",
        )
        assert not completion.done()
        connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))
        outcome = await asyncio.wait_for(completion, 10)
        assert outcome is not None
        assert outcome.status == "succeeded"
        row = spawn_store.get_spawn(tmp_path, spawn_id)
        assert row is not None
        assert row.resident_rearm_count == 1
        assert connection.fake_resident_backend.awaiting_done_values[-1] is False
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_spawn_rearm_op_extends_resident_deadline(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    live_launches,
) -> None:
    from meridian.lib.bootstrap import services as bootstrap_services
    from meridian.lib.state.spawn_tree import active_descendants

    reaped_spawn_ids: list[str] = []

    class _FakeService:
        async def cancel_descendants(self, root_id: SpawnId) -> set[str]:
            reaped_ids: set[str] = set()
            for descendant in active_descendants(runtime_root, root_id):
                reaped_ids.add(descendant.id)
                reaped_spawn_ids.append(descendant.id)
                spawn_store.finalize_spawn(
                    runtime_root,
                    descendant.id,
                    "cancelled",
                    130,
                    origin="cancel",
                    error="cancelled",
                )
            return reaped_ids

    project_root = tmp_path / "repo"
    project_root.mkdir()
    prepared = prepare_for_runtime_write(project_root)
    runtime_root = prepared.runtime_root
    assert runtime_root is not None

    monkeypatch.setattr(
        bootstrap_services,
        "build_spawn_application_service_from_roots",
        lambda _project_root, _runtime_root: _FakeService(),
    )
    spawn_id = SpawnId("p1")
    start_row(runtime_root, str(spawn_id), HarnessId.CODEX, None, launch_lock=live_launches())
    start_row(runtime_root, "p2", HarnessId.CODEX, str(spawn_id), launch_lock=live_launches())
    harness = ResidentDrainHarness(runtime_root, HarnessId.CODEX)
    connection = harness.connection
    manager = await harness.start_manager(
        monkeypatch,
        project_root=project_root,
        resident_deadline_seconds=0.2,
    )

    connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))
    completion_task = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        assessment = await harness.initial_assessment()
        assert assessment.disposition == "blocked", assessment
        assert connection.fake_resident_backend.awaiting_done_values == [True]
        assert not completion_task.done()
        # Save the rearm below the original deadline. A heartbeat makes the
        # drain handle the signal without resetting the work deadline.
        harness.clock.advance(0.15)
        heartbeat = resident_event(HarnessId.CODEX, "thread/tokenUsage/updated", {})

        result = spawn_control.spawn_rearm_sync(
            SpawnRearmInput(spawn_id=str(spawn_id), reason="p2 is still running"),
            ctx=RuntimeContext(spawn_id=spawn_id),
            prepared=prepared,
        )
        assert result.status == "succeeded"

        connection.emit(heartbeat)
        await harness.await_step(heartbeat.event_type)
        row = spawn_store.get_spawn(runtime_root, spawn_id)
        assert row is not None and row.resident_rearm_count == 1
        asks = len(connection.fake_resident_backend.injected_messages)

        harness.clock.advance(0.06)
        connection.emit(heartbeat)
        await harness.await_step(heartbeat.event_type)
        assert not completion_task.done()
        assert len(connection.fake_resident_backend.injected_messages) == asks

        harness.clock.advance(0.2)
        connection.emit(heartbeat)
        await wait_until(lambda: len(connection.fake_resident_backend.injected_messages) > asks)
        harness.clock.advance(IDLE_NUDGE_ANSWER_SECONDS + 0.001)
        connection.emit(heartbeat)
        outcome = await asyncio.wait_for(completion_task, 10)
        assert outcome is not None
        assert outcome.status == "timed_out"
        assert outcome.error == "resident_deadline_expired"
        await wait_until(
            lambda: reaped_spawn_ids == ["p2"],
            description="resident descendant cleanup",
        )
        assert reaped_spawn_ids == ["p2"]
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_codex_resident_finalization_preserves_artifact_report(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    spawn_id = SpawnId("p1")
    child_id = SpawnId("p2")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    start_row(tmp_path, str(child_id), HarnessId.OPENCODE, str(spawn_id))
    harness = ResidentDrainHarness(tmp_path, HarnessId.CODEX)
    connection = harness.connection
    manager = await harness.start_manager(monkeypatch)
    fold = CODEX_EXTRACTOR.create_fold()
    manager.register_event_hook(spawn_id, fold)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(
        resident_event(
            HarnessId.CODEX,
            "item/completed",
            {"item": {"type": "agentMessage", "text": "Resident report."}},
        )
    )
    connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))

    try:
        await next_turn_boundary(subscriber)
        row = spawn_store.get_spawn(tmp_path, spawn_id)
        assert row is not None and row.status == "running"
        connection.emit(
            resident_event(
                HarnessId.CODEX,
                "item/completed",
                {"item": {"type": "agentMessage", "text": "Done."}},
            )
        )
        connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))
        await next_turn_boundary(subscriber)
        spawn_store.finalize_spawn(
            tmp_path,
            child_id,
            "succeeded",
            0,
            origin="runner",
        )
        harness.request_refresh()
        await wait_until(lambda: bool(connection.fake_resident_backend.injected_messages))
        await harness.advance(resident_drain.ASK_GRACE_SECONDS + 0.001)
        outcome = await asyncio.wait_for(manager.wait_for_completion(spawn_id), 10)
        assert outcome is not None
        assert outcome.status == "succeeded"
        facts = fold.facts
        assert facts.final_text == "Done."
        assert facts.completion_text == "Resident report."
        report = extract_or_fallback_report(launch_paths(tmp_path, spawn_id), facts=facts)
        assert report.content == "Resident report."
        assert report.source == "assistant_message"
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("harness_id", "event_type"),
    (
        pytest.param(HarnessId.CODEX, "turn/completed", id="codex"),
        pytest.param(HarnessId.OPENCODE, "session.idle", id="opencode"),
    ),
)
async def test_completion_nudge_is_journaled_as_a_control_action(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    harness_id: HarnessId,
    event_type: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), harness_id, None)
    harness = ResidentDrainHarness(tmp_path, harness_id)
    connection = harness.connection
    can_exit = asyncio.Event()
    stop_published = asyncio.Event()
    stop = connection.stop

    async def wait_for_exit(*, reason=None, **kwargs):
        if reason == "stop_spawn":
            connection.close_stream()
        else:
            await can_exit.wait()
        return await stop(reason=reason, **kwargs)

    monkeypatch.setattr(connection, "stop", wait_for_exit)
    manager = await harness.start_manager(monkeypatch, observe_steps=False)
    publish = manager._publish_terminal
    stop_task = None

    def observe_publication(*args, **kwargs):
        outcome = publish(*args, **kwargs)
        if asyncio.current_task() is stop_task:
            stop_published.set()
        return outcome

    monkeypatch.setattr(manager, "_publish_terminal", observe_publication)
    connection.emit(resident_event(harness_id, event_type, {}))
    try:
        journal = launch_paths(tmp_path, spawn_id).control_actions
        await wait_until(lambda: journal.is_file() and bool(journal.read_text().strip()))
        rows = [json.loads(line) for line in journal.read_text(encoding="utf-8").splitlines()]
        assert {row["source"] for row in rows} == {"completion_nudge"}
        assert {row["action"] for row in rows} == {"inject"}

        stop_task = asyncio.create_task(manager.stop_spawn(spawn_id))
        await asyncio.wait_for(stop_published.wait(), 10)
        assert not stop_task.done(), "stop returned while the connection was still alive"
    finally:
        can_exit.set()
        if stop_task is None:
            await manager.stop_spawn(spawn_id)
        else:
            await asyncio.wait_for(stop_task, 10)
