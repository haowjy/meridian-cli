# qa-validated: reaper-escape-fix-test-cleanup
from __future__ import annotations

import json
import threading
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.core.types import SpawnId
from meridian.lib.platform.process_scope.base import CleanupResult, ProcessScopeSnapshot
from meridian.lib.spawn.cleanup import reclaim_session_owned_scopes_for_chat
from meridian.lib.spawn.reaper import reconcile_active_spawn
from meridian.lib.state import process_scope_projection, spawn_store
from meridian.lib.state.process_scope_projection import (
    is_scope_released,
    mark_scope_released,
    record_scope,
)
from tests.support.launch_paths import launch_paths
from tests.support.spawn_scopes import (
    active_spawn_id,
    cleaned_scope,
    scope_snapshot,
    spawn_scope_runtime,
    stored_spawn,
)

if TYPE_CHECKING:
    import pytest


def _create_primary_spawn(tmp_path: Path) -> tuple[Path, str]:
    runtime_root = spawn_scope_runtime(tmp_path)
    return runtime_root, active_spawn_id(runtime_root, kind="primary")


def test_concurrent_scope_releases_preserve_every_marker(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Concurrent sidecar RMWs must serialize through one stable mutation seam."""
    runtime_root, spawn_id = _create_primary_spawn(tmp_path)
    scope_a = scope_snapshot(
        "a",
        owner_policy="spawn_owned",
        owner_id=spawn_id,
        root_pid=301,
    )
    scope_b = scope_snapshot(
        "b",
        owner_policy="spawn_owned",
        owner_id=spawn_id,
        root_pid=302,
    )
    record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), scope_a)
    record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), scope_b)

    original_lock_file = process_scope_projection.lock_file
    writers_ready = threading.Barrier(2)
    launch = launch_paths(runtime_root, spawn_id)

    def align_writers(path: Path, **kwargs):
        # Align before the spawn lock, not at the locked read. With the lock
        # working, a second writer cannot enter the read while the first holds it.
        if path == process_scope_projection.spawn_lock_path(runtime_root / "spawns", spawn_id):
            writers_ready.wait(timeout=30)
        return original_lock_file(path, **kwargs)

    monkeypatch.setattr(process_scope_projection, "lock_file", align_writers)
    threads = [
        threading.Thread(
            target=mark_scope_released,
            args=(launch, scope.release_id),
        )
        for scope in (scope_a, scope_b)
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
        assert not thread.is_alive()

    payload = json.loads(
        launch_paths(runtime_root, spawn_id).process_scopes.read_text(encoding="utf-8")
    )
    assert set(payload["released"]) == {scope_a.release_id, scope_b.release_id}


def test_reclaim_session_owned_scopes_for_chat_reclaims_all_matching_spawns(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Session-exit reclaim should fan out across every spawn in the chat."""
    runtime_root, spawn_one = _create_primary_spawn(tmp_path)
    active_spawn_id(runtime_root, spawn_id="p2", kind="primary", worker_pid=333, runner_pid=222)

    scope_records = (
        (
            spawn_one,
            scope_snapshot(
                "backend",
                owner_policy="session_owned",
                owner_id="session-a",
                root_pid=301,
            ),
        ),
        (
            spawn_one,
            scope_snapshot(
                "spawn-owned",
                owner_policy="spawn_owned",
                owner_id=spawn_one,
                root_pid=302,
            ),
        ),
        (
            "p2",
            scope_snapshot(
                "tui",
                owner_policy="session_owned",
                owner_id="session-b",
                root_pid=401,
            ),
        ),
        (
            "p2",
            scope_snapshot(
                "already-released",
                owner_policy="session_owned",
                owner_id="session-c",
                root_pid=402,
            ),
        ),
    )
    for spawn_id, scope in scope_records:
        record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), scope)

    already_released_scope = scope_records[3][1]
    mark_scope_released(
        launch_paths(runtime_root, SpawnId("p2")), already_released_scope.release_id
    )

    terminated_scope_ids: list[str] = []

    def _fake_terminate_scope_sync(
        scope: ProcessScopeSnapshot,
        *,
        grace_seconds: float,
        reason: str,
    ) -> CleanupResult:
        terminated_scope_ids.append(scope.scope_id)
        return cleaned_scope(scope, reason=reason, grace_seconds=grace_seconds)

    monkeypatch.setattr(
        "meridian.lib.spawn.cleanup.terminate_scope_sync",
        _fake_terminate_scope_sync,
    )

    results = reclaim_session_owned_scopes_for_chat(runtime_root, "c1", grace_seconds=2.0)

    assert terminated_scope_ids == ["backend", "tui"]
    assert [result.scope_id for result in results] == ["backend", "tui"]
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId(spawn_one)), scope_records[0][1].release_id
        )
        is True
    )
    assert (
        is_scope_released(launch_paths(runtime_root, SpawnId("p2")), scope_records[2][1].release_id)
        is True
    )
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId("p2")), already_released_scope.release_id
        )
        is True
    )


def test_duplicate_scope_labels_are_released_by_concrete_identity(tmp_path: Path) -> None:
    runtime_root, spawn_id = _create_primary_spawn(tmp_path)
    first = scope_snapshot(
        "backend",
        owner_policy="spawn_owned",
        owner_id=spawn_id,
        root_pid=501,
    )
    second = scope_snapshot(
        "backend",
        owner_policy="spawn_owned",
        owner_id=spawn_id,
        root_pid=502,
    )

    record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), first)
    record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), second)
    mark_scope_released(launch_paths(runtime_root, SpawnId(spawn_id)), first.release_id)

    assert first.scope_id == second.scope_id
    assert first.release_id != second.release_id
    assert (
        is_scope_released(launch_paths(runtime_root, SpawnId(spawn_id)), first.release_id) is True
    )
    assert (
        is_scope_released(launch_paths(runtime_root, SpawnId(spawn_id)), second.release_id) is False
    )


def test_reaper_preserve_then_reclaim_reuses_same_scope_records(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    runtime_root, spawn_id = _create_primary_spawn(tmp_path)
    (runtime_root / "spawns" / spawn_id / "launch.lock").touch()
    # A reused PID proves the recorded runner (birth 1.0) is gone.
    spawn_store.update_spawn(runtime_root, spawn_id, runner_created_at_epoch=1.0)
    session_id = "session-1"
    scope_records = (
        scope_snapshot(
            "launcher",
            owner_policy="spawn_owned",
            owner_id=spawn_id,
            root_pid=300,
        ),
        scope_snapshot(
            "backend",
            owner_policy="session_owned",
            owner_id=session_id,
            root_pid=301,
        ),
        scope_snapshot(
            "tui",
            owner_policy="session_owned",
            owner_id=session_id,
            root_pid=302,
        ),
    )
    for scope in scope_records:
        record_scope(launch_paths(runtime_root, SpawnId(spawn_id)), scope)

    monkeypatch.setattr(
        "meridian.lib.state.liveness.is_process_alive",
        lambda *_args, **_kwargs: False,
    )
    alive_proc = type("AliveProc", (), {"create_time": lambda self: 100.0})()
    monkeypatch.setattr(
        "psutil.Process",
        lambda _pid: alive_proc,
    )

    terminated_scope_ids: list[str] = []

    def _fake_terminate_scope_sync(
        scope: ProcessScopeSnapshot,
        *,
        grace_seconds: float,
        reason: str,
    ) -> CleanupResult:
        terminated_scope_ids.append(scope.scope_id)
        return cleaned_scope(scope, reason=reason, grace_seconds=grace_seconds)

    # The reaper terminates the claimed launcher; reclaim terminates the session scopes.
    monkeypatch.setattr(
        "meridian.lib.spawn.reaper.terminate_scope_sync",
        _fake_terminate_scope_sync,
    )
    monkeypatch.setattr(
        "meridian.lib.spawn.cleanup.terminate_scope_sync",
        _fake_terminate_scope_sync,
    )

    reconciled = reconcile_active_spawn(
        tmp_path, runtime_root, stored_spawn(runtime_root, spawn_id)
    )

    assert terminated_scope_ids == ["launcher"]
    assert reconciled.status == "failed"
    assert reconciled.terminal is not None
    assert reconciled.terminal.error == "crashed"
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId(spawn_id)), scope_records[0].release_id
        )
        is True
    )
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId(spawn_id)), scope_records[1].release_id
        )
        is False
    )
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId(spawn_id)), scope_records[2].release_id
        )
        is False
    )

    terminated_scope_ids.clear()
    results = reclaim_session_owned_scopes_for_chat(runtime_root, "c1", grace_seconds=2.0)

    assert terminated_scope_ids == ["backend", "tui"]
    assert [result.scope_id for result in results] == ["backend", "tui"]
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId(spawn_id)), scope_records[1].release_id
        )
        is True
    )
    assert (
        is_scope_released(
            launch_paths(runtime_root, SpawnId(spawn_id)), scope_records[2].release_id
        )
        is True
    )
