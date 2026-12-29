"""The Meridian guidance an ``agy`` session gets from its hook, built by the launch builders.

Interactive agy has no system-prompt channel, so its hook delivers the static block
on the call that registers the conversation, and the session's own facts
(chat ID, links) once the server holds its row. Imports are local: only a hook that has
something to say pays for the launch stack.

The static part offers agents as every launch does (``resolve_spawn_access``): from the
conversation's profile (``profile.py``) and ``spawn.builtin_agents``.
"""

from __future__ import annotations

from contextlib import suppress
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from meridian.lib.harness.adapter import RunPromptPolicy
    from meridian.lib.harness.agy.profile import ConversationAgent
    from meridian.lib.launch.policies import SpawnOffer

# Heading the static guidance always carries, from ``build_capabilities_prompt``.
STATIC_HEADING = "# Meridian capabilities"


def run_prompt_policy() -> RunPromptPolicy:
    from meridian.lib.harness.adapter import RunPromptPolicy

    return RunPromptPolicy(
        meridian_tool_name="mcp_meridian_meridian",
        meridian_wait_in_shell=False,
        meridian_shell_env=False,
        primary_waiting_line=(
            "- Start the watcher as a daemon when Meridian asks. It wakes you when child "
            "results are ready, so end your turn while spawns run, and acknowledge the results "
            "as instructed on the next turn. Do not block on `meridian spawn wait`."
        ),
        meridian_tool_note=(
            "If `mcp_meridian_meridian` is missing, use `call_mcp_tool` on "
            "`meridian/meridian` with the same `args`; do not use `BypassSandbox`."
        ),
    )


def _project_root(cwd: Path) -> Path:
    from meridian.lib.config.project_root import resolve_project_root_resolution

    return resolve_project_root_resolution(execution_cwd=cwd, ignore_env=True).project_root


def _spawn_offer(project_root: Path, agent: ConversationAgent) -> SpawnOffer | None:
    from meridian.lib.config.loader import load_config
    from meridian.lib.launch.policies import resolve_spawn_access

    # A broken meridian.toml falls back to the default: the session that has to fix it still
    # gets Meridian's guidance.
    builtin_agents = True
    with suppress(ValueError, OSError):
        builtin_agents = load_config(project_root).builtin_agents
    return resolve_spawn_access(
        agent.profile,
        agent=agent.name,
        kind="primary",
        builtin_agents=builtin_agents,
        bundle_subagents=agent.policy.subagents if agent.policy is not None else (),
    ).offer


def conversation(cwd: Path, conversation_id: str, request: dict[str, Any]) -> ConversationAgent:
    from meridian.lib.harness.agy.profile import conversation_agent
    from meridian.lib.ops.runtime import resolve_runtime_root

    project_root = _project_root(cwd)
    return conversation_agent(
        project_root, resolve_runtime_root(project_root), conversation_id, request
    )


def static_guidance(agent: ConversationAgent) -> str:
    """Skills index, capabilities without per-session IDs, spawn rules and prompting."""

    from meridian.lib.launch.composition import (
        render_guidance_blocks,
        replace_capabilities_block,
    )
    from meridian.lib.launch.spawn_guidance import (
        build_capabilities_prompt,
        build_guidance_blocks,
    )

    project_root = agent.project_root
    policy = run_prompt_policy()
    offer = _spawn_offer(project_root, agent)
    capabilities = build_capabilities_prompt(
        offer=offer,
        project_root=project_root,
        control_root=project_root,
        session_facts_follow=True,
        standing_context=agent.profile is None or agent.profile.standing_context,
        policy=policy,
    )
    blocks = replace_capabilities_block(
        build_guidance_blocks(
            has_agent=agent.name is not None,
            offer=offer,
            lead=True,
            loaded_skills=frozenset(),
            excluded_skills=frozenset({"prompt-authoring__meridian", "handoff__meridian"}),
            kind="primary",
            policy=policy,
        ),
        new_content=capabilities,
    )
    return render_guidance_blocks(blocks)


def session_facts(row: dict[str, str]) -> str:
    """The spawn ID, chat ID and links of a row the server holds (``holds.py``)."""

    from meridian.lib.launch.session_links import session_task_link_path, session_work_link_path
    from meridian.lib.launch.spawn_guidance import build_session_facts_prompt

    runtime_root = Path(row["runtime_root"])
    chat_id = row["chat_id"]
    return build_session_facts_prompt(
        spawn_id=row["spawn_id"],
        chat_id=chat_id,
        project_root=Path(row["project_root"]),
        work_link=session_work_link_path(runtime_root, chat_id),
        task_link=session_task_link_path(runtime_root, chat_id),
    )


def append_instructions(
    agent: ConversationAgent, *, row: dict[str, Any] | None, launch_spawn_id: str | None
) -> str:
    """The instructions recorded for the conversation, or for the launch it belongs to.

    Checks the conversation's own row and chat first, then ``launch_spawn_id``: the row of the
    ``meridian agy`` that started this process, whose text a ``/new`` conversation also gets. That
    text is for the launch's agent, so a conversation that runs as another one doesn't get it.
    Stops at the first snapshot that recorded ``append_instructions`` (even an empty tuple).
    """

    from meridian.lib.launch.composition import snapshot_append_instructions
    from meridian.lib.state.spawn_store import get_spawn, get_spawn_launch_policy_snapshot

    own = (str(row["spawn_id"]) if row is not None else None, agent.spawn_id)
    for spawn_id in dict.fromkeys((*own, launch_spawn_id)):
        record = get_spawn(agent.runtime_root, spawn_id) if spawn_id else None
        if record is None or (spawn_id not in own and not agent.is_named(record.agent)):
            continue
        snapshot = get_spawn_launch_policy_snapshot(agent.runtime_root, record)
        if snapshot is not None and snapshot.append_instructions is not None:
            return snapshot_append_instructions(snapshot)
    return ""
