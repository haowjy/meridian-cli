# qa-validated: reaper-escape-fix-test-cleanup
"""Integration coverage for persisted spawn-scope cleanup."""

from __future__ import annotations

from collections.abc import Callable
from pathlib import Path

import psutil as _psutil
import pytest

from meridian.lib.core.types import SpawnId
from meridian.lib.platform.process_scope.base import CleanupResult, ProcessScopeSnapshot
from meridian.lib.spawn.cleanup import (
    terminate_spawn_scopes,
)
from meridian.lib.state import spawn_store
from meridian.lib.state.process_scope_projection import (
    is_scope_released,
    mark_scope_released,
    record_scope,
)
from meridian.lib.state.spawn.model import SpawnRecord
from tests.support.launch_paths import launch_paths


def _persist_spawn(
    runtime_root: Path,
    *,
    spawn_id: str = "spawn-1",
    worker_pid: int | None = 321,
) -> SpawnRecord:
    spawn_store.start_spawn(
        runtime_root,
        spawn_id=spawn_id,
        chat_id="chat-1",
        model="gpt-5.4",
        agent="coder",
        harness="codex",
        kind="child",
        prompt="hello",
        worker_pid=worker_pid,
        runner_pid=111,
        started_at="2026-05-01T00:00:00Z",
        status="running",
    )
    record = spawn_store.get_spawn(runtime_root, spawn_id)
    assert record is not None
    return record


def _scope(
    scope_id: str,
    *,
    owner_policy: str = "spawn_owned",
    owner_id: str = "spawn-1",
    pid: int = 100,
    root_created_at_epoch: float = 10.0,
) -> ProcessScopeSnapshot:
    return ProcessScopeSnapshot(
        scope_id=scope_id,
        owner_policy=owner_policy,
        owner_id=owner_id,
        role="harness_backend",
        containment="pid_tree_fallback",
        root_pid=pid,
        root_created_at_epoch=root_created_at_epoch,
        pgid=None,
        job_name=None,
        degraded_reason=None,
    )


def _cleanup_result(
    scope_id: str,
    root_pid: int,
    reason: str,
    grace_seconds: float,
) -> CleanupResult:
    return CleanupResult(
        scope_id=scope_id,
        root_pid=root_pid,
        descendant_count=2,
        reason=reason,
        grace_seconds=grace_seconds,
        kill_escalated=False,
        degraded_fallback=False,
        skip_reason=None,
    )


@pytest.mark.parametrize(
    ("process_factory", "root_created_at_epoch", "expected_skip"),
    [
        (lambda: (_ for _ in ()).throw(_psutil.NoSuchProcess(pid=12345)), 10.0, False),
        (
            lambda: type("ReusedProc", (), {"create_time": lambda self: 99_999.0})(),
            1_000_000.0,
            False,
        ),
        (
            lambda: type("LiveProc", (), {"create_time": lambda self: 1_000_000.1})(),
            1_000_000.0,
            True,
        ),
    ],
    ids=["dead", "birth-mismatch", "birth-match"],
)
def test_session_lease_cleanup_uses_birth_checked_os_liveness(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    process_factory: Callable[[], object],
    root_created_at_epoch: float,
    expected_skip: bool,
) -> None:
    """Only a live, birth-matched session lease survives persisted cleanup."""
    from meridian.lib.spawn import cleanup as process_cleanup

    record = _persist_spawn(tmp_path)
    scope = _scope(
        "backend",
        owner_policy="session_owned",
        owner_id="session-abc",
        pid=12345,
        root_created_at_epoch=root_created_at_epoch,
    )
    record_scope(launch_paths(tmp_path, SpawnId(record.id)), scope)
    monkeypatch.setattr(_psutil, "Process", lambda _pid: process_factory())
    terminated: list[str] = []

    def _terminate_scope_sync(
        candidate: ProcessScopeSnapshot,
        *,
        grace_seconds: float,
        reason: str,
    ) -> CleanupResult:
        terminated.append(candidate.release_id)
        return _cleanup_result(candidate.scope_id, candidate.root_pid, reason, grace_seconds)

    monkeypatch.setattr(process_cleanup, "terminate_scope_sync", _terminate_scope_sync)

    [result] = terminate_spawn_scopes(tmp_path, record, reason="reaper")

    assert (result.skip_reason == "active_session_lease") is expected_skip
    assert terminated == ([] if expected_skip else [scope.release_id])
    assert is_scope_released(launch_paths(tmp_path, SpawnId(record.id)), scope.release_id) is (
        not expected_skip
    )


def test_spawn_cleanup_does_not_signal_an_already_released_scope(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    from meridian.lib.spawn import cleanup as process_cleanup

    record = _persist_spawn(tmp_path)
    released = _scope("released")
    launch = launch_paths(tmp_path, SpawnId(record.id))
    record_scope(launch, released)
    mark_scope_released(launch, released.release_id)

    def unexpected_signal(*args: object, **kwargs: object) -> CleanupResult:
        pytest.fail("cleanup attempted to signal a released scope")

    monkeypatch.setattr(process_cleanup, "terminate_scope_sync", unexpected_signal)
    [result] = terminate_spawn_scopes(tmp_path, record, reason="reaper")
    assert result.skip_reason == "already_released"
