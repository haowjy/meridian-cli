# pyright: reportUnknownArgumentType=false, reportUnknownLambdaType=false, reportUnknownParameterType=false, reportMissingParameterType=false
# qa-validated: test-suite-redesign
"""Reaper claims and publication across the launch lock and public read surfaces."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from meridian.lib.core.types import SpawnId
from meridian.lib.platform.process_scope.base import CleanupResult, ProcessScopeSnapshot
from meridian.lib.spawn.lifecycle import SpawnLifecycleService
from meridian.lib.spawn.reaper import reconcile_active_spawn
from meridian.lib.spawn.service import SpawnApplicationService
from meridian.lib.state import spawn_store
from meridian.lib.state.process_scope_projection import record_scope
from tests.integration.state.conftest import (
    _OLD_STARTED_AT,
    _create_spawn,
    _get_spawn,
    _reconcile,
    recording_scope_cleanup,
)
from tests.support.launch_paths import launch_paths
from tests.support.spawn_scopes import (
    active_spawn_id,
    cleaned_scope,
    scope_snapshot,
    spawn_scope_runtime,
    stored_spawn,
)


def _spawn_with_scope(tmp_path: Path) -> tuple[Path, str, ProcessScopeSnapshot]:
    runtime_root = spawn_scope_runtime(tmp_path)
    spawn_id = active_spawn_id(runtime_root, harness="claude", model="test")
    (runtime_root / "spawns" / spawn_id / "launch.lock").touch()
    scope = scope_snapshot("worker", owner_id=spawn_id, role="tool_worker", root_pid=222)
    record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), scope)
    return runtime_root, spawn_id, scope


def test_runner_finalize_between_reaper_snapshot_and_cleanup_preserves_scope(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id, _scope = _spawn_with_scope(tmp_path)
    kill_calls: list[str] = []
    from meridian.lib.state.reaper_cleanup_claim import claim_active_spawn_scopes

    def runner_wins_then_claim(_runtime_root: Path, record, _managed=None, **_kwargs) -> None:
        spawn_store.finalize_spawn(
            runtime_root,
            spawn_id,
            "succeeded",
            0,
            origin="runner",
        )
        claim_active_spawn_scopes(_runtime_root, SpawnId(record.id))

    monkeypatch.setattr(
        "meridian.lib.spawn.reaper._claim_reaper_cleanup",
        runner_wins_then_claim,
    )
    monkeypatch.setattr(
        "meridian.lib.spawn.reaper.terminate_scope_sync",
        lambda *_args, **_kwargs: kill_calls.append("worker"),
    )

    reconciled = reconcile_active_spawn(
        tmp_path, runtime_root, stored_spawn(runtime_root, spawn_id)
    )

    assert reconciled.status == "succeeded"
    assert reconciled.terminal is not None
    assert reconciled.terminal.origin == "runner"
    assert kill_calls == []


def test_double_reconcile_does_not_double_kill_claimed_scope(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id, scope = _spawn_with_scope(tmp_path)
    terminated: list[str] = []

    def terminate(claimed: ProcessScopeSnapshot, **_kwargs) -> CleanupResult:
        terminated.append(claimed.release_id)
        return cleaned_scope(claimed, reason="reaper", grace_seconds=5.0)

    monkeypatch.setattr("meridian.lib.spawn.reaper.terminate_scope_sync", terminate)
    stale = stored_spawn(runtime_root, spawn_id)

    with ThreadPoolExecutor(max_workers=2) as executor:
        first_future = executor.submit(reconcile_active_spawn, tmp_path, runtime_root, stale)
        second_future = executor.submit(reconcile_active_spawn, tmp_path, runtime_root, stale)
        first = first_future.result()
        second = second_future.result()

    # The caller that loses the non-blocking launch claim may return its stale
    # running input; persisted state and the one cleanup action are authoritative.
    assert "failed" in {first.status, second.status}
    assert stored_spawn(runtime_root, spawn_id).status == "failed"
    assert terminated == [scope.release_id]
    claim_path = runtime_root / "spawns" / spawn_id / "reaper_cleanup_claim.json"
    assert not claim_path.exists()


@pytest.mark.asyncio
async def test_cancel_dead_runner_with_report_keeps_the_completion(tmp_path: Path) -> None:
    runtime_root = tmp_path / "runtime"
    spawn_id = active_spawn_id(
        runtime_root, harness="claude", model="test", runner_pid=None, worker_pid=None
    )
    (runtime_root / "spawns" / spawn_id / "launch.lock").touch()
    launch_paths(runtime_root, spawn_id).report.write_text(
        "# Finished\n\nCompleted before the runner crashed.\n",
        encoding="utf-8",
    )
    service = SpawnApplicationService(
        runtime_root,
        SpawnLifecycleService(runtime_root),
    )

    outcome = await service.cancel(SpawnId(spawn_id))

    assert outcome.status == "succeeded"
    persisted = spawn_store.get_spawn(runtime_root, spawn_id)
    assert persisted is not None
    assert persisted.status == "succeeded"
    assert persisted.terminal is not None
    assert persisted.terminal.exit_code == 0
    assert persisted.terminal.error is None


def test_read_projection_does_not_reap_recorded_scope_but_explicit_reconcile_does(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id = _create_spawn(
        tmp_path,
        kind="child",
        harness="opencode",
        runner_pid=9301,
        started_at=_OLD_STARTED_AT,
    )
    (runtime_root / "spawns" / spawn_id / "launch.lock").touch()
    backend_scope = scope_snapshot("backend", owner_id=spawn_id, root_pid=9402)
    record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), backend_scope)
    record = _get_spawn(runtime_root, spawn_id)
    monkeypatch.setenv("_MERIDIAN_DEPTH", "1")
    monkeypatch.setenv("_MERIDIAN_RUNTIME_DIR", str(runtime_root))
    terminated_scopes = recording_scope_cleanup(
        monkeypatch,
        "meridian.lib.spawn.reaper.terminate_scope_sync",
    )

    from meridian.lib.ops.spawn.models import SpawnListInput, SpawnStatsInput, SpawnWaitInput
    from meridian.lib.ops.spawn.read import spawn_list_sync, spawn_stats_sync
    from meridian.lib.ops.spawn.wait import spawn_wait_sync

    listed = spawn_list_sync(SpawnListInput(project_root=str(tmp_path), statuses=()))
    assert [(row.spawn_id, row.status) for row in listed.spawns] == [(spawn_id, "failed")]
    stats = spawn_stats_sync(SpawnStatsInput(project_root=str(tmp_path)))
    assert stats.failed == 1
    waited = spawn_wait_sync(SpawnWaitInput(project_root=str(tmp_path), spawn_ids=(spawn_id,)))
    assert [(row.spawn_id, row.status, row.failure_reason) for row in waited.spawns] == [
        (spawn_id, "failed", "crashed")
    ]
    assert _get_spawn(runtime_root, spawn_id).status == "running"
    assert terminated_scopes == []

    monkeypatch.delenv("_MERIDIAN_DEPTH", raising=False)
    reconciled = _reconcile(tmp_path, runtime_root, record)

    assert reconciled.status == "failed"
    assert reconciled.terminal is not None
    assert reconciled.terminal.error == "crashed"
    assert terminated_scopes == ["backend:9402:reaper"]
