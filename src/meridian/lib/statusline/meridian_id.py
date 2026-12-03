"""Resolve the chat or spawn ID visible to the statusline process."""

from __future__ import annotations

import json
import os
from collections.abc import Mapping
from pathlib import Path
from typing import cast

from meridian.lib.harness.process_identity import process_parent_and_birth
from meridian.lib.statusline.fast_config import statusline_user_home


def resolve_meridian_id(
    harness: str,
    *,
    conversation_id: str = "",
    env: Mapping[str, str] | None = None,
    user_home: Path | None = None,
    ppid: int | None = None,
) -> str:
    source = os.environ if env is None else env
    direct = source.get("MERIDIAN_CHAT_ID") or source.get("MERIDIAN_SPAWN_ID") or ""
    if direct or harness != "agy":
        return direct

    try:
        root = (user_home or statusline_user_home(env=env)) / "agy"
        if not root.is_dir():
            return ""
    except (OSError, RuntimeError, ValueError):
        return ""
    conversation = conversation_id or source.get("ANTIGRAVITY_CONVERSATION_ID", "")
    pid = ppid or os.getppid()
    for _ in range(6):
        if pid <= 1:
            break
        identity = process_parent_and_birth(pid)
        if identity is None:
            break
        parent, birth = identity
        rows = root / f"{pid}-{birth}" / "rows"
        try:
            if rows.is_dir():
                return _row_id(rows, conversation)
        except OSError:
            return ""
        pid = parent
    return ""


def _row_id(rows: Path, conversation: str) -> str:
    try:
        if conversation:
            # A supplied ID must never name a file outside this process's rows.
            if "/" in conversation or "\x00" in conversation:
                return ""
            row = rows / f"{conversation}.json"
        else:
            row = max(rows.glob("*.json"), key=lambda path: path.stat().st_mtime_ns, default=None)
        if row is None:
            return ""
        value: object = json.loads(row.read_bytes())
    except (OSError, ValueError, RecursionError):
        return ""
    if not isinstance(value, dict):
        return ""
    fields = cast("dict[str, object]", value)
    for key in ("chat_id", "spawn_id"):
        mid = fields.get(key)
        if isinstance(mid, str) and mid:
            return mid
    return ""
