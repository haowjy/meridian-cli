"""Which agent an ``agy`` conversation runs as: the one answer its guidance, its spawn access and
its row all use.

A conversation keeps the agent it started with: ``agy`` ignores ``--agent`` on a resumed one. So
what Meridian recorded for its chat decides, even when that is no agent, whatever the process that
reopens it names. The process names the agent only of a conversation with no record.

The profile is the one recorded, as a launched session's is. Where none was recorded or its policy
can't be read, it is what Mars gives for the agent today, which adoption then records
(``holds.py``).
"""

from __future__ import annotations

import logging
from dataclasses import dataclass
from functools import cached_property
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from meridian.lib.catalog.agent import AgentProfile
    from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot

logger = logging.getLogger(__name__)


@dataclass(frozen=True)
class ConversationAgent:
    project_root: Path
    runtime_root: Path
    name: str | None
    # The spawn whose launch settings the conversation has: its chat's, else the
    # ``meridian agy`` launch about to adopt it.
    spawn_id: str | None = None
    policy: LaunchPolicySnapshot | None = None

    @cached_property
    def profile(self) -> AgentProfile | None:
        """None with a name: nothing is recorded and Mars could not resolve it."""

        from meridian.lib.launch.policy_snapshot import recorded_agent_profile
        from meridian.lib.ops.mars import mars_agent_view

        if self.name is None:
            return None
        recorded = recorded_agent_profile(self.policy)
        if recorded is not None and self.is_named(recorded.name):
            return recorded
        try:
            return mars_agent_view(self.project_root, self.name).profile
        except (OSError, ValueError) as exc:
            logger.warning("agy agent %r has no profile, so it may not spawn: %s", self.name, exc)
            return None

    def is_named(self, name: str | None) -> bool:
        return (self.name or "").casefold() == (name or "").casefold()


def conversation_agent(
    project_root: Path, runtime_root: Path, conversation: str, request: dict[str, Any]
) -> ConversationAgent:
    from meridian.lib.harness.agy.state import is_safe_id
    from meridian.lib.state import session_store, spawn_store

    chats = session_store.native_chats(runtime_root, conversation)
    # A conversation bound to several chats is refused at adoption, so it runs nothing.
    record = session_store.chat_record(runtime_root, chats[0]) if len(chats) == 1 else None
    if record is not None:
        policy = session_store.get_session_launch_policy_snapshot(runtime_root, record)
        name = record.agent or (policy.agent if policy is not None else None)
        return ConversationAgent(project_root, runtime_root, name or None, record.spawn_id, policy)

    name = str(request.get("agent") or "") or None
    launch = request.get("adopt_spawn_id")
    row = (
        spawn_store.get_spawn(runtime_root, launch)
        if isinstance(launch, str) and is_safe_id(launch)
        else None
    )
    if row is None:
        return ConversationAgent(project_root, runtime_root, name)
    policy = spawn_store.get_spawn_launch_policy_snapshot(runtime_root, row)
    return ConversationAgent(project_root, runtime_root, name or row.agent or None, row.id, policy)
