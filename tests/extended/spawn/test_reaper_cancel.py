# pyright: reportUnknownArgumentType=false, reportUnknownLambdaType=false, reportUnknownParameterType=false, reportMissingParameterType=false
# qa-validated: test-suite-redesign

"""Public cancel flows for managed-primary and descendant spawns."""

from __future__ import annotations

import json
import subprocess
import time
from contextlib import suppress
from pathlib import Path

import psutil
import pytest

import meridian.lib.ops.spawn.control as spawn_control
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.types import SpawnId
from meridian.lib.ops.spawn.models import SpawnCancelAllInput, SpawnCancelInput
from meridian.lib.platform.process_scope.base import ProcessScopeSnapshot
from meridian.lib.spawn.lifecycle import SpawnLifecycleService
from meridian.lib.spawn.outcome import ExecutionTerminalFacts
from meridian.lib.spawn.service import SpawnApplicationService
from meridian.lib.state import spawn_store, spawn_tree
from meridian.lib.state.launch_lock import LaunchSlot, acquire
from meridian.lib.state.process_scope_projection import record_scope
from meridian.lib.state.spawn_status import read_cancel_intent
from tests.integration.state.conftest import (
    _OLD_STARTED_AT,
    _create_spawn,
    _get_spawn,
    _write_primary_meta,
    fake_managed_primary_birth_liveness,
    recording_managed_primary_terminations,
)
from tests.support import legacy_rows
from tests.support.launch_paths import launch_paths


def _patch_spawn_cancel_runtime_resolution(
    monkeypatch: pytest.MonkeyPatch,
    *,
    runtime_root: Path,
) -> None:
    monkeypatch.setattr(
        "meridian.lib.ops.spawn.control.resolve_runtime_root_and_config",
        lambda _project_root: (runtime_root, object()),
    )
    monkeypatch.setattr(
        "meridian.lib.ops.spawn.control.resolve_runtime_root",
        lambda _project_root: runtime_root,
    )


def _start_descendant(
    runtime_root: Path,
    spawn_id: str,
    *,
    parent_id: str | None = None,
    launch_mode: str = "foreground",
) -> None:
    with LaunchSlot() as launch:
        spawn_store.start_spawn(
            runtime_root,
            spawn_id=spawn_id,
            chat_id=spawn_id,
            parent_id=parent_id,
            model="gpt-5.4",
            agent="coder",
            harness="codex",
            prompt=f"prompt {spawn_id}",
            status="running",
            launch_mode=launch_mode,
            launch_lock=launch,
        )


def _spawn_service(runtime_root: Path) -> SpawnApplicationService:
    return SpawnApplicationService(
        runtime_root,
        SpawnLifecycleService(runtime_root),
    )


def _write_session_lease(
    runtime_root: Path,
    *,
    chat_id: str = "c1",
    owner_pid: int = 8101,
    owner_birth: float = 8101.0,
) -> None:
    sessions_dir = runtime_root / "sessions"
    sessions_dir.mkdir(parents=True, exist_ok=True)
    (sessions_dir / f"{chat_id}.lease.json").write_text(
        json.dumps(
            {
                "chat_id": chat_id,
                "owner_pid": owner_pid,
                "owner_created_at_epoch": owner_birth,
                "session_instance_id": "session-instance-1",
            }
        ),
        encoding="utf-8",
    )


@pytest.mark.asyncio
async def test_cancel_descendants_rescans_for_newly_appearing_descendant(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root = tmp_path / ".meridian"
    _start_descendant(runtime_root, "p1")
    _start_descendant(runtime_root, "p2", parent_id="p1")
    service = _spawn_service(runtime_root)
    original_active_descendants = spawn_tree.active_descendants
    scans = 0

    def active_descendants(runtime_root_arg: Path, root_id: SpawnId | str):
        nonlocal scans
        scans += 1
        if scans == 2:
            _start_descendant(runtime_root, "p3", parent_id="p2")
        return original_active_descendants(runtime_root_arg, root_id)

    monkeypatch.setattr("meridian.lib.spawn.service.active_descendants", active_descendants)

    reaped_ids = await service.cancel_descendants(SpawnId("p1"))

    child = spawn_store.get_spawn(runtime_root, "p2")
    grandchild = spawn_store.get_spawn(runtime_root, "p3")
    assert child is not None
    assert child.status == "cancelled"
    assert grandchild is not None
    assert grandchild.status == "cancelled"
    assert reaped_ids == {"p2", "p3"}


@pytest.mark.asyncio
async def test_cancel_descendants_reports_only_proven_terminal_descendants(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root = tmp_path / ".meridian"
    _start_descendant(runtime_root, "p1")
    _start_descendant(runtime_root, "p2", parent_id="p1")
    _start_descendant(runtime_root, "p3", parent_id="p1")
    monkeypatch.setattr("meridian.lib.spawn.service._CANCEL_GRACE_SECS", 0.01)
    monkeypatch.setattr("meridian.lib.spawn.service._CANCEL_KILL_SECS", 0.01)

    # p2's runner stays alive (its launch lock is held) and nothing can signal it.
    with acquire(runtime_root, "p2"):
        reaped_ids = await _spawn_service(runtime_root).cancel_descendants(SpawnId("p1"))

    nonterminal = spawn_store.get_spawn(runtime_root, "p2")
    terminal = spawn_store.get_spawn(runtime_root, "p3")
    assert nonterminal is not None
    assert nonterminal.status == "running"
    # A v4 row's request lives in its launch directory only; no field for older runners.
    assert nonterminal.cancel_intent is None
    assert read_cancel_intent(launch_paths(runtime_root, "p2"), nonterminal) is not None
    assert terminal is not None
    assert terminal.status == "cancelled"
    assert reaped_ids == {"p3"}


@pytest.mark.asyncio
async def test_cancel_descendants_sweeps_dead_child_scope(tmp_path: Path) -> None:
    runtime_root = tmp_path / ".meridian"
    _start_descendant(runtime_root, "p1")
    _start_descendant(runtime_root, "p2", parent_id="p1")
    sleeper = subprocess.Popen(["sleep", "30"])
    try:
        record_scope(
            launch_paths(runtime_root, SpawnId("p2")),
            ProcessScopeSnapshot(
                scope_id="harness",
                owner_policy="spawn_owned",
                owner_id="p2",
                role="harness_backend",
                containment="pid_tree_fallback",
                root_pid=sleeper.pid,
                root_created_at_epoch=psutil.Process(sleeper.pid).create_time(),
                pgid=None,
                job_name=None,
                degraded_reason=None,
            ),
        )

        reaped_ids = await _spawn_service(runtime_root).cancel_descendants(SpawnId("p1"))

        assert reaped_ids == {"p2"}
        sleeper.wait(timeout=5)
        assert sleeper.poll() is not None
        stored = spawn_store.get_spawn(runtime_root, "p2")
        assert stored is not None
        assert stored.status == "cancelled"
    finally:
        if sleeper.poll() is None:
            with suppress(ProcessLookupError):
                sleeper.kill()
        sleeper.wait(timeout=5)


def test_spawn_cancel_refuses_live_managed_primary_without_force(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id = _create_spawn(
        tmp_path,
        kind="primary",
        started_at=_OLD_STARTED_AT,
    )
    _write_session_lease(runtime_root)
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=runtime_root)
    monkeypatch.setattr(
        "meridian.lib.state.session_store.is_process_alive_with_birth",
        lambda pid, birth: pid == 8101 and birth == 8101.0,
    )

    output = spawn_control.spawn_cancel_sync(
        SpawnCancelInput(
            spawn_id=spawn_id,
            project_root=tmp_path.as_posix(),
        )
    )

    assert output.status == "failed"
    assert output.exit_code == 1
    assert output.error is not None
    assert "live managed primary" in output.error
    assert "agent: tester" in output.error
    assert "chat: c1" in output.error
    assert "uptime:" in output.error
    assert f"meridian spawn cancel {spawn_id} --force" in output.error
    assert _get_spawn(runtime_root, spawn_id).cancel_intent is None


@pytest.mark.parametrize("lease_content", [None, "{corrupt"], ids=["missing", "corrupt"])
def test_spawn_cancel_refuses_process_verified_live_primary_without_readable_lease(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    lease_content: str | None,
) -> None:
    runtime_root, spawn_id = _create_spawn(
        tmp_path,
        kind="primary",
        started_at=_OLD_STARTED_AT,
    )
    _write_primary_meta(
        runtime_root,
        spawn_id,
        launcher_pid=8201,
        launcher_birth_epoch=8201.0,
        backend_pid=None,
        tui_pid=None,
        activity="idle",
    )
    if lease_content is not None:
        lease_path = runtime_root / "sessions" / "c1.lease.json"
        lease_path.parent.mkdir(parents=True, exist_ok=True)
        lease_path.write_text(lease_content, encoding="utf-8")
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=runtime_root)
    monkeypatch.setattr(
        "meridian.lib.spawn.service.is_process_alive_with_birth",
        lambda pid, birth: pid == 8201 and birth == 8201.0,
    )

    output = spawn_control.spawn_cancel_sync(
        SpawnCancelInput(
            spawn_id=spawn_id,
            project_root=tmp_path.as_posix(),
        )
    )

    assert output.status == "failed"
    assert output.exit_code == 1
    assert output.error is not None
    assert "live managed primary" in output.error
    assert _get_spawn(runtime_root, spawn_id).cancel_intent is None


@pytest.mark.parametrize(
    ("force", "lease_owner_alive"),
    [(True, True), (False, False)],
    ids=["force-live-primary", "dead-primary-without-force"],
)
def test_spawn_cancel_allows_forced_or_dead_managed_primary(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    force: bool,
    lease_owner_alive: bool,
) -> None:
    runtime_root, spawn_id = _create_spawn(
        tmp_path,
        kind="primary",
        status="queued",
        runner_pid=None,
        started_at=_OLD_STARTED_AT,
    )
    _write_session_lease(runtime_root)
    _write_primary_meta(
        runtime_root,
        spawn_id,
        launcher_pid=None,
        backend_pid=None,
        tui_pid=None,
        activity="idle",
    )
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=runtime_root)
    monkeypatch.setattr(
        "meridian.lib.state.session_store.is_process_alive_with_birth",
        lambda pid, birth: pid == 8101 and birth == 8101.0 and lease_owner_alive,
    )
    monkeypatch.setattr("meridian.lib.spawn.service._CANCEL_GRACE_SECS", 0.01)
    monkeypatch.setattr("meridian.lib.spawn.service._CANCEL_KILL_SECS", 0.01)

    output = spawn_control.spawn_cancel_sync(
        SpawnCancelInput(
            spawn_id=spawn_id,
            project_root=tmp_path.as_posix(),
            force=force,
        )
    )

    assert output.status == "cancelled"
    assert output.exit_code == 143
    latest = _get_spawn(runtime_root, spawn_id)
    assert latest.status == "cancelled"
    assert latest.cancel_intent is None  # a v4 row's request lives in its launch directory


def test_spawn_cancel_returns_promptly_when_managed_primary_is_already_dead(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id = _create_spawn(
        tmp_path,
        kind="primary",
        runner_pid=None,
        started_at=_OLD_STARTED_AT,
    )
    _write_session_lease(runtime_root)
    _write_primary_meta(
        runtime_root,
        spawn_id,
        launcher_pid=None,
        backend_pid=None,
        tui_pid=None,
        activity="idle",
    )
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=runtime_root)
    monkeypatch.setattr(
        "meridian.lib.state.session_store.is_process_alive_with_birth",
        lambda _pid, _birth: False,
    )

    started = time.monotonic()
    output = spawn_control.spawn_cancel_sync(
        SpawnCancelInput(
            spawn_id=spawn_id,
            project_root=tmp_path.as_posix(),
        )
    )
    elapsed = time.monotonic() - started

    assert output.status == "cancelled"
    assert elapsed < 0.5


def test_spawn_cancel_managed_primary_without_runner_converges_to_terminal(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id = _create_spawn(
        tmp_path,
        status="queued",
        runner_pid=None,
        started_at=_OLD_STARTED_AT,
    )
    _write_primary_meta(
        runtime_root,
        spawn_id,
        launcher_pid=7201,
        backend_pid=7202,
        tui_pid=7203,
        activity="idle",
    )
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=runtime_root)
    fake_managed_primary_birth_liveness(monkeypatch, set())
    monkeypatch.setattr("meridian.lib.spawn.service._CANCEL_GRACE_SECS", 0.01)
    monkeypatch.setattr("meridian.lib.spawn.service._CANCEL_KILL_SECS", 0.01)
    terminated_pids = recording_managed_primary_terminations(monkeypatch)

    output = spawn_control.spawn_cancel_sync(
        SpawnCancelInput(
            spawn_id=spawn_id,
            project_root=tmp_path.as_posix(),
        )
    )

    assert output.status == "cancelled"
    assert output.exit_code == 143
    assert terminated_pids == []
    latest = _get_spawn(runtime_root, spawn_id)
    assert latest.status == "cancelled"
    assert latest.terminal is not None
    assert latest.terminal.error == "cancelled"
    assert latest.terminal.origin == "cancel"


@pytest.mark.asyncio
async def test_complete_execution_cancel_intent_does_not_override_abnormal_exit(
    tmp_path: Path,
) -> None:
    """p6491: a cancel-led permission hang with prose is cancelled, not succeeded."""

    runtime_root, spawn_id = _create_spawn(tmp_path, started_at=_OLD_STARTED_AT)
    legacy_rows.record_cancel_intent(runtime_root, spawn_id)
    service = _spawn_service(runtime_root)

    outcome = await service.complete_execution(
        SpawnId(spawn_id),
        ExecutionTerminalFacts(
            exit_code=143,
            failure_reason="terminated",
            cancellation_observed=True,
            durable_report_completion=True,
        ),
        origin="runner",
    )

    assert (outcome.resolved.status, outcome.resolved.exit_code) == ("cancelled", 143)
    record = _get_spawn(runtime_root, spawn_id)
    assert record.status == "cancelled"
    assert record.terminal is not None
    assert record.terminal.exit_code == 143


@pytest.mark.parametrize(
    ("caller_id", "cancelled"),
    [("p3", True), ("p1", True), ("p4", False), (None, True)],
    ids=["self", "descendant", "sibling", "terminal"],
)
def test_spawn_cancel_ownership(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caller_id: str | None,
    cancelled: bool,
) -> None:
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=tmp_path)
    _start_descendant(tmp_path, "p1")
    _start_descendant(tmp_path, "p2", parent_id="p1")
    _start_descendant(tmp_path, "p3", parent_id="p2")
    _start_descendant(tmp_path, "p4", parent_id="p2")
    ctx = RuntimeContext(
        spawn_id=SpawnId(caller_id) if caller_id else None,
        chat_id="c1" if caller_id else "",
        runtime_root=tmp_path,
    )
    payload = SpawnCancelInput(spawn_id="p3", project_root=tmp_path.as_posix(), force=True)
    if cancelled:
        assert spawn_control.spawn_cancel_sync(payload, ctx=ctx).status == "cancelled"
    else:
        with pytest.raises(ValueError, match="meridian message p2"):
            spawn_control.spawn_cancel_sync(payload, ctx=ctx)
        assert _get_spawn(tmp_path, "p3").status == "running"
        assert read_cancel_intent(launch_paths(tmp_path, "p3"), _get_spawn(tmp_path, "p3")) is None


def test_spawn_cancel_all_cannot_expand_session_scope(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _patch_spawn_cancel_runtime_resolution(monkeypatch, runtime_root=tmp_path)
    _start_descendant(tmp_path, "p1")
    _start_descendant(tmp_path, "p2", parent_id="p1")
    _start_descendant(tmp_path, "p3", parent_id="p1")
    _start_descendant(tmp_path, "p4", parent_id="p2")
    ctx = RuntimeContext(spawn_id=SpawnId("p2"), chat_id="c1", runtime_root=tmp_path)
    whole_project = SpawnCancelAllInput(project_root=tmp_path.as_posix(), include_others=True)

    with pytest.raises(ValueError, match="only available from a terminal"):
        spawn_control.spawn_cancel_all_sync(whole_project, ctx=ctx)

    scoped = spawn_control.spawn_cancel_all_sync(
        SpawnCancelAllInput(project_root=tmp_path.as_posix()), ctx=ctx
    )
    assert [result.spawn_id for result in scoped.results] == ["p4"]
    assert scoped.cancelled_count == 1
    assert _get_spawn(tmp_path, "p2").status == "running"
    assert _get_spawn(tmp_path, "p3").status == "running"
    assert _get_spawn(tmp_path, "p1").status == "running"

    terminal = spawn_control.spawn_cancel_all_sync(whole_project, ctx=RuntimeContext())
    assert {result.spawn_id for result in terminal.results} == {"p1", "p2", "p3"}
    assert terminal.cancelled_count == 3
