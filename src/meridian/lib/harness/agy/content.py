"""agy's first stdin message: instructions, references and task in one user turn.

What the native agent file holds is left out: ``agy`` keeps that file as the conversation's system
prompt, through compactions too. This message is only summarized or cut then.
"""

import re
from collections.abc import Sequence
from dataclasses import replace

from meridian.lib.harness.agy.transcript import INSTRUCTIONS_END
from meridian.lib.launch.composition import (
    ComposedLaunchContent,
    ProjectedContent,
    ProjectionChannels,
    PromptDocument,
    build_reference_routing,
    join_content_blocks,
    render_system_instruction_blocks,
    render_task_context,
)

# What Mars opens each loaded skill with in ``.agy/agents/<name>.md`` (``compiler/agents/lower.rs``,
# ``lower_agent_skills``).
_HELD_SKILL = re.compile(r"^# Skill: /(.+) \(loaded\)\n\nFiles: `\.agy/skills/\1/`$", re.MULTILINE)
_FENCE_OPEN = re.compile(r"^( {0,3})(`{3,}|~{3,})(.*)$")
_FENCE_CLOSE = re.compile(r"^ {0,3}(`{3,}|~{3,})[ \t]*$")


def close_open_fence(text: str) -> str:
    """Close an unclosed CommonMark fenced code block, matching Mars's skill inliner."""

    open_fence: tuple[str, str, int] | None = None
    for line in text.splitlines():
        if open_fence is None:
            match = _FENCE_OPEN.match(line)
            if match is not None:
                indent, marker, info = match.groups()
                if marker[0] != "`" or "`" not in info:
                    open_fence = (indent, marker[0], len(marker))
        else:
            match = _FENCE_CLOSE.match(line)
            if match is not None:
                marker = match.group(1)
                if marker[0] == open_fence[1] and len(marker) >= open_fence[2]:
                    open_fence = None
    if open_fence is None:
        return text
    indent, char, length = open_fence
    return f"{text}\n{indent}{char * length}"


def _has_exact_skill(haystack: str, header: str, body: str) -> bool:
    block = f"{header}{body}"
    start = 0
    while (pos := haystack.find(block, start)) != -1:
        after = pos + len(block)
        if after == len(haystack) or (
            haystack.startswith("\n\n", after)
            and _HELD_SKILL.match(haystack, after + 2) is not None
        ):
            return True
        start = pos + 1
    return False


def without_held_skills(
    documents: Sequence[PromptDocument], agent_instructions: str
) -> tuple[PromptDocument, ...]:
    """*documents* without the skills whose exact text ``agent_instructions`` holds.

    A skill it holds in another version (an unsynced edit, or a personal copy that replaces the
    project's) is sent, saying which one counts.
    """

    normalized = _lines(agent_instructions).strip()
    haystack = f"\n\n{normalized}" if normalized else ""
    sent: list[PromptDocument] = []
    for document in documents:
        if document.kind != "skill" or not haystack:
            sent.append(document)
            continue
        header = (
            f"\n\n# Skill: /{document.logical_name} (loaded)\n\n"
            f"Files: `.agy/skills/{document.logical_name}/`\n\n"
        )
        expected = close_open_fence(_lines(document.body).strip())
        if _has_exact_skill(haystack, header, expected):
            continue
        if header in haystack:
            note = (
                f"Your agent instructions hold another version of `/{document.logical_name}`. "
                "Follow this one instead:"
            )
            sent.append(replace(document, content=f"{note}\n\n{document.content}"))
        else:
            sent.append(document)
    return tuple(sent)


def _lines(text: str) -> str:
    return text.replace("\r\n", "\n").replace("\r", "\n")


def project_headless_content(content: ComposedLaunchContent) -> ProjectedContent:
    routing = build_reference_routing(content.reference_items)
    # The marker lets the transcript reader split these instructions (passthrough system
    # fragments included) from the task, whatever the instructions say.
    # A compaction cuts a long message from the end, so the report instruction goes near the top.
    instructions = render_system_instruction_blocks(
        replace(
            content,
            launch_preamble=join_content_blocks(
                content.launch_preamble, content.report_instruction
            ),
            report_instruction="",
        )
    )
    return ProjectedContent(
        system_prompt="",
        user_turn_content=join_content_blocks(
            instructions,
            INSTRUCTIONS_END if instructions else "",
            render_task_context(content.reference_items, routing, content.prior_output),
            content.user_task_prompt,
        ),
        reference_routing=routing,
        channels=ProjectionChannels(
            system_instruction="user-turn", user_task_prompt="user-turn", task_context="user-turn"
        ),
    )
