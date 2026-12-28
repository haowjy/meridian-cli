"""The agent profile an ``agy`` conversation runs as, for its guidance and its spawn access.

A conversation keeps the profile Meridian recorded when it started, as a launched session does,
whatever the config says now. One with no record gets what Mars gives for its agent today, which
the server then records when it adopts the conversation (``holds.py``).
"""

from __future__ import annotations

import logging
from pathlib import Path
from typing import TYPE_CHECKING, Any, NamedTuple

if TYPE_CHECKING:
    from meridian.lib.catalog.agent import AgentProfile
    from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot

logger = logging.getLogger(__name__)


class ConversationAgent(NamedTuple):
    name: str | None
    # None with a name: nothing is recorded and Mars could not resolve it.
    profile: AgentProfile | None


def conversation_agent(
    project_root: Path, runtime_root: Path, conversation: str, request: dict[str, Any]
) -> ConversationAgent:
    from meridian.lib.launch.policy_snapshot import recorded_agent_profile
    from meridian.lib.ops.mars import mars_agent_view

    snapshot = _recorded_policy(runtime_root, conversation, request)
    # A plain `agy` reopening the conversation names no agent, but the conversation keeps its own.
    name = str(request.get("agent") or "") or (snapshot.agent if snapshot is not None else None)
    if not name:
        return ConversationAgent(None, None)
    profile = recorded_agent_profile(snapshot)
    if profile is not None and profile.name.casefold() == name.casefold():
        return ConversationAgent(name, profile)
    try:
        return ConversationAgent(name, mars_agent_view(project_root, name).profile)
    except (OSError, ValueError) as exc:
        logger.warning("agy agent %r has no profile, so it may not spawn: %s", name, exc)
        return ConversationAgent(name, None)


def _recorded_policy(
    runtime_root: Path, conversation: str, request: dict[str, Any]
) -> LaunchPolicySnapshot | None:
    """The policy of the chat the conversation belongs to, else of the ``meridian agy`` launch
    that is about to adopt it."""

    from meridian.lib.harness.agy.state import is_safe_id
    from meridian.lib.state import session_store, spawn_store

    chats = session_store.native_chats(runtime_root, conversation)
    if len(chats) == 1:
        record = session_store.chat_record(runtime_root, chats[0])
        if record is not None:
            return session_store.get_session_launch_policy_snapshot(runtime_root, record)
    launch = request.get("adopt_spawn_id")
    if isinstance(launch, str) and is_safe_id(launch):
        row = spawn_store.get_spawn(runtime_root, launch)
        if row is not None:
            return spawn_store.get_spawn_launch_policy_snapshot(runtime_root, row)
    return None
