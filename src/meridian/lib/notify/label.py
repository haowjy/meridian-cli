from __future__ import annotations

import os
import sqlite3
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.notify.notice import SessionLabel
from meridian.lib.platform.mux import MuxTerminal, current_mux_terminal, with_name

if TYPE_CHECKING:
    from meridian.lib.state.spawn.model import SpawnRecord

MuxNamer = Callable[[MuxTerminal | None], MuxTerminal | None]


def _clean(value: str | None) -> str | None:
    if value is None:
        return None
    normalized = value.strip()
    return normalized or None


_MAX_ANCESTRY = 32


def _primary_of(runtime_root: Path, spawn_id: str) -> SpawnRecord | None:

    from meridian.lib.state import spawn_store

    seen: set[str] = set()
    current: str | None = spawn_id
    while current and current not in seen and len(seen) < _MAX_ANCESTRY:
        seen.add(current)
        row = spawn_store.get_spawn(runtime_root, current)
        if row is None:
            return None
        if row.kind == "primary":
            return row
        current = row.parent_id
    return None


def build_session_label(
    *,
    environ: Mapping[str, str] | None = None,
    cwd: Path | None = None,
    name_mux_terminal: MuxNamer = with_name,
) -> SessionLabel:
    """Name the primary session a notification belongs to.

    A spawn inherits its primary's mux terminal through the environment; its agent, harness
    and work come from the primary's spawn record and current session, and the
    spawn itself is named as the child. Unreadable state falls back to the
    launch environment, so a notification never fails on it.
    """
    env = os.environ if environ is None else environ
    working_directory = Path.cwd() if cwd is None else cwd
    term = name_mux_terminal(current_mux_terminal(env))
    terminal_name = _clean(term.session) if term is not None else None
    terminal_kind = term.kind if terminal_name is not None and term is not None else None
    tmux_session = terminal_name if terminal_kind == "tmux" else None
    project_path = _clean(env.get("MERIDIAN_PROJECT_DIR"))
    project_root = Path(project_path) if project_path else working_directory
    agent = _clean(env.get("MERIDIAN_SESSION_AGENT"))
    harness = _clean(env.get("_MERIDIAN_HARNESS"))
    # The launch value stands only where no state can be read; a readable state decides.
    work_id = _clean(env.get("MERIDIAN_ACTIVE_WORK_ID"))
    child_spawn_id: str | None = None
    child_agent: str | None = None
    child_harness: str | None = None
    # State modules load lazily: the label is built on `meridian notify` startup.
    from meridian.lib.ops.work_attachment import resolve_active_work_id
    from meridian.lib.state.history_index import HistoryIndexIncomplete
    from meridian.lib.state.paths import resolve_project_runtime_root_or_none
    from meridian.lib.state.project_identity import ProjectNames, resolve_project_identity

    project_id: str | None = None
    try:
        project_id = resolve_project_identity(project_root).id
        runtime_root = resolve_project_runtime_root_or_none(project_root)
        spawn_id = _clean(env.get("MERIDIAN_SPAWN_ID"))
        if runtime_root is not None:
            primary = _primary_of(runtime_root, spawn_id) if spawn_id else None
            if primary is not None and primary.id != spawn_id:
                child_spawn_id, child_agent, child_harness = spawn_id, agent, harness
                agent, harness = primary.agent, primary.harness
                work_id = resolve_active_work_id(
                    project_root,
                    runtime_root,
                    chat_id=primary.continue_chat_id,
                )
            else:
                work_id = resolve_active_work_id(project_root, runtime_root, environ=env)
    except (OSError, ValueError, HistoryIndexIncomplete, sqlite3.Error):
        pass
    return SessionLabel(
        terminal_kind=terminal_kind,
        terminal_name=terminal_name,
        tmux_session=tmux_session,
        project=ProjectNames().of(project_id, project_root),
        work_id=work_id,
        agent=agent,
        harness=harness,
        child_spawn_id=child_spawn_id,
        child_agent=child_agent,
        child_harness=child_harness,
    )


__all__ = ["build_session_label"]
