"""Paths and per-process records for the ``agy`` hook and MCP server."""

from __future__ import annotations

import json
import os
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, cast

from meridian.lib.harness.agy.process_identity import (
    agy_process_dir,
    agy_state_root,
    process_parent_and_birth,
)
from meridian.lib.harness.agy.process_identity import agy_row_path as row_path
from meridian.lib.platform import fcntl, get_home_path
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.state.user_paths import get_user_home

if TYPE_CHECKING:
    from meridian.lib.config.models import MeridianConfig

# What the launch sets for the session: the hook reads them from its own
# environment when it registers the conversation and the server writes them onto the row
# (``agy`` has no flag that names either).
AGENT_ENV = "_MERIDIAN_AGY_AGENT"
APPROVAL_ENV = "_MERIDIAN_AGY_APPROVAL"
PROJECT_ENV = "_MERIDIAN_AGY_PROJECT"
RUNNER_ENV = "_MERIDIAN_AGY_RUNNER"
TOOL_TIMEOUT_SECONDS = 180.0
ADOPT_ENV = "_MERIDIAN_AGY_ADOPT"
# The approvals the launch command can set (the non-default ``ApprovalMode`` values); the
# hook runs before every model call and imports no policy module to name them.
PLUGIN_APPROVALS = frozenset({"auto", "never", "yolo"})
CONVERSATION_ID_KEY = "antigravity.google/conversation_id"
ROOT_CONVERSATION_ID_KEY = "antigravity.google/root_conversation_id"


def native_store() -> Path:
    """Where ``agy`` keeps its conversations: ``<store>/<conversation>/.system_generated/``."""

    return get_home_path() / ".gemini" / "antigravity-cli" / "brain"


def delivers_agents(config: MeridianConfig) -> bool:
    """Whether the hook delivers the profile instead of Mars writing ``.agy/agents/``."""

    from meridian.lib.harness.agy.billing_fallback import billing_fallback

    return billing_fallback(config.harness.agy.custom_agent) is not None


def conversation_present(conversation: str, *, unknown: bool = True) -> bool:
    """A TUI drops its presence lock on /clear; unreadable locks use ``unknown``."""

    path = native_store().parent / "presence" / f"{conversation}.lock"
    try:
        fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
    except OSError:
        return unknown
    try:
        fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except BlockingIOError:
        return True
    except OSError:
        return unknown
    finally:
        os.close(fd)
    return False


def user_settings_path() -> Path:
    """``agy``'s own settings file, beside its conversation store."""

    return get_home_path() / ".gemini" / "antigravity-cli" / "settings.json"


def agy_root() -> Path:
    return agy_state_root(get_user_home())


def process_birth(pid: int) -> str | None:
    """Token that tells this ``agy`` process from a later one that reuses its PID.

    ``guard.sh`` derives the same token: field 22 of ``/proc/<pid>/stat`` on Linux, the
    ``ps`` start time with non-alphanumerics as ``_`` elsewhere.
    """

    identity = process_parent_and_birth(pid)
    return identity[1] if identity is not None else None


_PRINT_FLAGS = frozenset({"p", "print", "prompt"})


def runs_print_mode(pid: int) -> bool:
    """Whether this ``agy`` process was started with ``-p``, ``--print`` or ``--prompt``.

    A print-mode ``agy`` runs one turn and exits, but waits first for every non-daemon
    background command, so it must never be asked for the watcher. Its arguments come from
    ``/proc/<pid>/cmdline`` on Linux, ``ps`` elsewhere. ``ps`` joins them with spaces, so on
    macOS an ``-i`` prompt holding a bare ``-p`` word also reads as print mode. Go's flag
    syntax: one or two dashes, an optional ``=value``.
    """

    try:
        args = Path(f"/proc/{pid}/cmdline").read_bytes().decode(errors="replace").split("\0")
    except OSError:
        try:
            args = subprocess.run(
                ["ps", "-o", "args=", "-p", str(pid)],
                capture_output=True,
                text=True,
                timeout=2,
                check=False,
            ).stdout.split()
        except (OSError, subprocess.SubprocessError):
            return False
    for arg in args[1:]:
        if arg == "--":
            break
        name, _, value = arg.lstrip("-").partition("=")
        if arg.startswith("-") and name in _PRINT_FLAGS and value.lower() not in ("false", "0"):
            return True
    return False


def process_dir(pid: int) -> Path | None:
    birth = process_birth(pid)
    return None if birth is None else agy_process_dir(agy_root(), pid, birth)


# ``<pid>-<birth>``, the name ``process_dir`` gives; ``process_birth`` maps to this alphabet.
_PROCESS_NAME = re.compile(r"([0-9]+)-([A-Za-z0-9_]+)")


def process_dir_alive(path: Path) -> bool:
    match = _PROCESS_NAME.fullmatch(path.name)
    return match is not None and process_birth(int(match[1])) == match[2]


def process_dirs(under: Path | None = None) -> list[tuple[Path, bool]]:
    """Every ``agy`` process directory, with whether that process (birth-matched) still runs.

    ``under`` is ``agy_root()`` by default; ``watch_root()`` lists the processes' watch parts.
    """

    found: list[tuple[Path, bool]] = []
    for path in sorted((under or agy_root()).glob("*-*")):
        match = _PROCESS_NAME.fullmatch(path.name)
        if match and path.is_dir():
            found.append((path, process_dir_alive(path)))
    return found


def open_conversations() -> set[str]:
    """Conversations a running ``agy`` process has registered, read fresh on every call."""

    return {
        path.stem
        for proc, alive in process_dirs()
        if alive
        for path in (proc / "requests").glob("*.json")
    }


def request_path(proc_dir: Path, conversation_id: str) -> Path:
    return proc_dir / "requests" / f"{conversation_id}.json"


def briefed_path(proc_dir: Path, conversation_id: str) -> Path:
    """Marks that the hook has dealt with its row's facts; ``guard.sh`` reads it."""

    return proc_dir / "briefed" / conversation_id


def seen_path(proc_dir: Path, conversation_id: str) -> Path:
    """``<offset> <transcript path>``: how far the hook has read this conversation's
    transcript, which ``guard.sh`` scans from for a compaction."""

    return proc_dir / "seen" / conversation_id


def read_seen_offset(proc_dir: Path, conversation_id: str) -> int | None:
    try:
        return int(seen_path(proc_dir, conversation_id).read_text().split(" ", 1)[0])
    except (OSError, ValueError):
        return None


def write_seen(proc_dir: Path, conversation_id: str, offset: int, transcript: str | None) -> None:
    atomic_write_text(
        seen_path(proc_dir, conversation_id),
        f"{offset} {transcript or ''}",
        durable=False,
        permissions=PRIVATE_FILE_MODE,
    )


def watch_root() -> Path:
    """The one part of ``agy_root()`` that ``agy``'s terminal sandbox can read.

    ``user_settings.py`` grants ``read_file`` on it so the watcher can run in the sandbox.
    It holds only the content-hashed watcher script and what the watcher reads: per ``agy``
    process, the watch locks and busy marks and child-result stamps; per conversation, the
    inbox stamp. Never put message text, a sender, a request or anything secret in it: every
    sandboxed command of every ``agy`` session can read and list it.
    """

    return agy_root() / "watch"


def process_watch_dir(proc_dir: Path) -> Path:
    """The process directory's part in ``watch_root()``, under the same name."""

    return watch_root() / proc_dir.name


def busy_path(proc_dir: Path, conversation_id: str) -> Path:
    """Empty file: a turn of this conversation is running. ``guard.sh`` creates it on every
    ``PreInvocation``; the ``Stop`` hook removes it when the turn ends, and the idle sensor
    when an Esc left it behind (``release_busy``)."""

    return process_watch_dir(proc_dir) / "busy" / conversation_id


def busy_since(proc_dir: Path, conversation_id: str) -> int | None:
    """When the busy mark was last touched (ns), None when there is none."""

    try:
        return busy_path(proc_dir, conversation_id).stat().st_mtime_ns
    except OSError:
        return None


def release_busy(proc_dir: Path, conversation_id: str, touched: int) -> bool:
    """Remove the mark last touched at ``touched``; False when a new turn has touched it since.

    ``guard.sh`` can touch it at any moment and takes no lock, so the mark is moved aside, then
    checked, and put back if it is a new turn's.
    """

    path = busy_path(proc_dir, conversation_id)
    aside = path.with_name(f".{path.name}")
    try:
        if path.stat().st_mtime_ns != touched:
            return False
        path.replace(aside)
        if aside.stat().st_mtime_ns != touched:
            aside.replace(path)
            return False
        aside.unlink()
    except OSError:
        return False
    return True


def stopped_path(proc_dir: Path, conversation_id: str) -> Path:
    """Marks that the person stopped this conversation's last turn with Esc, holding that turn's
    last step index. The hook tells the model when a wake then starts a turn; a typed prompt,
    ``/compact``, or the next ``Stop`` removes it."""

    return proc_dir / "stopped" / conversation_id


def mark_stopped(
    proc_dir: Path, conversation_id: str, last_step: int | None = None
) -> None:
    atomic_write_text(
        stopped_path(proc_dir, conversation_id),
        "" if last_step is None else str(last_step),
        durable=False,
        permissions=PRIVATE_FILE_MODE,
    )


def read_stopped_step(proc_dir: Path, conversation_id: str) -> int | None:
    try:
        return int(stopped_path(proc_dir, conversation_id).read_text().strip())
    except (OSError, ValueError):
        return None


def ask_backoff_path(proc_dir: Path, conversation_id: str) -> Path:
    """``<missed asks> <turn ends left to skip>``: how far the ``Stop`` hook has backed off
    asking this conversation for a watcher. Absent or unreadable means not backed off."""

    return proc_dir / "backoff" / conversation_id


def watch_lock_path(proc_dir: Path, conversation_id: str) -> Path:
    """Empty file a running watcher holds an ``flock`` on; the lock is the fact, not the file."""

    return process_watch_dir(proc_dir) / f"{conversation_id}.lock"


def inbox_path(conversation_id: str) -> Path:
    return agy_root() / "inbox" / f"{conversation_id}.jsonl"


def inbox_stamp_path(conversation_id: str) -> Path:
    """Empty file that exists exactly while the conversation's inbox holds entries, replaced
    (a new inode) on every change to it: the watcher's view of the inbox, which it can't read."""

    return watch_root() / "stamps" / conversation_id


def child_stamp_path(proc_dir: Path, conversation_id: str) -> Path:
    """Empty wake signal; the reports themselves never enter the watch subtree."""

    return process_watch_dir(proc_dir) / "children" / conversation_id


def inflight_path(conversation_id: str) -> Path:
    return agy_root() / "inflight" / f"{conversation_id}.jsonl"


def injections_path(proc_dir: Path, conversation_id: str) -> Path:
    """Append-only journal of Meridian's idle-relevant injections into ``conversation_id``."""

    return proc_dir / "injections" / f"{conversation_id}.jsonl"


def sensor_state_path(proc_dir: Path, conversation_id: str) -> Path:
    """Persisted transcript/injection cursors and active-stretch flag for ``AgyIdleSensor``."""

    return proc_dir / "sensor" / f"{conversation_id}.json"


@dataclass(frozen=True)
class SensorState:
    offset: int
    injections_offset: int
    armed: bool
    released_row: int | None = None


def read_sensor_state(proc_dir: Path, conversation_id: str) -> SensorState | None:
    doc = read_json(sensor_state_path(proc_dir, conversation_id))
    if doc is None or doc.get("v") != 1:
        return None
    offset = doc.get("offset")
    injections_offset = doc.get("injections_offset")
    armed = doc.get("armed")
    if (
        type(offset) is not int
        or offset < 0
        or type(injections_offset) is not int
        or injections_offset < 0
        or not isinstance(armed, bool)
    ):
        return None
    raw_released = doc.get("released_row")
    released_row = raw_released if type(raw_released) is int and raw_released >= 0 else None
    return SensorState(
        offset=offset,
        injections_offset=injections_offset,
        armed=armed,
        released_row=released_row,
    )


def write_sensor_state(proc_dir: Path, conversation_id: str, state: SensorState) -> None:
    doc: dict[str, Any] = {
        "v": 1,
        "offset": state.offset,
        "injections_offset": state.injections_offset,
        "armed": state.armed,
    }
    if state.released_row is not None:
        doc["released_row"] = state.released_row
    write_private_json(sensor_state_path(proc_dir, conversation_id), doc)


def write_private_json(path: Path, doc: dict[str, Any]) -> None:
    atomic_write_text(
        path, json.dumps(doc, separators=(",", ":")), durable=False, permissions=PRIVATE_FILE_MODE
    )


def read_json(path: Path) -> dict[str, Any] | None:
    try:
        doc: object = json.loads(path.read_text())
    except (OSError, ValueError):
        return None
    return cast("dict[str, Any]", doc) if isinstance(doc, dict) else None


def _is_safe_id(value: str) -> bool:
    """Conversation IDs become file names; reject anything that could leave the directory."""

    return bool(value) and re.fullmatch(r"[A-Za-z0-9._-]+", value) is not None and value != ".."


def is_safe_id(value: object) -> bool:
    return isinstance(value, str) and _is_safe_id(value)


def format_adopt_handle(spawn_id: str, launcher_pid: int | None = None) -> str:
    """Encode ``spawn_id`` with the launcher's PID and birth token for ``ADOPT_ENV``."""

    pid = os.getpid() if launcher_pid is None else launcher_pid
    birth = process_birth(pid)
    return spawn_id if birth is None else f"{spawn_id}:{pid}:{birth}"


def resolve_adopt_spawn_id(raw: str | None, agy_pid: int) -> str | None:
    """The spawn ID ``ADOPT_ENV`` hands to ``agy_pid``; ``None`` unless it is the launched agy.

    Only the launcher's direct child adopts: a nested ``agy`` also has the launcher among its
    ancestors, so walking further up would let it claim the parent's row. A plain spawn ID
    (an older launcher) is adopted unchecked.
    """

    if not raw:
        return None
    if ":" not in raw:
        return raw if is_safe_id(raw) else None
    parts = raw.split(":")
    if len(parts) != 3:
        return None
    spawn_id, pid_text, launcher_birth = parts
    if not is_safe_id(spawn_id) or not launcher_birth:
        return None
    try:
        launcher_pid = int(pid_text)
    except ValueError:
        return None
    if launcher_pid <= 0:
        return None
    identity = process_parent_and_birth(agy_pid)
    if identity is None:
        return None
    parent_pid, _ = identity
    if parent_pid != launcher_pid or process_birth(parent_pid) != launcher_birth:
        return None
    return spawn_id


__all__ = [
    "ADOPT_ENV",
    "AGENT_ENV",
    "APPROVAL_ENV",
    "CONVERSATION_ID_KEY",
    "PLUGIN_APPROVALS",
    "PROJECT_ENV",
    "ROOT_CONVERSATION_ID_KEY",
    "RUNNER_ENV",
    "TOOL_TIMEOUT_SECONDS",
    "SensorState",
    "agy_root",
    "ask_backoff_path",
    "briefed_path",
    "busy_path",
    "busy_since",
    "child_stamp_path",
    "conversation_present",
    "delivers_agents",
    "format_adopt_handle",
    "inbox_path",
    "inbox_stamp_path",
    "inflight_path",
    "injections_path",
    "is_safe_id",
    "mark_stopped",
    "native_store",
    "open_conversations",
    "process_birth",
    "process_dir",
    "process_dir_alive",
    "process_dirs",
    "process_watch_dir",
    "read_json",
    "read_seen_offset",
    "read_sensor_state",
    "read_stopped_step",
    "release_busy",
    "request_path",
    "resolve_adopt_spawn_id",
    "row_path",
    "seen_path",
    "sensor_state_path",
    "stopped_path",
    "watch_lock_path",
    "watch_root",
    "write_private_json",
    "write_seen",
    "write_sensor_state",
]
