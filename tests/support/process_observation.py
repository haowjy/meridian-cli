"""Observe real process boundaries; every deadline is a hang guard."""

from __future__ import annotations

import os
import select
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager, suppress
from pathlib import Path

import psutil

HANG_GUARD = 30.0


def until[T](check: Callable[[], T], *, timeout: float = HANG_GUARD) -> T:
    deadline = time.monotonic() + timeout
    while True:
        value = check()
        if value:
            return value
        assert time.monotonic() < deadline, "condition did not become true"
        time.sleep(0.01)


def read_ready(fd: int, size: int) -> bytes:
    assert select.select([fd], [], [], HANG_GUARD)[0], "process did not signal readiness"
    return os.read(fd, size)


def wait_exit(pid: int) -> None:
    """Observe exit without reaping the process or racing its actual owner."""
    if hasattr(os, "pidfd_open"):
        try:
            fd = os.pidfd_open(pid)
        except ProcessLookupError:
            return
        try:
            assert select.select([fd], [], [], HANG_GUARD)[0], f"process {pid} did not exit"
        finally:
            os.close(fd)
    else:
        until(lambda: not alive(pid))


def alive(pid: int) -> bool:
    with suppress(psutil.NoSuchProcess):
        process = psutil.Process(pid)
        # A Linux thread group can still own descriptors after its leader is a zombie.
        return process.status() != psutil.STATUS_ZOMBIE or process.num_threads() > 1
    return False


@contextmanager
def named_pipe(path: Path) -> Iterator[int]:
    """Keep a control pipe open across exec without exposing an inherited fd."""
    os.mkfifo(path)
    fd = os.open(path, os.O_RDWR)
    try:
        yield fd
    finally:
        os.close(fd)
        path.unlink()
