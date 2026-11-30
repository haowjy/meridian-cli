from __future__ import annotations

import asyncio
import json
from collections.abc import Callable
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
from meridian.lib.streaming.drain_policy import (
    PersistentDrainPolicy,
)
from tests.support import legacy_rows
from tests.support.async_determinism import (
    AsyncDeterminism,
    assert_still_pending,
    wait_until,
)
from tests.support.launch_paths import launch_paths
from tests.support.pi import start_row
from tests.support.resident_drain import (
    FakeResidentConnection,
    next_turn_boundary,
    resident_event,
    start_manager,
)
from tests.support.spawn_manager import active_connection


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("harness_id", "event_type"),
    (
        pytest.param(HarnessId.CODEX, "turn/completed", id="codex"),
        pytest.param(HarnessId.OPENCODE, "session.idle", id="opencode"),
    ),
)
async def test_codex_terminal_success_without_live_children_finalizes_immediately(
    tmp_path: Path,
    harness_id: HarnessId,
    event_type: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), harness_id, None)
    connection = FakeResidentConnection(harness_id)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

    connection.emit(resident_event(harness_id, event_type, {}))

    try:
        outcome = await manager.wait_for_completion(spawn_id)
        assert outcome is not None
        assert outcome.status == "succeeded"
        assert connection.fake_resident_backend.awaiting_done_values[-1] is False
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_codex_failed_turn_completed_preserves_terminal_error(
    tmp_path: Path,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    connection = FakeResidentConnection(HarnessId.CODEX)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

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
        outcome = await manager.wait_for_completion(spawn_id)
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
    harness_id: HarnessId,
    event_type: str,
    close_diagnostic: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), harness_id, None)
    start_row(tmp_path, "p2", HarnessId.CODEX, str(spawn_id))
    connection = FakeResidentConnection(harness_id)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(resident_event(harness_id, event_type, {}))
    await next_turn_boundary(subscriber)
    connection.fail_backend(close_diagnostic)
    completion = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await assert_still_pending(completion)
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        outcome = await completion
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
    event_type: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None)
    connection = FakeResidentConnection(HarnessId.OPENCODE)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)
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
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )

        connection.emit(
            resident_event(
                HarnessId.OPENCODE,
                "session.idle",
                {"type": "session.idle", "properties": {"sessionID": "ses-resident"}},
            )
        )
        outcome = await manager.wait_for_completion(spawn_id)
        assert outcome is not None
        assert outcome.status == "succeeded"
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.parametrize(
    "harness_id,event_type",
    [
        (HarnessId.CODEX, "turn/completed"),
        (HarnessId.OPENCODE, "session.idle"),
    ],
)
@pytest.mark.asyncio
async def test_resident_persistent_policy_emits_boundary_and_stays_alive(
    tmp_path: Path,
    harness_id: HarnessId,
    event_type: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), harness_id, None)
    connection = FakeResidentConnection(harness_id)
    manager = await start_manager(
        tmp_path,
        connection,
        spawn_id=spawn_id,
        drain_policy=PersistentDrainPolicy(),
    )
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(resident_event(harness_id, event_type, {}))

    try:
        await next_turn_boundary(subscriber)
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )
        assert active_connection(manager, spawn_id) is connection
        assert True not in connection.fake_resident_backend.awaiting_done_values
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_opencode_terminal_success_resides_until_child_finishes(
    tmp_path: Path,
) -> None:
    spawn_id = SpawnId("p1")
    child_id = SpawnId("p2")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None)
    start_row(tmp_path, str(child_id), HarnessId.CODEX, str(spawn_id))
    connection = FakeResidentConnection(HarnessId.OPENCODE)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))

    try:
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )
        assert active_connection(manager, spawn_id) is connection
        assert connection.fake_resident_backend.awaiting_done_values[-1] is True

        spawn_store.finalize_spawn(
            tmp_path,
            child_id,
            "succeeded",
            0,
            origin="runner",
        )
        outcome = await manager.wait_for_completion(spawn_id)
        assert outcome is not None
        assert outcome.status == "succeeded"
        assert connection.fake_resident_backend.awaiting_done_values[-1] is False
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_resident_reconciles_finalizing_child_with_durable_report_as_done(
    tmp_path: Path,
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
    connection = FakeResidentConnection(HarnessId.OPENCODE)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))

    try:
        outcome = await manager.wait_for_completion(spawn_id)
        assert outcome is not None
        assert outcome.status == "succeeded"
        assert connection.fake_resident_backend.awaiting_done_values[-1] is False
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_resident_still_waits_on_genuinely_active_finalizing_child(
    tmp_path: Path,
) -> None:
    spawn_id = SpawnId("p1")
    child_id = SpawnId("p2")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None)
    start_row(tmp_path, str(child_id), HarnessId.CODEX, str(spawn_id))
    legacy_rows.mark_finalizing(tmp_path, str(child_id))
    connection = FakeResidentConnection(HarnessId.OPENCODE)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))

    try:
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )
        assert active_connection(manager, spawn_id) is connection
        assert connection.fake_resident_backend.awaiting_done_values[-1] is True
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_rearm_at_terminal_event_rejects_done_and_first_candidate(
    tmp_path: Path,
    live_launches,
) -> None:
    from meridian.lib.state.spawn_signals import write_spawn_signal

    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None, launch_lock=live_launches())
    start_row(tmp_path, "p2", HarnessId.CODEX, str(spawn_id), launch_lock=live_launches())
    connection = FakeResidentConnection(HarnessId.OPENCODE)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))
    await next_turn_boundary(subscriber)
    write_spawn_signal(launch_paths(tmp_path, spawn_id), "done")
    write_spawn_signal(launch_paths(tmp_path, spawn_id), "rearm")
    completion = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await wait_until(
            lambda: (
                (row := spawn_store.get_spawn(tmp_path, spawn_id)) is not None
                and row.resident_rearm_count == 1
            ),
            description="candidate-scoped rearm consumption",
        )
        await assert_still_pending(completion)
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        # p2 was all the rearm held, and there is no candidate, so row C1c asks.
        backend = connection.fake_resident_backend
        await wait_until(
            lambda: len(backend.injected_messages) == 1,
            description="the ask once the rearm's blocker clears",
        )
        await assert_still_pending(completion)
        connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))
        outcome = await completion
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
    from meridian.lib.streaming import resident_drain as resident_drain_module

    determinism = AsyncDeterminism(start=100.0)
    determinism.install(monkeypatch, monotonic_modules=(resident_drain_module,))
    determinism.install_on_running_loop(monkeypatch)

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
    connection = FakeResidentConnection(HarnessId.CODEX)
    manager = await start_manager(
        runtime_root,
        connection,
        spawn_id=spawn_id,
        project_root=project_root,
        resident_deadline_seconds=0.2,
        resident_poll_seconds=0.01,
    )

    connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))
    completion_task = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await wait_until(
            lambda: connection.fake_resident_backend.awaiting_done_values == [True],
            timeout=1.0,
            on_tick=lambda: determinism.advance(0.01),
            description="resident awaiting-done state",
        )
        await assert_still_pending(completion_task)

        await determinism.sleep(0.18)

        result = spawn_control.spawn_rearm_sync(
            SpawnRearmInput(spawn_id=str(spawn_id), reason="p2 is still running"),
            ctx=RuntimeContext(spawn_id=spawn_id),
            prepared=prepared,
        )
        assert result.status == "succeeded"

        await determinism.sleep(0.05)
        await determinism.sleep(0.03)
        await assert_still_pending(completion_task)

        await determinism.sleep(0.2)
        outcome = await completion_task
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
async def test_resident_wait_fans_out_turn_boundary_to_subscriber(tmp_path: Path) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    start_row(tmp_path, "p2", HarnessId.OPENCODE, str(spawn_id))
    connection = FakeResidentConnection(HarnessId.CODEX)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)
    subscriber = manager.subscribe(spawn_id)
    assert subscriber is not None

    connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))

    try:
        boundary = await next_turn_boundary(subscriber)
        assert boundary.payload["status"] == "succeeded"
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_child_written_before_terminalresident_event_is_processed_prevents_early_finalize(
    tmp_path: Path,
) -> None:
    spawn_id = SpawnId("p1")
    child_id = SpawnId("p2")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    connection = FakeResidentConnection(HarnessId.CODEX)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

    connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))
    start_row(tmp_path, str(child_id), HarnessId.OPENCODE, str(spawn_id))

    try:
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )
        spawn_store.finalize_spawn(tmp_path, child_id, "succeeded", 0, origin="runner")
        outcome = await manager.wait_for_completion(spawn_id)
        assert outcome is not None
        assert outcome.status == "succeeded"
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "mark_backend",
    (
        pytest.param(lambda connection: connection.mark_failed(), id="dead"),
        pytest.param(lambda connection: connection.mark_stalled(), id="stalled"),
    ),
)
async def test_resident_stream_close_with_dead_backend_waits_for_child(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    mark_backend: Callable[[FakeResidentConnection], None],
) -> None:
    from meridian.lib.streaming import resident_drain as resident_drain_module

    determinism = AsyncDeterminism(start=100.0)
    monkeypatch.setattr(resident_drain_module.time, "monotonic", determinism.clock.monotonic)
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.OPENCODE, None)
    start_row(tmp_path, "p2", HarnessId.CODEX, str(spawn_id))
    connection = FakeResidentConnection(HarnessId.OPENCODE)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)

    connection.emit(resident_event(HarnessId.OPENCODE, "session.idle", {}))
    completion = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await wait_until(
            lambda: connection.fake_resident_backend.awaiting_done_values == [True],
            description="resident awaiting-done state",
        )
        await assert_still_pending(completion)
        mark_backend(connection)
        connection.close_stream()

        await assert_still_pending(completion)
        spawn_store.finalize_spawn(tmp_path, SpawnId("p2"), "succeeded", 0, origin="runner")
        outcome = await completion
        assert outcome is not None
        assert outcome.status == "succeeded"
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_codex_resident_deadline_waits_then_reaps_live_child(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    start_row(tmp_path, "p2", HarnessId.CODEX, str(spawn_id))
    from meridian.lib.bootstrap import services as bootstrap_services
    from meridian.lib.state.spawn_tree import active_descendants
    from meridian.lib.streaming import resident_drain as resident_drain_module

    determinism = AsyncDeterminism(start=0.0)
    determinism.install(monkeypatch, monotonic_modules=(resident_drain_module,))
    determinism.install_on_running_loop(monkeypatch)

    reaped_spawn_ids: list[str] = []

    class _FakeService:
        async def cancel_descendants(self, root_id: SpawnId) -> set[str]:
            reaped_ids: set[str] = set()
            for descendant in active_descendants(tmp_path, root_id):
                reaped_ids.add(descendant.id)
                reaped_spawn_ids.append(descendant.id)
                spawn_store.finalize_spawn(
                    tmp_path,
                    descendant.id,
                    "cancelled",
                    130,
                    origin="cancel",
                    error="cancelled",
                )
            return reaped_ids

    monkeypatch.setattr(
        bootstrap_services,
        "build_spawn_application_service_from_roots",
        lambda _project_root, _runtime_root: _FakeService(),
    )
    connection = FakeResidentConnection(HarnessId.CODEX)
    manager = await start_manager(
        tmp_path,
        connection,
        spawn_id=spawn_id,
        resident_deadline_seconds=0.08,
        resident_poll_seconds=0.01,
    )

    connection.emit(resident_event(HarnessId.CODEX, "turn/completed", {}))
    completion_task = asyncio.create_task(manager.wait_for_completion(spawn_id))

    try:
        await determinism.sleep(0.03)
        assert not completion_task.done()

        await determinism.sleep(0.08)
        outcome = await completion_task
        assert outcome is not None
        assert outcome.status == "timed_out"
        assert outcome.error == "resident_deadline_expired"
        await wait_until(
            lambda: reaped_spawn_ids == ["p2"],
            description="resident descendant cleanup",
        )
        assert reaped_spawn_ids == ["p2"]
        child = spawn_store.get_spawn(tmp_path, SpawnId("p2"))
        assert child is not None
        assert child.status == "cancelled"
    finally:
        await manager.stop_spawn(spawn_id)


@pytest.mark.asyncio
async def test_codex_resident_finalization_preserves_artifact_report(tmp_path: Path) -> None:
    spawn_id = SpawnId("p1")
    child_id = SpawnId("p2")
    start_row(tmp_path, str(spawn_id), HarnessId.CODEX, None)
    start_row(tmp_path, str(child_id), HarnessId.OPENCODE, str(spawn_id))
    connection = FakeResidentConnection(HarnessId.CODEX)
    manager = await start_manager(tmp_path, connection, spawn_id=spawn_id)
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
        with pytest.raises(asyncio.TimeoutError):
            await asyncio.wait_for(
                asyncio.shield(manager.wait_for_completion(spawn_id)),
                timeout=0.05,
            )
        await next_turn_boundary(subscriber)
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
        outcome = await manager.wait_for_completion(spawn_id)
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


class _SignalingConnection(FakeResidentConnection):
    @property
    def completion_signals_available(self) -> bool:
        return True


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
    harness_id: HarnessId,
    event_type: str,
) -> None:
    spawn_id = SpawnId("p1")
    start_row(tmp_path, str(spawn_id), harness_id, None)
    connection = _SignalingConnection(harness_id)
    manager = await start_manager(
        tmp_path, connection, spawn_id=spawn_id, resident_poll_seconds=5.0
    )

    connection.emit(resident_event(harness_id, event_type, {}))

    try:
        await wait_until(lambda: len(connection.fake_resident_backend.injected_messages) == 1)
        journal = launch_paths(tmp_path, spawn_id).control_actions
        rows = [json.loads(line) for line in journal.read_text(encoding="utf-8").splitlines()]
        assert {row["source"] for row in rows} == {"completion_nudge"}
        assert {row["action"] for row in rows} == {"inject"}
    finally:
        await manager.stop_spawn(spawn_id)
