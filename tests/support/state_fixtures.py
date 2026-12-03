"""Seed isolated file-backed state for integration and process tests."""

import os
from collections.abc import Callable
from pathlib import Path
from typing import IO

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.platform import locking
from meridian.lib.state.spawn_store import start_spawn


def state_root(tmp_path: Path) -> Path:
    root = tmp_path / "state"
    root.mkdir(parents=True, exist_ok=True)
    return root


def spawn_row(
    root: Path,
    *,
    spawn_id: str | None = None,
    status: SpawnStatus = "running",
    harness: str = "codex",
    harness_session_id: str | None = None,
    kind: str = "child",
) -> str:
    return str(
        start_spawn(
            root,
            spawn_id=spawn_id,
            chat_id="c1",
            model="gpt-5.4",
            agent="coder",
            harness=harness,
            harness_session_id=harness_session_id,
            kind=kind,
            prompt="hello",
            status=status,
        ).spawn_id
    )


def lock_contention_observer(
    path: Path, contended: Callable[[], object]
) -> Callable[[IO[bytes], locking.LockMode], None]:
    """Report contention at the actual POSIX lock, then let the real wait finish."""
    original = locking._acquire_blocking
    inode = path.stat()

    def observe(handle: IO[bytes], mode: locking.LockMode) -> None:
        candidate = os.fstat(handle.fileno())
        if (candidate.st_dev, candidate.st_ino) == (inode.st_dev, inode.st_ino):
            if locking._try_acquire_lock(handle, mode):
                locking._release_lock(handle)
                raise AssertionError(f"{path} was not held at the contender's lock attempt")
            contended()
        original(handle, mode)

    return observe
