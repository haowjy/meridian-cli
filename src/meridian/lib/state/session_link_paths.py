"""Pure path and symlink-reader helpers for per-execution ``sessions/<chat>/{work,task}`` links."""

from __future__ import annotations

import os
from pathlib import Path

_SESSIONS_DIR = "sessions"
_WORK_LINK = "work"
_TASK_LINK = "task"
_WORK_ITEMS_DIR = "work-items"


def _link_path(runtime_root: Path, chat_id: str, name: str) -> Path:
    return runtime_root / _SESSIONS_DIR / chat_id.strip() / name


def session_work_link_path(runtime_root: Path, chat_id: str) -> Path:
    return _link_path(runtime_root, chat_id, _WORK_LINK)


def session_task_link_path(runtime_root: Path, chat_id: str) -> Path:
    return _link_path(runtime_root, chat_id, _TASK_LINK)


def session_work_id(runtime_root: Path, chat_id: str) -> str | None:
    """Return the work item ID that *chat_id*'s work link points to, or ``None``.

    Reads only the ``sessions/<chat>/work`` symlink and checks that its target
    still exists, avoiding the session journal and SQLite index.
    """

    normalized = chat_id.strip()
    if not normalized:
        return None
    link = session_work_link_path(runtime_root, normalized)
    try:
        target = Path(os.readlink(link))
    except OSError:
        return None
    if target.name != _WORK_LINK or target.parent.parent.name != _WORK_ITEMS_DIR:
        return None
    if not link.exists():
        return None
    return target.parent.name or None
