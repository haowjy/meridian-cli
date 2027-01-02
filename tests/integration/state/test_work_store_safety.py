from __future__ import annotations

import json
import multiprocessing
from pathlib import Path
from typing import Any

import pytest
from structlog.testing import capture_logs

import meridian.lib.state.work_store as work_store
from meridian.lib.core.logging import warning_cache_scope
from meridian.lib.platform import locking
from meridian.lib.state import work_repository
from meridian.lib.state.work_state import WorkItem
from tests.conftest import posix_only
from tests.support.state_fixtures import lock_contention_observer, state_root


def _update_description(runtime_root: Path, read, release) -> None:
    original = work_repository.load_work_item_from_dir

    def paused_read(work_dir: Path, **kwargs: Any) -> WorkItem:
        item = original(work_dir, **kwargs)
        read.set()
        assert release.wait(10), "test did not release work writer"
        return item

    work_repository.load_work_item_from_dir = paused_read
    work_repository.update_work_item(runtime_root, "shared-task", description="new description")


def _update_task_dir(runtime_root: Path, contended) -> None:
    locking._acquire_blocking = lock_contention_observer(
        runtime_root / "work-store.flock", contended.set
    )
    work_repository.update_work_item_task_dir(runtime_root, "shared-task", task_dir="/new/task-dir")


@posix_only
def test_concurrent_field_updates_do_not_lose_each_other(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    work_repository.create_work_item(runtime_root, "shared-task", project=tmp_path)
    context = multiprocessing.get_context("fork")
    read, release, contended = (context.Event() for _ in range(3))
    writer = context.Process(target=_update_description, args=(runtime_root, read, release))
    contender = context.Process(target=_update_task_dir, args=(runtime_root, contended))
    writer.start()
    try:
        assert read.wait(10)
        contender.start()
        assert contended.wait(10)
    finally:
        release.set()
        for process in (writer, contender):
            if process.pid is not None:
                process.join(10)
                if process.is_alive():
                    process.kill()
                    process.join()

    processes = writer, contender
    assert [process.exitcode for process in processes] == [0, 0]
    item = work_store.get_work_item(runtime_root, "shared-task")
    assert item is not None
    assert item.description == "new description"
    assert item.task_dir == "/new/task-dir"


def test_work_status_preserves_unknown_fields_through_mutation(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    item = work_repository.create_work_item(
        runtime_root,
        "future-field",
        description="keep this description",
        goal="keep this goal",
        project=tmp_path,
    )
    status_path = runtime_root / "work" / item.name / "__status.json"
    payload = json.loads(status_path.read_text(encoding="utf-8"))
    payload["future_field"] = {"from": "newer build"}
    payload["worktree"]["future_worktree_field"] = ["also", "newer"]
    status_path.write_text(json.dumps(payload), encoding="utf-8")

    with capture_logs() as logs, warning_cache_scope():
        assert work_store.get_work_item(runtime_root, item.name) is not None
        loaded = work_repository.update_work_item(
            runtime_root,
            item.name,
            description="changed description",
        )

    assert loaded.description == "changed description"
    assert loaded.goal == "keep this goal"
    rewritten = json.loads(status_path.read_text(encoding="utf-8"))
    assert rewritten["future_field"] == {"from": "newer build"}
    assert rewritten["worktree"]["future_worktree_field"] == ["also", "newer"]
    unknown_warnings = [
        log for log in logs if log["event"] == "Keeping unknown work item metadata fields."
    ]
    assert len(unknown_warnings) == 1
    assert unknown_warnings[0]["path"] == str(status_path)

    with capture_logs() as next_command_logs, warning_cache_scope():
        assert work_store.get_work_item(runtime_root, item.name) is not None
    assert (
        sum(
            log["event"] == "Keeping unknown work item metadata fields."
            for log in next_command_logs
        )
        == 1
    )


def test_task_dir_counts_only_on_the_machine_that_recorded_it(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    task_dir = tmp_path / "checkout"
    task_dir.mkdir()
    item = work_repository.create_work_item(runtime_root, "synced", project=tmp_path)
    work_repository.update_work_item_task_dir(runtime_root, item.name, task_dir=str(task_dir))
    assert work_store.item_task_dir(runtime_root, item.name).path == task_dir.resolve()

    status_path = runtime_root / "work" / item.name / "__status.json"
    payload = json.loads(status_path.read_text(encoding="utf-8"))
    payload["task_dir_machine"]["id"] = "aaaaaaaaaaaa"
    status_path.write_text(json.dumps(payload), encoding="utf-8")
    elsewhere = work_store.item_task_dir(runtime_root, item.name)
    assert elsewhere.path is None
    assert elsewhere.note(tmp_path, project=tmp_path) is not None

    # A stale record cannot confirm the moved path on any machine.
    (tmp_path / "moved").mkdir()
    payload["task_dir"] = (tmp_path / "moved").as_posix()
    status_path.write_text(json.dumps(payload), encoding="utf-8")
    assert work_store.item_task_dir(runtime_root, item.name).path is None


def test_newer_work_status_is_visible_and_refused_for_mutation(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    item = work_repository.create_work_item(
        runtime_root,
        "newer-status",
        description="newer description",
        project=tmp_path,
    )
    status_path = runtime_root / "work" / item.name / "__status.json"
    payload = json.loads(status_path.read_text(encoding="utf-8"))
    payload["v"] = 2
    status_path.write_text(json.dumps(payload), encoding="utf-8")
    original = status_path.read_bytes()

    loaded = work_store.get_work_item(runtime_root, item.name)

    assert loaded is not None
    assert loaded.status == "open"
    assert loaded.display_status == "requires-newer-meridian"
    assert "Upgrade Meridian" in loaded.description
    with pytest.raises(ValueError, match="Upgrade Meridian"):
        work_repository.update_work_item(runtime_root, item.name, status="blocked")
    assert status_path.read_bytes() == original


def test_namespace_mutations_validate_every_located_copy_before_disk_changes(
    tmp_path: Path,
) -> None:
    runtime_root = state_root(tmp_path)
    item = work_repository.create_work_item(runtime_root, "version-gate", project=tmp_path)
    active_dir = runtime_root / "work" / item.name
    archived_dir = runtime_root / "archive" / "work" / item.name
    archived_dir.mkdir(parents=True)
    archived_payload = json.loads((active_dir / "__status.json").read_text(encoding="utf-8"))
    archived_payload["v"] = 2
    (archived_dir / "__status.json").write_text(json.dumps(archived_payload), encoding="utf-8")
    (archived_dir / "notes.md").write_text("keep me\n", encoding="utf-8")

    with pytest.raises(ValueError, match="Upgrade Meridian"):
        work_repository.archive_work_item(runtime_root, item.name)

    assert active_dir.is_dir()
    assert (archived_dir / "notes.md").read_text(encoding="utf-8") == "keep me\n"

    archived_dir.rename(runtime_root / "archive-copy")
    active_payload = json.loads((active_dir / "__status.json").read_text(encoding="utf-8"))
    active_payload["v"] = 2
    (active_dir / "__status.json").write_text(json.dumps(active_payload), encoding="utf-8")

    with pytest.raises(ValueError, match="Upgrade Meridian"):
        work_repository.rename_work_item(runtime_root, item.name, "renamed")

    assert active_dir.is_dir()
    assert not (runtime_root / "work" / "renamed").exists()


def test_interrupted_archive_leaves_the_item_done_where_it_moved(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A crash between the move and the status write loses nothing and reads as done."""

    runtime_root = state_root(tmp_path)
    item = work_repository.create_work_item(runtime_root, "archive-crash", project=tmp_path)
    work_repository.update_work_item(runtime_root, item.name, status="blocked")
    (runtime_root / "work" / item.name / "notes.md").write_text("keep\n", encoding="utf-8")

    def crash_before_metadata_write(_work_dir: Path, _item: WorkItem) -> None:
        raise OSError("simulated crash")

    monkeypatch.setattr(work_repository, "_write_item", crash_before_metadata_write)
    with pytest.raises(OSError, match="simulated crash"):
        work_repository.archive_work_item(runtime_root, item.name)

    archived = runtime_root / "archive" / "work" / item.name
    assert (archived / "notes.md").read_text(encoding="utf-8") == "keep\n"
    assert not (runtime_root / "work" / item.name).exists()
    loaded = work_store.get_work_item(runtime_root, item.name)
    assert loaded is not None
    assert loaded.status == "done"


def test_interrupted_reopen_leaves_the_item_archived(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A crash before the move leaves the item archived, files intact, reopen-able."""

    runtime_root = state_root(tmp_path)
    item = work_repository.create_work_item(runtime_root, "reopen-crash", project=tmp_path)
    (runtime_root / "work" / item.name / "notes.md").write_text("keep\n", encoding="utf-8")
    work_repository.archive_work_item(runtime_root, item.name)

    def crash_before_metadata_write(_work_dir: Path, _item: WorkItem) -> None:
        raise OSError("simulated crash")

    monkeypatch.setattr(work_repository, "_write_item", crash_before_metadata_write)
    with pytest.raises(OSError, match="simulated crash"):
        work_repository.reopen_work_item(runtime_root, item.name)

    archived = runtime_root / "archive" / "work" / item.name
    assert (archived / "notes.md").is_file()
    assert not (runtime_root / "work" / item.name).exists()
    loaded = work_store.get_work_item(runtime_root, item.name)
    assert loaded is not None
    assert loaded.status == "done"

    # The interrupted reopen is repaired by running it again, not by a sweep.
    monkeypatch.undo()
    reopened = work_repository.reopen_work_item(runtime_root, item.name)
    assert reopened.status == "open"
    assert (runtime_root / "work" / item.name / "notes.md").is_file()


def test_names_and_parent_round_trip_and_rename_prepends_names(tmp_path: Path) -> None:
    runtime_root = state_root(tmp_path)
    item = work_repository.create_work_item(
        runtime_root,
        "alpha",
        description="keep description",
        goal="keep goal",
        project=tmp_path,
    )
    status_path = runtime_root / "work" / item.name / "__status.json"
    initial = json.loads(status_path.read_text(encoding="utf-8"))
    assert "names" not in initial
    assert "parent" not in initial

    # Rename with no prior names records [new, old_folder].
    renamed = work_repository.rename_work_item(runtime_root, "alpha", "beta")
    assert renamed.name == "beta"
    beta_status = runtime_root / "work" / "beta" / "__status.json"
    assert json.loads(beta_status.read_text(encoding="utf-8"))["names"] == ["beta", "alpha"]

    # Adding parent and updating keeps both without warning as unknown fields.
    payload = json.loads(beta_status.read_text(encoding="utf-8"))
    payload["parent"] = "root-item"
    beta_status.write_text(json.dumps(payload), encoding="utf-8")
    with capture_logs() as logs, warning_cache_scope():
        work_repository.update_work_item(runtime_root, "beta", description="updated")
    assert not [log for log in logs if log["event"] == "Keeping unknown work item metadata fields."]
    updated = json.loads(beta_status.read_text(encoding="utf-8"))
    assert updated["names"] == ["beta", "alpha"]
    assert updated["parent"] == "root-item"

    # A second rename prepends the new name ahead of existing names.
    work_repository.rename_work_item(runtime_root, "beta", "gamma")
    gamma_status = runtime_root / "work" / "gamma" / "__status.json"
    gamma_payload = json.loads(gamma_status.read_text(encoding="utf-8"))
    assert gamma_payload["names"] == ["gamma", "beta", "alpha"]
    assert gamma_payload["parent"] == "root-item"

    # Malformed values drop only those fields, never the rest of the item.
    gamma_payload["names"] = ["valid", 123]
    gamma_payload["parent"] = 99
    gamma_status.write_text(json.dumps(gamma_payload), encoding="utf-8")
    loaded = work_store.get_work_item(runtime_root, "gamma")
    assert loaded is not None
    assert loaded.description == "updated"
    assert loaded.goal == "keep goal"
    assert loaded.names is None
    assert loaded.parent is None
