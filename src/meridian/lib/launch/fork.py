from __future__ import annotations

from collections.abc import Sequence
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.launch.request import SessionRequest
from meridian.lib.state import spawn_store
from meridian.lib.state.session_identity import chat_owner_spawn

if TYPE_CHECKING:
    from pydantic import JsonValue

FORK_FRESH_NOTE = "Using --fork-fresh because -a, -m, or --skills was set."


def resolve_fork_fresh(
    *,
    fork_fresh: bool,
    agent: str | None = None,
    agent_opt_out: bool = False,
    model: str | None = None,
    skills: Sequence[str] = (),
) -> tuple[bool, str | None]:
    """Return ``(is_fresh, note)`` for a fork launch.

    Setting ``-a`` (including ``-a ""``), ``-m``, or ``--skills`` on ``--fork``
    upgrades it to ``--fork-fresh`` with a note; an explicit ``--fork-fresh``
    needs no note.
    """
    if fork_fresh:
        return True, None
    if agent is not None or agent_opt_out or bool((model or "").strip()) or bool(skills):
        return True, FORK_FRESH_NOTE
    return False, None


def fork_usage_seed(runtime_root: Path, session: SessionRequest) -> dict[str, JsonValue] | None:
    # Claude and Codex fork usage includes the source session's cumulative usage.
    source_session_id = session.requested_harness_session_id
    if not session.continue_fork or not session.forked_from_chat_id or not source_session_id:
        return None
    owner_id = chat_owner_spawn(runtime_root, session.forked_from_chat_id)
    source = spawn_store.get_spawn(runtime_root, str(owner_id)) if owner_id is not None else None
    if source is None or source.harness_session_id != source_session_id:
        return None
    terminal_total = source.terminal.harness_cumulative if source.terminal is not None else None
    return terminal_total or source.prior_usage.harness_cumulative


def missing_fork_agent_error(
    *, cause: Exception, agent: str, source_ref: str, command: str
) -> FileNotFoundError:
    """Error for a ``--fork`` whose source agent profile is unavailable, naming the alternative."""
    return FileNotFoundError(
        f"{cause}\nSession '{source_ref}' ran as agent '{agent}', and --fork keeps the "
        f"session's agent. Fork it with another agent: {command} --fork-fresh "
        f"{source_ref} -a <agent>"
    )


__all__ = [
    "FORK_FRESH_NOTE",
    "fork_usage_seed",
    "missing_fork_agent_error",
    "resolve_fork_fresh",
]
