"""Stored status protects doctor pruning while launch locks protect liveness."""

from __future__ import annotations

import json
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path

import pytest

from meridian.lib.ops import diag
from meridian.lib.ops import mars as mars_ops
from meridian.lib.ops.diag import DoctorInput, DoctorOutput, doctor_sync
from meridian.lib.state import session_store, spawn_store
from meridian.lib.state.launch_lock import LaunchSlot
from meridian.lib.utils.json_shapes import loads_json_object
from tests.support import legacy_rows
from tests.support.fakes import FakeClock
from tests.support.runtime_corpus import (
    create_project,
    runtime_root_for,
    seed_mars_project,
    set_tree_mtime,
)

OLD = "2000-01-01T00:00:00+00:00"
OLD_MTIME = 946_684_800.0


@contextmanager
def _old_active_spawn(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    held: bool,
) -> Iterator[tuple[Path, Path, str]]:
    project = create_project(tmp_path / "project", project_id="destructive-status")
    seed_mars_project(project)
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    monkeypatch.setenv("_MERIDIAN_DEPTH", "0")
    monkeypatch.setattr(
        diag,
        "check_upgrade_availability",
        lambda *_args, **_kwargs: mars_ops.UpgradeAvailability(),
    )

    root = runtime_root_for(project)
    native_store = tmp_path / "native"
    native_store.mkdir()
    native_id = "00000001-1111-4111-8111-111111111111"
    (native_store / f"{native_id}.jsonl").write_text(
        json.dumps({"sessionId": native_id})
        + "\n"
        + json.dumps({"type": "assistant", "message": {"content": "done"}})
        + "\n"
    )
    session_store.start_session(
        root,
        harness="claude",
        harness_session_id=native_id,
        native_store=str(native_store),
        model="test",
        chat_id="c1",
        spawn_id="p1",
    )
    session_store.stop_session(root, "c1")
    sessions_path = root / "sessions.jsonl"
    session_events = [loads_json_object(line) for line in sessions_path.read_text().splitlines()]
    for event in session_events:
        if "started_at" in event:
            event["started_at"] = OLD
        if "stopped_at" in event:
            event["stopped_at"] = OLD
    sessions_path.write_text(
        "".join(json.dumps(event, separators=(",", ":")) + "\n" for event in session_events)
    )

    with LaunchSlot() as launch:
        spawn_id = str(
            spawn_store.start_spawn(
                root,
                spawn_id="p1",
                chat_id="c1",
                owner_chat_id="c0",
                model="test",
                agent="coder",
                harness="claude",
                prompt="old active spawn",
                harness_session_id=native_id,
                started_at=OLD,
                launch_lock=launch,
            ).spawn_id
        )
        legacy_rows.record_exited(root, spawn_id, exit_code=1, exited_at=OLD)
        spawn_dir = root / "spawns" / spawn_id
        (spawn_dir / "history.jsonl").write_text('{"event":"legacy"}\n')
        (spawn_dir / "report.md").write_text("possibly useful\n")
        set_tree_mtime(spawn_dir, OLD_MTIME)
        if not held:
            launch.close()
        yield project, root, spawn_id


def _spawn_bytes(root: Path, spawn_id: str) -> dict[str, bytes]:
    spawn_dir = root / "spawns" / spawn_id
    return {
        path.relative_to(spawn_dir).as_posix(): path.read_bytes()
        for path in spawn_dir.rglob("*")
        if path.is_file()
    }


@pytest.mark.parametrize("held", [True, False], ids=["held-lock", "free-lock"])
def test_doctor_prune_preserves_stored_active_state(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    held: bool,
) -> None:
    with _old_active_spawn(tmp_path, monkeypatch, held=held) as (project, root, spawn_id):
        before = _spawn_bytes(root, spawn_id)
        result = doctor_sync(
            DoctorInput(project_root=str(project), prune=True), clock=FakeClock(2_000_000_000)
        )
        after = _spawn_bytes(root, spawn_id)

        assert isinstance(result, DoctorOutput)
        assert result.pruned_spawn_artifacts == 0
        assert after == before
