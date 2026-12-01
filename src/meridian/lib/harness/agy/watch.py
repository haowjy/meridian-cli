"""``meridian harness-watch agy``: the background command that wakes an idle ``agy`` session.

``agy`` starts a model call when a background command the agent started exits, so the
agent keeps this one running and it exits when a message or child result is ready and
no turn runs. It runs inside ``agy``'s terminal sandbox, which can
read only ``state.watch_root()`` (the ``read_file`` grant ``user_settings.py`` keeps in
``agy``'s ``settings.json``) and has its own process list on Linux. So it is told its
process by name, checks no PID, writes nothing, and decides from the busy mark and the
inbox and child-result stamps alone, never the inbox or result store. It holds a read-only
``flock`` on the conversation's watch lock while it lives, so the ``Stop`` hook asks for a
watcher only when none runs. It prints a notice; the ``PreInvocation`` hook delivers the
messages and child results.

Imports only ``state.py``: the hook that tests the lock runs at the end of every turn.
"""

from __future__ import annotations

import os
import sys
import time
from pathlib import Path

from meridian.lib.harness.agy.state import (
    agy_root,
    busy_path,
    child_stamp_path,
    inbox_stamp_path,
    is_safe_id,
    legacy_watch_lock_path,
    named_process_dir,
    process_watch_dir,
    watch_lock_path,
    watch_root,
)
from meridian.lib.platform import fcntl

POLL_SECONDS = 1.0
# The ``Stop`` hook holds the lock for an instant when it tests it. Short enough that a
# duplicate start finishes inside the 500 ms ``WaitMsBeforeAsync`` the ask names: a
# command that goes to the background wakes the agent when it exits.
_LOCK_WAIT_SECONDS = 0.25
_DONT_RETRY = "Tell the user once, and don't start the watcher again this turn."


def watch_command(process: str, conversation: str) -> str:
    return f"meridian harness-watch agy --process {process} --conversation {conversation}"


def start_instructions(process: str, conversation: str) -> str:
    """How the model starts the watcher; the ``Stop`` reply and the wake notice say it."""

    return (
        f"Run `{watch_command(process, conversation)}` with run_command, WaitMsBeforeAsync "
        "500 and IsDaemon false, so it runs in the background, then end your turn without "
        "waiting for it or polling it."
    )


def cannot_watch(reason: str) -> str:
    return (
        f"This Meridian watcher cannot watch, so Meridian messages will wait until the user "
        f"types: {reason} {_DONT_RETRY}"
    )


def _why_no_lock(proc_dir: Path) -> str:
    """The most specific cause the watcher can see for a lock it cannot open."""

    root = watch_root()
    if not root.is_dir():
        return (
            f"agy's terminal sandbox doesn't show {root}. agy reads its settings.json only "
            f"when it starts, and `read_file({root})` was not in its permissions.allow then. "
            "Meridian adds it whenever it is missing; if it can't parse settings.json it "
            f"leaves the file alone and logs why in {agy_root()}/hook-errors.log. Restart agy "
            "once the rule is there."
        )
    if not process_watch_dir(proc_dir).is_dir():
        return (
            f"there is no agy process {proc_dir.name}: it has exited, or the name is wrong. "
            "Use the exact command Meridian's Stop hook gives."
        )
    return (
        "Meridian's Stop hook has not set up the lock for this conversation. Start the "
        "watcher only with the command the Stop hook gives."
    )


def _try_lock(fd: int) -> bool:
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return False
    return True


def _held(path: Path, *, create: bool = False) -> bool:
    flags = os.O_RDONLY | os.O_CLOEXEC
    try:
        fd = os.open(path, flags | os.O_CREAT if create else flags, 0o600)
    except FileNotFoundError:
        if create:
            raise
        return False
    try:
        return not _try_lock(fd)
    finally:
        os.close(fd)  # closing releases a lock taken by the test


def watcher_running(proc_dir: Path, conversation: str, *, create: bool = True) -> bool:
    """Whether a process holds the conversation's watch lock (for the ``Stop`` hook).

    At Stop, creates the lock file, which the sandboxed watcher cannot. A watcher started
    before the watch subtree holds the old lock, which counts while it exists.
    """

    path = watch_lock_path(proc_dir, conversation)
    if create:
        path.parent.mkdir(parents=True, exist_ok=True)
    return _held(path, create=create) or _held(legacy_watch_lock_path(proc_dir, conversation))


def _stamp_signature(path: Path) -> tuple[int, int] | None:
    try:
        stat = path.stat()
    except OSError:
        return None
    return (stat.st_ino, stat.st_mtime_ns)


def _offered_stamp(path: Path, started_at_ns: int | None) -> tuple[int, int] | None:
    """Don't keep waking for a stamp left by a ``PreInvocation`` that couldn't deliver it."""

    signature = _stamp_signature(path)
    if signature is not None and started_at_ns is not None and signature[1] <= started_at_ns:
        return signature
    return None


def run(process: str, conversation: str) -> int:
    """Run until the session is idle and has a reason to wake; always returns 0."""

    if not is_safe_id(conversation):
        return 0
    proc_dir = named_process_dir(process)
    if proc_dir is None:
        print(
            cannot_watch(
                f"`--process {process}` is not an agy process name (<pid>-<birth>). Use the "
                "exact command Meridian's Stop hook gives."
            )
        )
        return 0
    parent = os.getppid()
    # Opened without creating it: the sandbox mounts the subtree read-only.
    try:
        fd = os.open(watch_lock_path(proc_dir, conversation), os.O_RDONLY | os.O_CLOEXEC)
    except OSError:
        print(cannot_watch(_why_no_lock(proc_dir)))
        return 0
    try:
        deadline = time.monotonic() + _LOCK_WAIT_SECONDS
        while not _try_lock(fd):
            if time.monotonic() >= deadline:
                print("A watcher for this conversation already runs; there is nothing to start.")
                return 0
            time.sleep(0.05)
        return _wait_for_wake(proc_dir, conversation, parent)
    finally:
        os.close(fd)


def _wait_for_wake(proc_dir: Path, conversation: str, parent: int) -> int:
    busy = busy_path(proc_dir, conversation)
    inbox_stamp = inbox_stamp_path(conversation)
    child_stamp = child_stamp_path(proc_dir, conversation)
    try:
        started_at_ns = busy.stat().st_mtime_ns
    except OSError:
        started_at_ns = None
    offered_inbox = _offered_stamp(inbox_stamp, started_at_ns)
    offered_children = _offered_stamp(child_stamp, started_at_ns)
    print(
        "Meridian watcher started. It exits when a message or child result is ready for "
        "this session while you are idle."
    )
    sys.stdout.flush()
    while True:
        time.sleep(POLL_SECONDS)
        # The shell ``agy`` started this under is gone: ``agy`` no longer tracks it, so
        # it could wake nobody and would keep the lock.
        if os.getppid() != parent:
            return 0
        if busy.exists():
            continue
        inbox_signature = _stamp_signature(inbox_stamp)
        child_signature = _stamp_signature(child_stamp)
        notices: list[str] = []
        if inbox_signature is not None and inbox_signature != offered_inbox:
            notices.append(
                "A Meridian message arrived for this session. It will arrive in this turn: "
                "act on it."
            )
        if child_signature is not None and child_signature != offered_children:
            notices.append(
                "A Meridian child result was ready for this session. Read any results "
                "delivered in this turn; do not wait for spawns still running."
            )
        if not notices:
            continue
        notices.append(
            f"Then start the watcher again. {start_instructions(proc_dir.name, conversation)}"
        )
        print("\n\n".join(notices))
        sys.stdout.flush()
        return 0


__all__ = ["cannot_watch", "run", "start_instructions", "watch_command", "watcher_running"]
