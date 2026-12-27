"""Which spawns `meridian live` and `meridian spawn list` show by default."""

from __future__ import annotations

import json
import os
from typing import TYPE_CHECKING

import pytest

from meridian.dashboard.server import _live
from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import acquire, lock_path
from meridian.lib.state.machine_ids import allocate
from tests.support.cli import isolated_cli_env, run_meridian_in_process

if TYPE_CHECKING:
    from collections.abc import Iterator
    from pathlib import Path

pytestmark = pytest.mark.integration


class _Machine:
    """A home with project `one` (a running primary, a running and a failed spawn) and `two`
    (a running primary)."""

    def __init__(self, tmp_path: Path) -> None:
        self.tmp_path = tmp_path
        self.home = tmp_path / "home"
        self.held = []
        self.one, self.two = self._project("one"), self._project("two")
        self.outside = tmp_path / "outside"
        self.outside.mkdir()
        self.primary_one = self._spawn("one", "primary")
        self.child = self._spawn("one", "child")
        self.failed = self._spawn("one", "child", failed=True)
        self.primary_two = self._spawn("two", "primary")

    def _project(self, name: str) -> Path:
        folder = self.tmp_path / name
        folder.mkdir()
        (folder / "meridian.toml").write_text(f'[project]\nid = "{name}"\n')
        return folder

    def _spawn(self, project: str, kind: str, *, failed: bool = False) -> str:
        root = self.home / "projects" / project
        spawn_id = allocate("p", root)
        spawn_store.start_spawn(
            root,
            spawn_id=spawn_id,
            chat_id=allocate("c", root),
            model="m",
            agent="a",
            harness="claude",
            kind=kind,  # type: ignore[arg-type]
            prompt="x",
            control_root=str(self.tmp_path / project),
            worker_pid=os.getpid(),
        )
        lock_path(root, spawn_id).touch()
        if failed:
            spawn_store.finalize_spawn(root, spawn_id, "failed", 1, origin="runner")
        else:
            self.held.append(acquire(root, spawn_id))
        return spawn_id

    def text(self, cwd: Path, *args: str, **env: str) -> str:
        done = run_meridian_in_process(cwd, isolated_cli_env(self.home, **env), *args)
        assert done.returncode == 0, done.stderr
        return done.stdout

    def ids(self, cwd: Path, *args: str, **env: str) -> list[str]:
        payload = json.loads(self.text(cwd, *args, "--json", **env))
        return [row["spawn_id"] for row in payload["spawns"]]


@pytest.fixture
def machine(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[_Machine]:
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    built = _Machine(tmp_path)
    yield built
    for lock in built.held:
        lock.close()


def test_live_lists_the_current_project_and_every_project_with_global(machine: _Machine) -> None:
    every = {machine.primary_one, machine.primary_two}

    assert machine.ids(machine.one, "live") == [machine.primary_one]
    assert set(machine.ids(machine.one, "live", "--global")) == every
    assert machine.ids(machine.one, "-C", str(machine.two), "live") == [machine.primary_two]
    # Outside a project, unless one is named.
    assert set(machine.ids(machine.outside, "live")) == every
    assert machine.ids(machine.tmp_path, "-C", str(machine.outside), "live") == []


def test_live_names_its_scope(machine: _Machine) -> None:
    scoped = machine.text(machine.one, "live")
    assert "one on this machine" in scoped
    assert "meridian live --global" in scoped

    everywhere = machine.text(machine.one, "live", "--global")
    assert "LIVE PRIMARIES (this machine" in everywhere
    assert "--global" not in everywhere


def test_live_from_another_machine_lists_every_project_unless_one_is_named(
    machine: _Machine,
) -> None:
    # Such a command starts in this machine's home folder, which may itself be a project.
    call = {"_MERIDIAN_MACHINE_CALL": '{"machine":"far","machine_id":"0123456789ab"}'}

    assert set(machine.ids(machine.one, "live", **call)) == {
        machine.primary_one,
        machine.primary_two,
    }
    assert machine.ids(machine.one, "live", "-C", str(machine.two), **call) == [machine.primary_two]


def test_the_dashboard_reads_every_project(
    machine: _Machine, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("MERIDIAN_PROJECT_DIR", str(machine.one))

    listed = {entry.spawn_id for entry in _live._compute().spawns}

    assert listed == {machine.primary_one, machine.primary_two}


def test_spawn_list_shows_every_status_with_running_spawns_first(machine: _Machine) -> None:
    running = [machine.child, machine.primary_one]

    assert machine.ids(machine.one, "spawn", "list") == [*running, machine.failed]
    assert machine.ids(machine.one, "spawn", "list", "--limit", "1") == running[:1]
    assert machine.ids(machine.one, "spawn", "list", "--view", "active") == running
    assert machine.ids(machine.one, "spawn", "list", "--failed") == [machine.failed]
    # Across projects it stays a list of what is running.
    assert set(machine.ids(machine.one, "spawn", "list", "--global")) == {
        *running,
        machine.primary_two,
    }
