"""POSIX lock-inode identity revalidation."""

from __future__ import annotations

import multiprocessing
import os
import threading
from pathlib import Path
from typing import IO, Any

import pytest

from meridian.lib.platform import locking
from meridian.lib.platform.locking import (
    acquire_file_lock,
    release_file_lock,
    unlink_validated_lock,
)
from meridian.lib.state import lock_gc, spawn_store
from meridian.lib.state.spawn.repository import write_state_locked
from meridian.lib.state.spawn_aggregate import delete_published_spawn
from tests.conftest import posix_only
from tests.support.process_observation import read_ready, wait_exit
from tests.support.state_fixtures import lock_contention_observer


@posix_only
def test_acquire_file_lock_retries_when_lock_path_is_replaced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    lock_path = tmp_path / "sessions" / "c123.lock"
    real_open = Path.open

    def _open_and_replace(self: Path, *args: Any, **kwargs: Any) -> Any:
        handle = real_open(self, *args, **kwargs)
        if self == lock_path and not replaced["done"]:
            replaced["done"] = True
            lock_path.unlink(missing_ok=True)
            lock_path.touch()
        return handle

    replaced = {"done": False}

    monkeypatch.setattr(Path, "open", _open_and_replace)

    handle = acquire_file_lock(lock_path)
    try:
        assert replaced["done"] is True
        handle_stat = os.fstat(handle.fileno())
        path_stat = lock_path.stat()
        assert (handle_stat.st_dev, handle_stat.st_ino) == (path_stat.st_dev, path_stat.st_ino)
    finally:
        release_file_lock(handle)


@posix_only
def test_unlink_validated_lock_race(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    lock_path = tmp_path / "race.lock"
    gc_handle = acquire_file_lock(lock_path)
    gc_inode = os.fstat(gc_handle.fileno()).st_ino
    acquired = threading.Event()
    release_acquirer = threading.Event()
    acquirer_inode: list[int] = []

    def acquire_after_gc() -> None:
        handle = acquire_file_lock(lock_path)
        acquirer_inode.append(os.fstat(handle.fileno()).st_ino)
        acquired.set()
        assert release_acquirer.wait(timeout=5)
        release_file_lock(handle)

    contended = threading.Event()
    monkeypatch.setattr(
        locking, "_acquire_blocking", lock_contention_observer(lock_path, contended.set)
    )
    contender = threading.Thread(target=acquire_after_gc)
    contender.start()
    try:
        assert contended.wait(timeout=5)
        assert not acquired.is_set()
        assert unlink_validated_lock(lock_path, gc_handle)
        lock_path.touch()
        release_file_lock(gc_handle)
        monkeypatch.undo()
        assert acquired.wait(timeout=5)
        assert acquirer_inode != [gc_inode]
        path_stat = lock_path.stat()
        assert acquirer_inode == [path_stat.st_ino]

        with pytest.raises(TimeoutError):
            acquire_file_lock(lock_path, timeout=0)
    finally:
        if not gc_handle.closed:
            release_file_lock(gc_handle)
        release_acquirer.set()
        contender.join(timeout=5)
    assert not contender.is_alive()

    stale_handle = acquire_file_lock(lock_path)
    lock_path.unlink()
    lock_path.touch()
    assert not unlink_validated_lock(lock_path, stale_handle)
    assert lock_path.exists()
    release_file_lock(stale_handle)

    shared_handle = acquire_file_lock(lock_path, mode="shared")
    try:
        with pytest.raises(TimeoutError):
            acquire_file_lock(lock_path, timeout=0)
        assert lock_path.exists()
    finally:
        release_file_lock(shared_handle)


@posix_only
def test_sweeper_vs_republication(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    runtime_root = tmp_path / "runtime"
    spawn_id = "p1"
    spawn_store.start_spawn(
        runtime_root,
        spawn_id=spawn_id,
        chat_id="c1",
        model="gpt-5.4",
        agent="coder",
        harness="codex",
        prompt="original",
    )
    spawn_store.update_spawn(runtime_root, spawn_id, desc="create spawn lock")
    assert delete_published_spawn(
        runtime_root,
        spawn_id,
        can_delete=lambda _record: True,
    )

    target_lock = runtime_root / "locks" / "spawns" / f"{spawn_id}.lock"
    unlinked = threading.Event()
    release_sweeper = threading.Event()
    original_unlink = lock_gc.unlink_validated_lock

    def pause_after_unlink(lock_path: Path, handle: IO[bytes]) -> bool:
        removed = original_unlink(lock_path, handle)
        if lock_path == target_lock and removed:
            unlinked.set()
            assert release_sweeper.wait(timeout=5)
        return removed

    monkeypatch.setattr(lock_gc, "unlink_validated_lock", pause_after_unlink)
    sweeper = threading.Thread(target=lock_gc.gc_orphaned_locks, args=(runtime_root,))
    sweeper.start()
    assert unlinked.wait(timeout=5)

    spawn_store.start_spawn(
        runtime_root,
        spawn_id=spawn_id,
        chat_id="c2",
        model="gpt-5.4",
        agent="coder",
        harness="codex",
        prompt="republished",
    )

    mutating, release_first, contended = (threading.Event() for _ in range(3))
    errors: list[BaseException] = []

    def pause_mutation(record: Any) -> Any:
        mutating.set()
        assert release_first.wait(timeout=5)
        return record

    def mutate(change) -> None:
        try:
            write_state_locked(runtime_root / "spawns", spawn_id, change)
        except BaseException as exc:
            errors.append(exc)

    first = threading.Thread(target=mutate, args=(pause_mutation,))
    second = threading.Thread(target=mutate, args=(lambda row: row,))
    first.start()
    try:
        assert mutating.wait(timeout=5), errors
        monkeypatch.setattr(
            locking, "_acquire_blocking", lock_contention_observer(target_lock, contended.set)
        )
        second.start()
        assert contended.wait(timeout=5), errors
    finally:
        release_first.set()
        release_sweeper.set()
        for thread in (first, second, sweeper):
            if thread.ident is not None:
                thread.join(timeout=5)
                assert not thread.is_alive()
    assert errors == []


def _fork_while_release_is_paused(lock_path: Path, ready_fd: int, stop_fd: int) -> None:
    handle = acquire_file_lock(lock_path)
    release_started = threading.Event()
    allow_release = threading.Event()
    fork_boundary = threading.Event()
    original_release = locking._release_lock

    def paused_release(releasing_handle: Any) -> None:
        release_started.set()
        assert allow_release.wait(timeout=5)
        original_release(releasing_handle)

    locking._release_lock = paused_release
    threading.Thread(target=release_file_lock, args=(handle,)).start()
    assert release_started.wait(timeout=5)
    # Registered after locking's handler, this before-fork callback runs first
    # (reverse registration order) and proves the fork reached the guarded boundary.
    os.register_at_fork(before=fork_boundary.set)

    def release_at_fork_boundary() -> None:
        assert fork_boundary.wait(timeout=5)
        allow_release.set()

    threading.Thread(target=release_at_fork_boundary).start()

    child_pid = os.fork()
    if child_pid == 0:
        os.write(ready_fd, b"ready")
        os.read(stop_fd, 1)
        os._exit(0)
    os._exit(0)


@posix_only
def test_fork_during_release_does_not_inherit_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The fork registry must retain a descriptor until it is closed."""
    lock_path = tmp_path / "release.lock"
    del monkeypatch
    ready_read, ready_write = os.pipe()
    stop_read, stop_write = os.pipe()
    worker = multiprocessing.get_context("fork").Process(
        target=_fork_while_release_is_paused,
        args=(lock_path, ready_write, stop_read),
    )
    worker.start()
    os.close(ready_write)
    os.close(stop_read)
    try:
        assert read_ready(ready_read, 5) == b"ready"
        assert worker.pid is not None
        wait_exit(worker.pid)
        worker.join()
        assert worker.exitcode == 0
        contender = acquire_file_lock(lock_path, timeout=0)
        release_file_lock(contender)
    finally:
        os.close(ready_read)
        os.write(stop_write, b"x")
        os.close(stop_write)
        worker.join(timeout=5)
        if worker.exitcode is None:
            worker.terminate()
            worker.join(timeout=5)
