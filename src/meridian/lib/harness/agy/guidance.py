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

# Heading the static guidance always carries, from ``build_capabilities_prompt``.
STATIC_HEADING = "# Meridian capabilities"
_WAIT_RULES = """\
- Launch spawns with --bg and collect their results with `meridian spawn wait`; with no
  arg it finds your running and owed spawns. A tool call blocks your turn until it
  returns and the tool has no background mode, so launch everything first, then wait once.
  Do not pipe or truncate its output."""


def _project_root(cwd: Path) -> Path:
    from meridian.lib.config.project_root import resolve_project_root_resolution

    return resolve_project_root_resolution(execution_cwd=cwd, ignore_env=True).project_root


def static_guidance(cwd: Path) -> str:
    """Skills index, capabilities without per-session IDs, spawn rules and prompting."""

    from meridian.lib.core.permission_policy import OUTSIDE_SANDBOX_COMMANDS
    from meridian.lib.harness.adapter import SpawnUsageContractVariants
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
    contract = build_spawn_usage_contract(
        SpawnUsageContractVariants(
            intro_line="Launch detached, then wait once.",
            double_wrap_bullet=(
                "`meridian spawn --bg` detaches itself: call it directly; the tool has no\n"
                "  background mode to wrap it in."
            ),
            timeout_bullet=(
                "NEVER omit --bg for a long spawn: the call blocks your turn until it ends."
            ),
        ),
        kind="primary",
        wait_rules=_WAIT_RULES,
    )
    capabilities = build_capabilities_prompt(
        spawn_capable=True,
        project_root=project_root,
        control_root=project_root,
        task_dir=project_root,
        via_tool=True,
    )
    blocks = replace_capabilities_block(
        build_guidance_blocks(
            spawn_capable=True,
            lead=True,
            loaded_skills=frozenset(),
            excluded_skills=frozenset({"prompt-authoring__meridian", "handoff__meridian"}),
            spawn_usage_contract=contract,
        ),
        new_content=capabilities
        + "\n- agy sandboxes shell commands by default: Meridian writes fail there. "
        "Run these commands through the `meridian` MCP tool, not the shell: "
        + ", ".join(f"`{grant.command}`" for grant in OUTSIDE_SANDBOX_COMMANDS)
        + ". The tool may be lazy and absent from your tool list. Use `call_mcp_tool` "
        "with server `_agy_meridian`, tool `meridian`, and `args` containing the words "
        'after `meridian` (for example, `{"args":["work","start","my-task"]}`). '
        "It also runs help and commands that only read (list, show, status, check) "
        "outside the sandbox. Other commands are refused. For Mars commands, config "
        "writes and root launches, ask the person running this session. "
        "Do not use `BypassSandbox`.",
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
