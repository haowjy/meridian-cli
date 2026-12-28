"""The Meridian guidance an ``agy`` session gets from its hook, built by the launch builders.

Interactive agy has no system-prompt channel, so its hook delivers the static block
on the call that registers the conversation, and the session's own facts
(chat ID, links) once the server holds its row. Imports are local: only a hook that has
something to say pays for the launch stack.

The static part offers agents as every launch does (``resolve_spawn_access``): from the
conversation's profile, when the hook knows its name, and ``spawn.builtin_agents``.
"""

from __future__ import annotations

from contextlib import suppress
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from meridian.lib.catalog.agent import AgentProfile
    from meridian.lib.harness.adapter import RunPromptPolicy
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
            "- Start the watcher as a daemon when the Stop hook asks, then end your turn. "
            "It wakes you when child results are ready. Acknowledge them as instructed "
            "on the next turn. Do not block on `meridian spawn wait`."
        ),
        meridian_tool_note=(
            "If `mcp_meridian_meridian` is missing, use `call_mcp_tool` on "
            "`meridian/meridian` with the same `args`; do not use `BypassSandbox`."
        ),
    )


def _project_root(cwd: Path) -> Path:
    from meridian.lib.config.project_root import resolve_project_root_resolution

    return resolve_project_root_resolution(execution_cwd=cwd, ignore_env=True).project_root


def _profile(project_root: Path, agent: str | None) -> AgentProfile | None:
    from meridian.lib.catalog.agent import parse_agent_profile
    from meridian.lib.ops.mars import mars_resolve_agent

    if agent is None:
        return None
    # A broken mars.toml falls back to the defaults: the session that has to fix it still
    # gets Meridian's guidance.
    with suppress(ValueError, OSError):
        return parse_agent_profile(mars_resolve_agent(project_root, agent))
    return None


def _spawn_offer(project_root: Path, profile: AgentProfile | None) -> SpawnOffer | None:
    from meridian.lib.config.loader import load_config
    from meridian.lib.launch.policies import resolve_spawn_access

    builtin_agents = True
    with suppress(ValueError, OSError):
        builtin_agents = load_config(project_root).builtin_agents
    return resolve_spawn_access(profile, kind="primary", builtin_agents=builtin_agents).offer


def static_guidance(cwd: Path, agent: str | None) -> str:
    """Skills index, capabilities without per-session IDs, spawn rules and prompting."""

    from meridian.lib.launch.composition import (
        render_guidance_blocks,
        replace_capabilities_block,
    )
    from meridian.lib.launch.spawn_guidance import (
        build_capabilities_prompt,
        build_guidance_blocks,
    )

    project_root = _project_root(cwd)
    policy = run_prompt_policy()
    profile = _profile(project_root, agent)
    offer = _spawn_offer(project_root, profile)
    capabilities = build_capabilities_prompt(
        offer=offer,
        project_root=project_root,
        control_root=project_root,
        task_dir=project_root,
        session_facts_follow=True,
        standing_context=profile is None or profile.standing_context,
        policy=policy,
    )
    blocks = replace_capabilities_block(
        build_guidance_blocks(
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
    cwd: Path,
    *,
    row: dict[str, Any] | None,
    request: dict[str, Any] | None,
    launch_spawn_id: str | None = None,
) -> str:
    """Per-model and per-agent instructions stored on this session's launch snapshot.

    Checks the conversation's own row first, then ``request["adopt_spawn_id"]``, then
    ``launch_spawn_id`` (the ``meridian agy`` launcher's row, so ``/new`` conversations in
    the same ``agy`` process also receive the launch's instructions). Stops at the first
    snapshot that explicitly recorded ``append_instructions`` (including an empty tuple).
    """

    from meridian.lib.launch.composition import snapshot_append_instructions
    from meridian.lib.ops.runtime import resolve_runtime_root
    from meridian.lib.state.spawn_store import get_spawn, get_spawn_launch_policy_snapshot

    candidates: list[tuple[str, Path | None]] = []
    if row is not None:
        raw_spawn_id = row.get("spawn_id")
        raw_runtime_root = row.get("runtime_root")
        row_runtime = (
            Path(raw_runtime_root)
            if isinstance(raw_runtime_root, str) and raw_runtime_root.strip()
            else None
        )
        if isinstance(raw_spawn_id, str) and raw_spawn_id.strip():
            candidates.append((raw_spawn_id.strip(), row_runtime))
    if request is not None:
        raw_adopt = request.get("adopt_spawn_id")
        if isinstance(raw_adopt, str) and raw_adopt.strip():
            candidates.append((raw_adopt.strip(), None))
    if isinstance(launch_spawn_id, str) and launch_spawn_id.strip():
        candidates.append((launch_spawn_id.strip(), None))
    if not candidates:
        return ""

    default_runtime: Path | None = None
    seen: set[str] = set()
    for spawn_id, candidate_runtime in candidates:
        if spawn_id in seen:
            continue
        seen.add(spawn_id)
        if candidate_runtime is None:
            if default_runtime is None:
                default_runtime = resolve_runtime_root(_project_root(cwd))
            candidate_runtime = default_runtime
        record = get_spawn(candidate_runtime, spawn_id)
        if record is None:
            continue
        snapshot = get_spawn_launch_policy_snapshot(candidate_runtime, record)
        if snapshot is None or snapshot.append_instructions is None:
            continue
        return snapshot_append_instructions(snapshot)
    return ""
