"""Resolve the session identity visible to the statusline process."""

from __future__ import annotations

import json
import os
from collections.abc import Mapping
from pathlib import Path
from typing import NamedTuple, cast

from meridian.lib.harness.agy.process_identity import (
    agy_process_dir,
    agy_row_path,
    agy_rows_dir,
    agy_state_root,
    process_parent_and_birth,
)
from meridian.lib.harness.agy.state import AGENT_ENV, PROJECT_ENV
from meridian.lib.state.user_paths import get_user_home


class StatuslineIdentity(NamedTuple):
    meridian_id: str = ""
    agent: str = ""


def resolve_statusline_identity(
    harness: str,
    *,
    conversation_id: str = "",
    env: Mapping[str, str] | None = None,
    user_home: Path | None = None,
    ppid: int | None = None,
) -> StatuslineIdentity:
    source = os.environ if env is None else env
    if harness == "agy":
        # An interactive agy's row names its own session; the env may be an outer session's.
        row = _agy_row(source, conversation_id, env=env, user_home=user_home, ppid=ppid)
        agent = source.get(AGENT_ENV, "")
        if row is not None:
            return row if row.agent else row._replace(agent=agent)
        if source.get(PROJECT_ENV):
            # Meridian launched this agy; it has no row until its first message.
            return StatuslineIdentity("", agent)
    direct = source.get("MERIDIAN_CHAT_ID") or source.get("MERIDIAN_SPAWN_ID") or ""
    if direct:
        return StatuslineIdentity(direct, source.get("MERIDIAN_SESSION_AGENT", ""))
    return StatuslineIdentity()


def _agy_row(
    source: Mapping[str, str],
    conversation_id: str,
    *,
    env: Mapping[str, str] | None,
    user_home: Path | None,
    ppid: int | None,
) -> StatuslineIdentity | None:
    """The identity in the rows of the agy process above us, or None without one."""

    try:
        root = agy_state_root(user_home or get_user_home(env=env))
        if not root.is_dir():
            return None
    except (OSError, RuntimeError, ValueError):
        return None
    conversation = conversation_id or source.get("ANTIGRAVITY_CONVERSATION_ID", "")
    pid = ppid or os.getppid()
    for _ in range(6):
        if pid <= 1:
            break
        identity = process_parent_and_birth(pid, timeout=0.5)
        if identity is None:
            break
        parent, birth = identity
        proc_dir = agy_process_dir(root, pid, birth)
        try:
            if agy_rows_dir(proc_dir).is_dir():
                return _row_identity(proc_dir, conversation)
        except OSError:
            return StatuslineIdentity()
        pid = parent
    return None


def _row_identity(proc_dir: Path, conversation: str) -> StatuslineIdentity:
    try:
        if conversation:
            # A supplied ID must never name a file outside this process's rows.
            if "/" in conversation or "\x00" in conversation:
                return StatuslineIdentity()
            row = agy_row_path(proc_dir, conversation)
        else:
            row = max(
                agy_rows_dir(proc_dir).glob("*.json"),
                key=lambda path: path.stat().st_mtime_ns,
                default=None,
            )
        if row is None:
            return StatuslineIdentity()
        value: object = json.loads(row.read_bytes())
    except (OSError, ValueError, RecursionError):
        return StatuslineIdentity()
    if not isinstance(value, dict):
        return StatuslineIdentity()
    fields = cast("dict[str, object]", value)
    for key in ("chat_id", "spawn_id"):
        mid = fields.get(key)
        if isinstance(mid, str) and mid:
            agent = fields.get("agent")
            return StatuslineIdentity(mid, agent if isinstance(agent, str) else "")
    return StatuslineIdentity()
