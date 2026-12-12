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
from meridian.lib.harness.agy.state import AGENT_ENV
from meridian.lib.state.user_paths import get_user_home


class StatuslineIdentity(NamedTuple):
    meridian_id: str = ""
    agent: str = ""
    work_id: str = ""


def _is_safe_segment(value: str) -> bool:
    return (
        bool(value)
        and "/" not in value
        and "\\" not in value
        and ".." not in value
        and "\x00" not in value
    )


def _claude_work_id(source: Mapping[str, str], *, user_home: Path | None) -> str:
    override = source.get("_MERIDIAN_RUNTIME_DIR", "").strip()
    project_dir = source.get("MERIDIAN_PROJECT_DIR", "").strip()
    project_id = source.get("MERIDIAN_PROJECT_ID", "").strip()
    runtime_root: Path | None = None
    # Fast path: MERIDIAN_PROJECT_ID avoids importing meridian.lib.state (~138 ms) on
    # every statusline repaint when _MERIDIAN_RUNTIME_DIR is unset.
    if (
        not override
        and project_id
        and "\x00" not in project_id
        and not Path(project_id).is_absolute()
        and ".." not in Path(project_id).parts
    ):
        runtime_root = (user_home or get_user_home(env=source)) / "projects" / project_id
    else:
        from meridian.lib.state.runtime_root import environment_runtime_root

        runtime_root = environment_runtime_root(
            Path(project_dir) if project_dir else None,
            source,
        )
    if runtime_root is None:
        return ""

    chat_id = source.get("MERIDIAN_CHAT_ID", "").strip()
    spawn_id = source.get("MERIDIAN_SPAWN_ID", "").strip()
    if spawn_id and _is_safe_segment(spawn_id):
        try:
            raw: object = json.loads(
                (runtime_root / "spawns" / spawn_id / "state.json").read_bytes()
            )
        except (OSError, ValueError, RecursionError):
            raw = None
        if isinstance(raw, dict):
            state_chat = cast("dict[str, object]", raw).get("chat_id")
            if isinstance(state_chat, str) and state_chat.strip():
                chat_id = state_chat.strip()
    if not _is_safe_segment(chat_id):
        return ""
    from meridian.lib.state.session_link_paths import session_work_id

    return session_work_id(runtime_root, chat_id) or ""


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
        # Meridian binds no session IDs into an interactive agy's env, so any there are an
        # outer session's. Its row appears at the first message; until then only the agent
        # the launch named is known.
        row = _agy_row(source, conversation_id, env=env, user_home=user_home, ppid=ppid)
        return row if row.agent else row._replace(agent=source.get(AGENT_ENV, ""))
    direct = source.get("MERIDIAN_CHAT_ID") or source.get("MERIDIAN_SPAWN_ID") or ""
    if direct:
        return StatuslineIdentity(
            direct,
            source.get("MERIDIAN_SESSION_AGENT", ""),
            _claude_work_id(source, user_home=user_home),
        )
    return StatuslineIdentity()


def _agy_row(
    source: Mapping[str, str],
    conversation_id: str,
    *,
    env: Mapping[str, str] | None,
    user_home: Path | None,
    ppid: int | None,
) -> StatuslineIdentity:
    """The identity in the rows of the agy process above us, empty without one."""

    try:
        root = agy_state_root(user_home or get_user_home(env=env))
        if not root.is_dir():
            return StatuslineIdentity()
    except (OSError, RuntimeError, ValueError):
        return StatuslineIdentity()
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
    return StatuslineIdentity()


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
            work_id = ""
            runtime_root = fields.get("runtime_root")
            chat_id = fields.get("chat_id")
            if (
                isinstance(runtime_root, str)
                and runtime_root
                and isinstance(chat_id, str)
                and _is_safe_segment(chat_id)
            ):
                from meridian.lib.state.session_link_paths import session_work_id

                work_id = session_work_id(Path(runtime_root), chat_id) or ""
            return StatuslineIdentity(mid, agent if isinstance(agent, str) else "", work_id)
    return StatuslineIdentity()
