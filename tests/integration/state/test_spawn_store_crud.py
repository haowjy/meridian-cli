# qa-validated: test-suite-redesign

"""CRUD operation tests for the spawn store.

Covers: start, get, list, update, next_id, reserve, record_launch_facts, and
attempt-exit and runner-exit metadata writes. Finalization and concurrency live in
test_spawn_store_concurrency.py.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from meridian.lib.bootstrap.runtime_state import ensure_runtime_dirs
from meridian.lib.state.paths import RuntimePaths
from tests.conftest import posix_only
from tests.support.state_fixtures import spawn_row, state_root


def test_runtime_startup_removes_only_abandoned_stages(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    paths = RuntimePaths.from_root_dir(runtime_root)
    final_spawn_dir = paths.spawns_dir / "p1"
    final_spawn_dir.mkdir(parents=True)
    (final_spawn_dir / "state.json").write_text("published\n", encoding="utf-8")
    abandoned_stage = paths.spawns_dir / ".staging" / "p2-1234-deadbeef"
    abandoned_stage.mkdir(parents=True)
    (abandoned_stage / "state.json").write_text("abandoned\n", encoding="utf-8")
    abandoned_file = paths.spawns_dir / ".staging" / "orphan.tmp"
    abandoned_file.write_text("abandoned\n", encoding="utf-8")

    ensure_runtime_dirs(runtime_root)

    assert (final_spawn_dir / "state.json").read_text(encoding="utf-8") == "published\n"
    assert list((paths.spawns_dir / ".staging").iterdir()) == []


@posix_only
@pytest.mark.parametrize("startup", [True, False], ids=["runtime-startup", "start-spawn"])
def test_staging_container_symlink_cannot_touch_target(tmp_path: Path, startup: bool) -> None:
    runtime_root = state_root(tmp_path)
    paths = RuntimePaths.from_root_dir(runtime_root)
    paths.spawns_dir.mkdir()
    outside_dir = tmp_path / "outside"
    outside_dir.mkdir()
    victim = outside_dir / "keep.txt"
    victim.write_text("keep\n", encoding="utf-8")
    staging_dir = paths.spawns_dir / ".staging"
    staging_dir.symlink_to(outside_dir, target_is_directory=True)

    if startup:
        ensure_runtime_dirs(runtime_root)
        assert not staging_dir.is_symlink()
    else:
        with pytest.raises(NotADirectoryError, match="staging container must be a real directory"):
            spawn_row(runtime_root, spawn_id="p1")
        assert not (paths.spawns_dir / "p1").exists()

    assert victim.read_text(encoding="utf-8") == "keep\n"
