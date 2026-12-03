from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import psutil

import meridian.lib.ops.spawn.read as spawn_read
import meridian.lib.ops.spawn.wait as spawn_wait
from meridian.lib.ops.spawn.models import (
    SpawnListInput,
    SpawnShowInput,
    SpawnStatsInput,
    SpawnWaitInput,
)
from meridian.lib.state import spawn_store
from tests.conftest import posix_only
from tests.support.process_observation import HANG_GUARD, read_ready
from tests.support.runtime_corpus import runtime_root_for

pytestmark = posix_only


def test_dead_runner_with_reused_pid_is_not_running(tmp_path: Path) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    runtime_root = runtime_root_for(project_root)
    unrelated = subprocess.Popen(
        [sys.executable, "-c", "import os, sys; os.write(1, b'R'); sys.stdin.read()"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    assert unrelated.stdin is not None and unrelated.stdout is not None
    try:
        assert read_ready(unrelated.stdout.fileno(), 1) == b"R"
        unrelated_birth = psutil.Process(unrelated.pid).create_time()
        spawn_store.start_spawn(
            runtime_root,
            spawn_id="p1",
            chat_id="c1",
            model="test",
            agent="coder",
            harness="codex",
            prompt="hello",
            runner_pid=unrelated.pid,
            runner_created_at_epoch=unrelated_birth - 1.0,
            started_at="2000-01-01T00:00:00Z",
        )
        (runtime_root / "spawns" / "p1" / "launch.lock").touch()

        output = spawn_read.spawn_show_sync(
            SpawnShowInput(spawn_id="p1", project_root=project_root.as_posix())
        )

        assert output.status == "failed"
        assert output.failure_reason == "crashed"
        listed = spawn_read.spawn_list_sync(
            SpawnListInput(statuses=(), project_root=project_root.as_posix())
        )
        assert [(row.spawn_id, row.status) for row in listed.spawns] == [("p1", "failed")]
        stats = spawn_read.spawn_stats_sync(SpawnStatsInput(project_root=project_root.as_posix()))
        assert stats.failed == 1
        waited = spawn_wait.spawn_wait_sync(
            SpawnWaitInput(spawn_ids=("p1",), project_root=project_root.as_posix())
        )
        assert [(row.spawn_id, row.status) for row in waited.spawns] == [("p1", "failed")]
        assert unrelated.poll() is None
    finally:
        unrelated.stdin.close()
        unrelated.stdout.close()
        try:
            assert unrelated.wait(timeout=HANG_GUARD) == 0
        finally:
            if unrelated.poll() is None:
                unrelated.kill()
                unrelated.wait()
