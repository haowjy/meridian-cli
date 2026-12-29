from __future__ import annotations

import shlex
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.lib.bundled_skills import list_bundled_skills
from meridian.lib.catalog.agent import DEFAULT_BUILTIN_SUBAGENTS
from meridian.lib.config.context_config import ContextConfig
from meridian.lib.context.resolver import (
    ResolvedContextPaths,
    context_env_key,
    resolve_context_paths,
)
from meridian.lib.harness.adapter import RunPromptPolicy
from meridian.lib.launch.composition import (
    CAPABILITIES_BLOCK_NAME,
    CompositionBlock,
    GuidancePhase,
    join_content_blocks,
)
from meridian.lib.state.machine_ids import claim_root
from meridian.plugin_api.types import SpawnKind

if TYPE_CHECKING:
    from meridian.lib.launch.policies import SpawnOffer

# Capabilities a bundled `*__meridian` skill covers are named only in the
# `# Meridian skills` list, so each appears once. Lead-only skills (work items,
# notify) leave subagents without those pointers on purpose.
_GENERAL_CAPABILITIES = ("- Project guidance graph: `meridian qi graph`.",)


def _spawn_capabilities(*, offer: SpawnOffer) -> str:
    # With no list and the built-in agents off, a bare `spawn subagents` lists nothing.
    subagents = "meridian spawn subagents --all" if offer == "all" else "meridian spawn subagents"
    delegate = (
        "- Delegate with `meridian spawn --bg`: write the brief under the work directory's "
        "`prompts/` with `meridian work path`, using a file tool or a quoted heredoc "
        "(`<<'EOF'`; an unquoted one runs commands in backticks), and pass its absolute "
        "path to `--prompt-file`, or use `-p` for a short inline brief. Attach "
        "skills with `--skills`, pass files or a folder with `-f`, carry a prior run with "
        "`--from`, choose its task directory with `--task-dir`, or override its model with `-m` "
        f"(each agent's models: `{subagents}`). Omit `-a` for a general bounded task."
    )
    if offer == "declared":
        return (
            f"{delegate}\n"
            "- Agents you can spawn, and when to use each: run `meridian spawn subagents` "
            "before delegating."
        )
    if offer == "all":
        return f"{delegate}\n- Run `meridian spawn subagents --all` to see installed agents."
    descriptions = ("quoting past Meridian sessions",)
    agents = ", ".join(
        f"`{name}` ({description})"
        for name, description in zip(DEFAULT_BUILTIN_SUBAGENTS, descriptions, strict=True)
    )
    return (
        f"{delegate}\n"
        f"- Built-in subagent: {agents}. "
        "Run `meridian spawn subagents --all` for other installed agents."
    )


# Jimmy approved this wording and each harness's `RunPromptPolicy.working_rules`. What they
# replace and how to recheck them: `lib/harness/AGENTS.md`, "Working rules".
_WORKING_RULES = """\
# Working rules

- Files and changes you didn't make belong to the user or another agent.
  Keep them. If they are in your way, ask.
- Before you delete or overwrite something, check the exact path. Never
  target a home folder or a whole project. If it's unclear what to remove, ask.
- A new message while you work adds to the task, unless it clearly replaces it.
- After the conversation is summarized, carry on from the summary. Don't start over.
- Run tool calls that don't depend on each other at the same time."""

_SPAWN_PROMPTING = """\
# Prompting subagents

Every spawn starts with fresh context. Lead with the task, then give it what
you know and it doesn't: the decisions already made and why, the files and
artifacts that matter by path, the constraints, and what done looks like.
Pass a directory to show the shape of a tree, and name the few files whose
content matters most.

Point to where the work starts, and leave open what the spawn should judge
for itself: how far to look, how to work, and what else might be wrong. A
brief that lists the problems to hunt or a range to stay inside gets back only
what you already suspected; name your suspicions as risks to check, beside
the open question. State what the spawn may edit.

Pick each spawn's model to fit the task from the notes `meridian spawn
subagents` prints under the agent and for each model (add the agent's name to
see every model it lists), passing `-m` when another model fits better or a
model is unavailable (never edit model config after a failure). To get more
depth, change the model, not the agent."""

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
        f"- `{task_link.as_posix()}` — task directory, where you do the work"
        f"{_env_ref('MERIDIAN_TASK_DIR', shown=env)}{detail}; "
        "write this literal path, never the directory it resolves to: the link "
        f"follows `meridian task-dir` and a work switch{note}."
    )


def _shell_cwd_warning(shell_cwd: Path, *, env: bool = True) -> str:
    return (
        f"- Your shell starts in `{shell_cwd.as_posix()}`"
        f"{_env_ref('MERIDIAN_PROJECT_DIR', shown=env)}, not in the task directory: "
        "relative paths read the wrong place. Put the task directory path in every command."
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
        "- To message this session from another session or project: "
        f'`meridian message {resolved_chat_id}{via} "..."`.',
    ]


def build_capabilities_prompt(
    *,
    offer: SpawnOffer | None,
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
    standing_context: bool,
    policy: RunPromptPolicy,
) -> str:
    """Describe how this session runs Meridian and where its context lives.

    ``standing_context`` is the profile's ``standing-context``: false leaves out the pointer
    to standing orders and the work item's goal, for agents that must know only their brief.
    """

    shell_env = policy.meridian_shell_env

    # Per-launch facts belong in the user turn so sibling prompts share a cache prefix.

    if resolved_context is None:
        if context_config is None:
            from meridian.lib.state.paths import load_context_config

            context_config = load_context_config(project_root) or ContextConfig()
        resolved_context = resolve_context_paths(project_root, context_config)

    lines = ["# Meridian capabilities", ""]
    if policy.meridian_tool_name is None:
        lines.append(
            "Run Meridian commands in your shell, for example `meridian live` for the sessions "
            "running in this project."
        )
    else:
        tool = f"`{policy.meridian_tool_name}`"
        if policy.meridian_wait_in_shell:
            shell_actions = ", ".join(
                f"`meridian {' '.join(descriptor.command_path)}`"
                for descriptor in COMMAND_CATALOG.all_descriptors()
                if descriptor.route == "shell" and descriptor.effect == "acts"
            )
            lines.append(
                f"Use the shell for reads and {shell_actions}. "
                f"Use the {tool} tool for other Meridian commands it allows."
            )
        else:
            lines.append(f"Run Meridian commands through the {tool} tool, not the shell.")
        lines.append(
            'Pass the words after `meridian` as `args`, for example `["live"]` for the sessions '
            'running in this project, or `["spawn","list"]` for recent spawns. '
            "Use absolute paths: the tool does not follow your shell's cwd."
        )
        if policy.meridian_tool_note is not None:
            lines.append(policy.meridian_tool_note)
        lines.append(
            "Run a command the tool does not allow, such as `meridian mars`, in your shell."
        )
    lines.extend(
        (
            "Every command has `-h`; if your shell refuses one, tell your caller or the "
            "human—do not work around it.",
            "",
        )
    )
    if offer is not None:
        lines.append(_spawn_capabilities(offer=offer))
    lines.extend(_GENERAL_CAPABILITIES)
    if offer is None:
        lines.append("- You can preview a child launch with `meridian spawn --dry-run`.")

    if work_link is not None:
        # A per-chat link outlives the launch and follows `work start`,
        # `work switch`, `work done` and `work rename`, so it replaces both the
        # work-item ID and its scratch directory: either would go stale mid-run.
        lines.append(_work_link_line(work_link, env=shell_env))

    if standing_context:
        # The goal text never enters a prompt: it is per-conversation state that can be
        # edited mid-conversation, and a primary with no task must start no turn. The
        # command resolves the item itself, so the pointer carries no ID that could go
        # stale after `work switch`.
        lines.append(
            "- Run `meridian standing` when you start, and again after a compaction or "
            "`meridian work switch`: it prints the standing orders for you on this project "
            "and your work item's goal and status."
        )

    lines.extend(_chat_lines(chat_id, project_root, env=shell_env))

    task_path = task_dir.as_posix()
    control_path = control_root.as_posix()
    spawn_suffix = (
        "; set the work item's task directory with `meridian work task-dir`, or one "
        "spawn's with `meridian spawn --task-dir`"
        if offer is not None
        else ""
    )
    task_env = _env_ref("MERIDIAN_TASK_DIR", shown=shell_env)
    project_env = _env_ref("MERIDIAN_PROJECT_DIR", shown=shell_env)
    if session_facts_follow:
        # The agy hook sends the session facts once its row exists.
        lines.append(
            "- Your work directory and task directory are the links the `# Meridian "
            "session` message names; write those literal paths, never the directories "
            f"they resolve to. Inspect: `meridian task-dir`{spawn_suffix}."
        )
    elif task_link is not None:
        # A per-chat link: every task-dir change repoints it, so the literal path is
        # the one the session keeps using, and the directory it resolves to is not.
        lines.append(
            _task_link_line(
                task_link,
                detail=(f"; shell cwd is `{control_path}`{project_env}, so use absolute paths"),
                note=f"; inspect: `meridian task-dir`{spawn_suffix}",
                env=shell_env,
            )
        )
    elif paths_in_user_turn:
        # The user turn names the link, and warns there when the shell starts outside the
        # task directory; naming either directory here would be a second answer to "where do I
        # work", and would split the cache prefix sibling spawns share.
        lines.append(
            "- Your work directory and task directory are the links in this spawn's "
            "`# Meridian spawn` block. Write those literal paths, never the directories "
            f"they resolve to; inspect: `meridian task-dir`{spawn_suffix}."
        )
    elif task_dir == control_root:
        lines.append(
            f"- `{task_path}` — task directory{task_env} and shell cwd{project_env}; "
            f"inspect: `meridian task-dir`{spawn_suffix}."
        )
    else:
        lines.append(
            f"- `{task_path}` — task directory{task_env}; shell cwd is "
            f"`{control_path}`{project_env}, so use absolute paths; inspect: "
            f"`meridian task-dir`{spawn_suffix}."
        )

    if resolved_context.kb_root is None:
        lines.append(
            f"- No resolved knowledge base{_env_ref('MERIDIAN_CONTEXT_KB_DIR', shown=shell_env)}"
            "; inspect: `meridian context kb`."
        )
    else:
        lines.append(
            f"- `{resolved_context.kb_root.as_posix()}` — durable knowledge base"
            f"{_env_ref('MERIDIAN_CONTEXT_KB_DIR', shown=shell_env)}; "
            "inspect: `meridian context kb`."
        )

    other_context: list[str] = []
    if resolved_context.work_archive is not None:
        other_context.append(
            f"`{resolved_context.work_archive.as_posix()}` — work archive"
            f"{_env_ref(context_env_key('work_archive'), shown=shell_env)}"
        )
    for name in sorted(resolved_context.extra):
        path, _ = resolved_context.extra[name]
        other_context.append(
            f"`{path.as_posix()}` — {name}{_env_ref(context_env_key(name), shown=shell_env)}"
        )
    if other_context:
        lines.append("- " + "; ".join(other_context) + "; inspect: `meridian context`.")

    return "\n".join(lines)


_LAUNCH_FACTS_HEADING = "# Meridian spawn"


def build_launch_facts_prompt(
    *,
    spawn_id: str | None = None,
    chat_id: str | None = None,
    work_link: Path | None = None,
    task_link: Path | None = None,
    shell_cwd: Path | None = None,
    shell_env: bool = True,
) -> str:
    """``shell_cwd`` is where the harness shell starts, given only when it isn't the task dir."""

    lines: list[str] = []
    own_spawn_id = (spawn_id or "").strip()
    if own_spawn_id:
        lines.append(
            f"- `{own_spawn_id}` — your spawn ID{_env_ref('MERIDIAN_SPAWN_ID', shown=shell_env)}, "
            "the ID your caller holds; use it in names."
        )
    launched_by = (chat_id or "").strip()
    if launched_by:
        lines.append(
            f"- `{launched_by}` — the conversation that launched this spawn"
            f"{_env_ref('MERIDIAN_CHAT_ID', shown=shell_env)}, parent for handoff `--from`. "
            f"Message it with `meridian message {launched_by}` only to answer it, to get a "
            "decision, or for something it must act on before you finish. Progress and results "
            "go in your report, which it gets when you finish."
        )
    if work_link is not None:
        lines.append(_work_link_line(work_link, env=shell_env))
    if task_link is not None:
        lines.append(_task_link_line(task_link, env=shell_env))
        if shell_cwd is not None:
            lines.append(_shell_cwd_warning(shell_cwd, env=shell_env))
    if not lines:
        return ""
    return "\n".join((_LAUNCH_FACTS_HEADING, "", *lines))


def strip_launch_facts(user_turn: str) -> str:
    """``user_turn`` without the launch-facts block ``build_launch_facts_prompt`` put first."""

    text = user_turn.lstrip()
    if not text.startswith(_LAUNCH_FACTS_HEADING + "\n\n"):
        return user_turn
    # The block is the heading, a blank line and its bullet lines, which hold no blank line.
    return text.split("\n\n", 2)[2] if text.count("\n\n") >= 2 else ""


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


def _spawn_usage_contract(*, kind: SpawnKind, policy: RunPromptPolicy, offer: SpawnOffer) -> str:
    subagents = "meridian spawn subagents --all" if offer == "all" else "meridian spawn subagents"
    if kind != "primary":
        wait_rules = f"{_CHILD_WAIT_BULLET}\n{_CHILD_CLOSE_BULLET}"
    elif policy.primary_waiting_line is not None:
        wait_rules = policy.primary_waiting_line
    elif not policy.meridian_wait_in_shell:
        wait_rules = (
            "- Collect results with `meridian spawn wait`. With no arguments it finds "
            "your running and owed spawns. The tool call blocks your turn, so launch "
            "everything first. If it returns a checkpoint, call it again to keep waiting."
        )
    else:
        wait_rules = _PRIMARY_WAIT_BULLET
    return f"""\
# Meridian spawn rules

- Launch each agent `{subagents}` lists with `meridian spawn -a NAME --bg`.
  Pass `--bg` even when the project disables automatic detachment.
{wait_rules}"""


def build_guidance_blocks(
    *,
    has_agent: bool,
    offer: SpawnOffer | None,
    lead: bool,
    loaded_skills: frozenset[str],
    kind: SpawnKind,
    policy: RunPromptPolicy,
    harness_guidance: str | None = None,
    inbox_line: str | None = None,
    excluded_skills: frozenset[str] = frozenset(),
) -> tuple[CompositionBlock, ...]:
    """``has_agent``: the launch runs an agent, whose prompt replaces the harness's own.
    ``inbox_line`` says messages wait in the machine's inbox, for a primary at a fresh
    launch."""

    blocks: list[CompositionBlock] = []
    if has_agent:
        blocks.append(
            CompositionBlock(
                "working-rules",
                GuidancePhase.GUIDANCE,
                3,
                join_content_blocks(_WORKING_RULES, policy.working_rules or ""),
            )
        )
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
    if offer is not None:
        blocks.append(
            CompositionBlock("spawn-prompting", GuidancePhase.GUIDANCE, 7, _SPAWN_PROMPTING)
        )
        blocks.append(
            CompositionBlock(
                "spawn-contract",
                GuidancePhase.GUIDANCE,
                10,
                _spawn_usage_contract(kind=kind, policy=policy, offer=offer),
            )
        )
    if kind == "child" and policy.child_waiting_line is not None:
        blocks.append(
            CompositionBlock("waiting", GuidancePhase.GUIDANCE, 12, policy.child_waiting_line)
        )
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
    "strip_launch_facts",
]
