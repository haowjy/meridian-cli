from __future__ import annotations

import shlex
from pathlib import Path

from meridian.lib.bundled_skills import list_bundled_skills
from meridian.lib.catalog.agent import AgentProfile
from meridian.lib.config.context_config import ContextConfig
from meridian.lib.context.resolver import (
    ResolvedContextPaths,
    context_env_key,
    resolve_context_paths,
)
from meridian.lib.harness.adapter import MeridianCommandMode
from meridian.lib.launch.composition import (
    CAPABILITIES_BLOCK_NAME,
    CompositionBlock,
    GuidancePhase,
)
from meridian.lib.state.machine_ids import claim_root
from meridian.plugin_api.types import SpawnKind

# Capabilities a bundled `*__meridian` skill covers are named only in the
# `# Meridian skills` list, so each appears once. Lead-only skills (work items,
# notify) leave subagents without those pointers on purpose.
_GENERAL_CAPABILITIES = ("- Project guidance graph: `meridian qi graph`.",)


def _spawn_capabilities(*, via_tool: bool) -> str:
    brief = (
        "pass the brief inline with `-p` or write it inside the workspace and pass its "
        "absolute path to `--prompt-file`"
        if via_tool
        else "write the brief under the work directory's `prompts/` with `meridian work path`, "
        "pass its absolute path to `--prompt-file`"
    )
    return (
        f"- Delegate to an agent: `meridian spawn`; {brief}, attach "
        "skills with `--skills`, pass files or a folder with `-f`, carry a prior run with "
        "`--from`, choose its checkout with `--task-dir`, or override its model with `-m` "
        "(an agent's models to pick from: `meridian spawn subagents NAME`).\n"
        "- Agents you can spawn, and when to use each: run `meridian spawn subagents` "
        "before delegating."
    )


_SPAWN_PROMPTING = """\
# Prompting subagents

Every spawn starts with fresh context. Lead with the task, then give it what
you know and it doesn't: the decisions already made and why, the files and
artifacts that matter by path, the constraints, and what done looks like.
Pass a directory to show the shape of a tree, and name the few files whose
content matters most.

Point to where the work starts, and leave open what the spawn should judge
for itself: how far to look, how to work, and what else might be wrong. A
brief that lists the bugs to hunt or a range to stay inside gets back only
what you already suspected; name your suspicions as risks to check, beside
the open question. State what the spawn may edit.

Agent defaults fit most work. Say why before overriding the model: do so only
when the caller asks or the work needs more depth or a capability the defaults
lack. To get more depth, change the model, not the agent."""

_PRIMARY_WAIT_BULLET = """\
- Collect spawn results with
  `meridian spawn wait`; with no arg it finds your running and owed spawns.
  Run the wait in your harness's background execution, so you keep working
  and can reply while it blocks; re-invoke it to keep waiting. If your
  harness doesn't tell you when a background command finishes, read what
  the wait returned before you end your turn. Do not pipe or truncate its
  output."""

_CHILD_WAIT_BULLET = """\
- To wait for detached spawns, end your turn. You stay open while they run,
  and when they have all finished Meridian wakes you with each spawn and
  its report path. You can't act until then, so if you need a result in
  this turn use no-arg `meridian spawn wait`; do not pipe or truncate
  its output. Closing cancels spawns still running."""

_CHILD_CLOSE_BULLET = """\
- Before a child closes, Meridian may ask it to confirm completion; follow the
  confirmation message's instructions."""


def _build_meridian_skills_prompt(
    *,
    lead: bool,
    loaded: frozenset[str],
    excluded: frozenset[str],
) -> str:
    lines = ["# Meridian skills", ""]
    for skill in list_bundled_skills():
        if skill.name in loaded or skill.name in excluded:
            continue
        if skill.mode == "primary" and not lead:
            continue
        description = skill.description
        if description.startswith("When "):
            description = "when " + description.removeprefix("When ")
        lines.append(f"- {skill.name}: {description} Read `meridian skills {skill.name}`.")
    return "\n".join(lines)


def _env_ref(name: str, *, shown: bool = True) -> str:
    """`` (`$NAME`)`` for a session whose shell has the variable; empty for one that has none."""

    return f" (`${name}`)" if shown else ""


def _work_link_line(work_link: Path, *, env: bool = True) -> str:

    return (
        f"- `{work_link.as_posix()}` — work directory"
        f"{_env_ref('MERIDIAN_ACTIVE_WORK_DIR', shown=env)}; write this literal path, never the "
        "directory it resolves to: the link follows `work start`, `work switch`, "
        "`work done` and `work rename`."
    )


def _task_link_line(task_link: Path, *, detail: str = "", note: str = "", env: bool = True) -> str:
    return (
        f"- `{task_link.as_posix()}` — source checkout"
        f"{_env_ref('MERIDIAN_TASK_DIR', shown=env)}{detail}; "
        "write this literal path, never the directory it resolves to: the link "
        f"follows `meridian task-dir` and a work switch{note}."
    )


def _chat_lines(chat_id: str | None, project_root: Path, *, env: bool = True) -> list[str]:
    resolved_chat_id = (chat_id or "").strip()
    if not resolved_chat_id:
        return []
    # Only a primary renders this: its chat is the conversation's own, so it survives
    # resume. A spawn's launching chat is per-launch and lives in the `# Meridian spawn`
    # block. A chat ID issued before machine-wide IDs counts per project, so a peer in
    # another repo needs the project it belongs to; a claimed ID names itself.
    via = (
        ""
        if claim_root(resolved_chat_id) is not None
        else f" -C {shlex.quote(project_root.as_posix())}"
    )
    return [
        f"- `{resolved_chat_id}` — this conversation's chat"
        f"{_env_ref('MERIDIAN_CHAT_ID', shown=env)}; use it in names and as a handoff's `--from`.",
        "- To message this session from another session or repo: "
        f'`meridian message {resolved_chat_id}{via} "..."`.',
    ]


def build_capabilities_prompt(
    *,
    spawn_capable: bool,
    project_root: Path,
    control_root: Path,
    task_dir: Path,
    task_link: Path | None = None,
    work_link: Path | None = None,
    paths_in_user_turn: bool = False,
    session_facts_follow: bool = False,
    chat_id: str | None = None,
    context_config: ContextConfig | None = None,
    resolved_context: ResolvedContextPaths | None = None,
    mode: MeridianCommandMode = "shell",
    tool_note: str | None = None,
) -> str:
    """Describe how this session runs Meridian and where its context lives."""

    via_tool = mode == "via_tool"

    # Per-launch facts belong in the user turn so sibling prompts share a cache prefix.

    if resolved_context is None:
        if context_config is None:
            from meridian.lib.state.paths import load_context_config

            context_config = load_context_config(project_root) or ContextConfig()
        resolved_context = resolve_context_paths(project_root, context_config)

    lines = ["# Meridian capabilities", ""]
    if mode == "shell":
        lines.append("Run Meridian commands in your shell, for example `meridian task-dir`.")
    elif via_tool:
        lines.append("Run all Meridian commands through the `meridian` MCP tool, not the shell.")
    else:
        lines.append(
            "Use the `mcp__meridian__meridian` tool to launch or cancel spawns, use "
            "`message` or `inbox`, change work items, or send notifications. Load it with "
            "ToolSearch if deferred. Use Bash for reads and for `meridian spawn wait`, "
            "`meridian spawn done` and `meridian spawn rearm`, so waits can run in the background."
        )
    if mode != "shell":
        lines.append(
            'Pass the words after `meridian` as `args`, for example `["spawn","list"]`. '
            "Use absolute paths: the tool does not follow your shell's cwd."
        )
    if tool_note is not None:
        lines.append(tool_note)
    lines.extend(
        (
            "Every command has `-h`; if one is refused, tell your caller or the human—do "
            "not work around it.",
            "",
        )
    )
    if spawn_capable:
        lines.append(_spawn_capabilities(via_tool=via_tool))
    lines.extend(_GENERAL_CAPABILITIES)

    if work_link is not None:
        # A per-chat link outlives the launch and follows `work start`,
        # `work switch`, `work done` and `work rename`, so it replaces both the
        # work-item ID and its scratch directory: either would go stale mid-run.
        lines.append(_work_link_line(work_link, env=not via_tool))

    # The goal text never enters a prompt: it is per-conversation state that can be
    # edited mid-conversation, and a primary with no task must start no turn. The
    # command resolves the item itself, so the pointer carries no ID that could go
    # stale after `work switch`.
    lines.append("- Your work item's goal and status: run `meridian work show`.")

    lines.extend(_chat_lines(chat_id, project_root, env=not via_tool))

    task_path = task_dir.as_posix()
    control_path = control_root.as_posix()
    spawn_suffix = (
        (
            "; set one spawn's checkout with `meridian spawn --task-dir`"
            if via_tool
            else "; set the work item's checkout with `meridian work task-dir`, or one spawn's "
            "checkout with `meridian spawn --task-dir`"
        )
        if spawn_capable
        else ""
    )
    if session_facts_follow:
        # The agy hook sends the session facts once its row exists.
        lines.append(
            "- Your work directory and source checkout are the links the `# Meridian "
            "session` message names; write those literal paths, never the directories "
            f"they resolve to. Inspect: `meridian task-dir`{spawn_suffix}."
        )
    elif task_link is not None:
        # A per-chat link: every task-dir change repoints it, so the literal path is
        # the one the session keeps using, and the directory it resolves to is not.
        lines.append(
            _task_link_line(
                task_link,
                detail=(
                    f"; shell cwd is `{control_path}` (`$MERIDIAN_PROJECT_DIR`), "
                    "so use absolute paths"
                ),
                note=f"; inspect: `meridian task-dir`{spawn_suffix}",
            )
        )
    elif paths_in_user_turn:
        # The user turn names the link; naming the directory it resolves to here would
        # be a second answer to "where do I work".
        lines.append(
            f"- Shell cwd is `{control_path}` (`$MERIDIAN_PROJECT_DIR`); your work "
            "directory and source checkout are the links `$MERIDIAN_ACTIVE_WORK_DIR` and "
            "`$MERIDIAN_TASK_DIR`, which this spawn's `# Meridian spawn` block names. Write "
            "those literal paths, never the directories they resolve to; inspect: "
            f"`meridian task-dir`{spawn_suffix}."
        )
    elif task_dir == control_root:
        lines.append(
            f"- `{task_path}` — source checkout and shell cwd "
            "(`$MERIDIAN_TASK_DIR`, `$MERIDIAN_PROJECT_DIR`); inspect: `meridian task-dir`"
            f"{spawn_suffix}."
        )
    else:
        lines.append(
            f"- `{task_path}` — source checkout (`$MERIDIAN_TASK_DIR`); shell cwd is "
            f"`{control_path}` (`$MERIDIAN_PROJECT_DIR`), so use absolute paths; inspect: "
            f"`meridian task-dir`{spawn_suffix}."
        )

    if resolved_context.kb_root is None:
        lines.append(
            f"- No resolved knowledge base{_env_ref('MERIDIAN_CONTEXT_KB_DIR', shown=not via_tool)}"
            "; inspect: `meridian context kb`."
        )
    else:
        lines.append(
            f"- `{resolved_context.kb_root.as_posix()}` — durable knowledge base"
            f"{_env_ref('MERIDIAN_CONTEXT_KB_DIR', shown=not via_tool)}; "
            "inspect: `meridian context kb`."
        )

    other_context: list[str] = []
    if resolved_context.work_archive is not None:
        other_context.append(
            f"`{resolved_context.work_archive.as_posix()}` — work archive"
            f"{_env_ref(context_env_key('work_archive'), shown=not via_tool)}"
        )
    for name in sorted(resolved_context.extra):
        path, _ = resolved_context.extra[name]
        other_context.append(
            f"`{path.as_posix()}` — {name}{_env_ref(context_env_key(name), shown=not via_tool)}"
        )
    if other_context:
        lines.append("- " + "; ".join(other_context) + "; inspect: `meridian context`.")

    return "\n".join(lines)


def build_launch_facts_prompt(
    *,
    spawn_id: str | None = None,
    chat_id: str | None = None,
    work_link: Path | None = None,
    task_link: Path | None = None,
) -> str:
    lines: list[str] = []
    own_spawn_id = (spawn_id or "").strip()
    if own_spawn_id:
        lines.append(
            f"- `{own_spawn_id}` — your spawn ID (`$MERIDIAN_SPAWN_ID`), the ID your caller "
            "holds; use it in names."
        )
    launched_by = (chat_id or "").strip()
    if launched_by:
        lines.append(
            f"- `{launched_by}` — the conversation that launched this spawn "
            "(`$MERIDIAN_CHAT_ID`), parent for handoff `--from`. When you need a "
            f"decision, ask it with `meridian message {launched_by}`; your report goes there "
            "when you finish."
        )
    if work_link is not None:
        lines.append(_work_link_line(work_link))
    if task_link is not None:
        lines.append(_task_link_line(task_link))
    if not lines:
        return ""
    return "\n".join(("# Meridian spawn", "", *lines))


def build_session_facts_prompt(
    *,
    spawn_id: str,
    chat_id: str,
    project_root: Path,
    work_link: Path,
    task_link: Path,
) -> str:
    """The facts of a primary whose row came after its guidance was written.

    Its only caller is ``agy``, whose tool passes ``args`` unexpanded and whose shell has no
    ``MERIDIAN_*`` variables, so the text gives literal values only.
    """

    return "\n".join(
        (
            "# Meridian session",
            "",
            f"- `{spawn_id}` — this session's spawn ID; use it in names.",
            *_chat_lines(chat_id, project_root, env=False),
            _work_link_line(work_link, env=False),
            _task_link_line(task_link, env=False),
        )
    )


def build_spawn_usage_contract(*, kind: SpawnKind, mode: MeridianCommandMode) -> str:
    if kind != "primary":
        wait_rules = f"{_CHILD_WAIT_BULLET}\n{_CHILD_CLOSE_BULLET}"
    elif mode == "via_tool":
        wait_rules = (
            "- Collect results with `meridian spawn wait`. With no arguments it finds "
            "your running and owed spawns. The tool call blocks your turn, so launch "
            "everything first, then wait once."
        )
    else:
        wait_rules = _PRIMARY_WAIT_BULLET
    background_note = (
        "" if mode == "via_tool" else " Do not wrap the launch in another background command."
    )
    return f"""\
# Meridian spawn rules

- Launch each agent `meridian spawn subagents` lists with `meridian spawn -a NAME`.
- Spawns detach by default.{background_note}
{wait_rules}"""


def has_spawn_capability(profile: AgentProfile | None) -> bool:
    if profile is None:
        return False
    if profile.meridian_capabilities is not None and profile.meridian_capabilities.spawn is False:
        return False
    return len(profile.subagents) > 0


def build_guidance_blocks(
    *,
    spawn_capable: bool,
    lead: bool,
    loaded_skills: frozenset[str],
    spawn_usage_contract: str,
    harness_guidance: str | None = None,
    waiting_line: str | None = None,
    inbox_line: str | None = None,
    excluded_skills: frozenset[str] = frozenset(),
) -> tuple[CompositionBlock, ...]:
    """``waiting_line`` is a harness's sentence telling a child how to wait; ``inbox_line``
    says messages wait in the machine's inbox, for a primary at a fresh launch."""

    blocks: list[CompositionBlock] = []
    blocks.append(
        CompositionBlock(
            "meridian-skills",
            GuidancePhase.GUIDANCE,
            4,
            _build_meridian_skills_prompt(
                lead=lead,
                loaded=loaded_skills,
                excluded=excluded_skills,
            ),
        )
    )
    blocks.append(
        CompositionBlock(
            CAPABILITIES_BLOCK_NAME,
            GuidancePhase.GUIDANCE,
            5,
            "",
        )
    )
    if inbox_line is not None:
        # Its own heading, after the capabilities: as the last line of the spawn rules a
        # model read it as one of them and reported no waiting messages.
        blocks.append(
            CompositionBlock("inbox", GuidancePhase.GUIDANCE, 6, f"# Inbox\n\n{inbox_line}")
        )
    if spawn_capable:
        blocks.append(
            CompositionBlock("spawn-prompting", GuidancePhase.GUIDANCE, 7, _SPAWN_PROMPTING)
        )
        blocks.append(
            CompositionBlock(
                "spawn-contract",
                GuidancePhase.GUIDANCE,
                10,
                spawn_usage_contract,
            )
        )
    if waiting_line is not None:
        blocks.append(CompositionBlock("waiting", GuidancePhase.GUIDANCE, 12, waiting_line))
    harness_hint = (harness_guidance or "").strip()
    if harness_hint:
        blocks.append(
            CompositionBlock("harness-guidance", GuidancePhase.GUIDANCE, 23, harness_hint)
        )
    return tuple(blocks)


__all__ = [
    "build_capabilities_prompt",
    "build_guidance_blocks",
    "build_launch_facts_prompt",
    "build_session_facts_prompt",
    "build_spawn_usage_contract",
    "has_spawn_capability",
]
