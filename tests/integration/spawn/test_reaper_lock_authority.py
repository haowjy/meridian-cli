"""Reaper writes are authorized by the runner-lifetime launch lock."""

from __future__ import annotations

from pathlib import Path

import pytest

from meridian.lib.core.types import SpawnId
from meridian.lib.spawn.lifecycle import SpawnLifecycleService
from meridian.lib.spawn.service import SpawnApplicationService
from meridian.lib.state import spawn_store
from tests.support.launch_paths import launch_paths


def _active_spawn(
    runtime_root: Path,
    *,
    spawn_id: str = "p1",
    kind: str = "child",
    runner_pid: int | None = None,
    runner_created_at_epoch: float | None = None,
) -> str:
    created = spawn_store.start_spawn(
        runtime_root,
        spawn_id=spawn_id,
        chat_id="c1",
        model="test",
        agent="tester",
        harness="claude",
        kind=kind,
        prompt="hello",
        runner_pid=runner_pid,
        runner_created_at_epoch=runner_created_at_epoch,
        started_at="2000-01-01T00:00:00Z",
        status="running",
    ).spawn_id
    (runtime_root / "spawns" / str(created) / "launch.lock").touch()
    return str(created)


@pytest.mark.asyncio
async def test_cancel_dead_runner_with_report_keeps_the_completion(tmp_path: Path) -> None:
    runtime_root = tmp_path / "runtime"
    spawn_id = _active_spawn(runtime_root)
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
