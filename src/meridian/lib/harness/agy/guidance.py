"""The Meridian guidance an ``agy`` session gets from its hook, built by the launch builders.

Interactive agy has no system-prompt channel, so its hook delivers the static block
on the call that registers the conversation, and the session's own facts
(chat ID, links) once the server holds its row. Imports are local: only a hook that has
something to say pays for the launch stack.

The static part is the same for every profile: the session is treated as able to spawn (it was
given the tool for that, and ``meridian spawn subagents`` lists what it may start).
"""

from __future__ import annotations

from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from meridian.lib.harness.adapter import RunPromptPolicy

# Heading the static guidance always carries, from ``build_capabilities_prompt``.
STATIC_HEADING = "# Meridian capabilities"


def run_prompt_policy() -> RunPromptPolicy:
    from meridian.lib.harness.adapter import RunPromptPolicy

    return RunPromptPolicy(
        meridian_tool_name="meridian",
        meridian_wait_in_shell=False,
        meridian_shell_env=False,
        primary_waiting_line=(
            "- Start the watcher when the Stop hook asks, then end your turn. "
            "It wakes you when child results are ready. Acknowledge them as instructed "
            "on the next turn. Do not block on `meridian spawn wait`."
        ),
        meridian_tool_note=(
            "If the `meridian` tool is missing, use `call_mcp_tool` on "
            "`_agy_meridian/meridian` with the same `args`; do not use `BypassSandbox`."
        ),
    )


def _project_root(cwd: Path) -> Path:
    from meridian.lib.config.project_root import resolve_project_root_resolution

    return resolve_project_root_resolution(execution_cwd=cwd, ignore_env=True).project_root


def static_guidance(cwd: Path) -> str:
    """Skills index, capabilities without per-session IDs, spawn rules and prompting."""

    from meridian.lib.launch.composition import (
        render_guidance_blocks,
        replace_capabilities_block,
    )
    from meridian.lib.launch.spawn_guidance import (
        build_capabilities_prompt,
        build_guidance_blocks,
        build_spawn_usage_contract,
    )

    project_root = _project_root(cwd)
    policy = run_prompt_policy()
    contract = build_spawn_usage_contract(kind="primary", policy=policy)
    capabilities = build_capabilities_prompt(
        spawn_capable=True,
        project_root=project_root,
        control_root=project_root,
        task_dir=project_root,
        session_facts_follow=True,
        policy=policy,
    )
    blocks = replace_capabilities_block(
        build_guidance_blocks(
            spawn_capable=True,
            lead=True,
            loaded_skills=frozenset(),
            excluded_skills=frozenset({"prompt-authoring__meridian", "handoff__meridian"}),
            spawn_usage_contract=contract,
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
