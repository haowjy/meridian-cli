"""Fresh spawn rows and process-scope records for cleanup tests."""

from pathlib import Path

from meridian.lib.platform.process_scope.base import CleanupResult, ProcessScopeSnapshot
from meridian.lib.state import spawn_store
from meridian.lib.state.paths import resolve_project_runtime_root_for_write
from meridian.lib.state.spawn.model import SpawnRecord


def spawn_scope_runtime(project_root: Path) -> Path:
    root = resolve_project_runtime_root_for_write(project_root)
    root.mkdir(parents=True, exist_ok=True)
    return root


def active_spawn_id(
    runtime_root: Path,
    *,
    spawn_id: str = "p1",
    kind: str = "child",
    harness: str = "codex",
    model: str = "gpt-5.4",
    agent: str = "tester",
    chat_id: str = "c1",
    prompt: str = "hello",
    runner_pid: int | None = 111,
    worker_pid: int | None = 222,
    started_at: str = "2000-01-01T00:00:00Z",
) -> str:
    return str(
        spawn_store.start_spawn(
            runtime_root,
            spawn_id=spawn_id,
            chat_id=chat_id,
            model=model,
            agent=agent,
            harness=harness,
            kind=kind,
            prompt=prompt,
            worker_pid=worker_pid,
            runner_pid=runner_pid,
            started_at=started_at,
            status="running",
        ).spawn_id
    )


def stored_spawn(runtime_root: Path, spawn_id: str) -> SpawnRecord:
    row = spawn_store.get_spawn(runtime_root, spawn_id)
    assert row is not None
    return row


def scope_snapshot(
    scope_id: str,
    *,
    owner_id: str,
    root_pid: int,
    owner_policy: str = "spawn_owned",
    role: str = "harness_backend",
    root_created_at_epoch: float = 100.0,
) -> ProcessScopeSnapshot:
    return ProcessScopeSnapshot(
        scope_id=scope_id,
        owner_policy=owner_policy,
        owner_id=owner_id,
        role=role,
        containment="pid_tree_fallback",
        root_pid=root_pid,
        root_created_at_epoch=root_created_at_epoch,
        pgid=None,
        job_name=None,
        degraded_reason=None,
    )


def cleaned_scope(
    scope: ProcessScopeSnapshot,
    *,
    reason: str,
    grace_seconds: float,
    descendant_count: int = 0,
) -> CleanupResult:
    return CleanupResult(
        scope_id=scope.scope_id,
        root_pid=scope.root_pid,
        descendant_count=descendant_count,
        reason=reason,
        grace_seconds=grace_seconds,
        kill_escalated=False,
        degraded_fallback=False,
        skip_reason=None,
    )
