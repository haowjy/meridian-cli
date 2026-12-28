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
# ``lower_agent_skills``). A skill's text can hold the first line, not both.
_HELD_SKILL = re.compile(r"^# Skill: /(.+) \(loaded\)\n\nFiles: `\.agy/skills/\1/`$", re.MULTILINE)


def without_held_skills(
    documents: Sequence[PromptDocument], agent_instructions: str
) -> tuple[PromptDocument, ...]:
    """*documents* without the skills whose exact text ``agent_instructions`` holds.

    A skill it holds in another version (an unsynced edit, or a personal copy that replaces the
    project's) is sent, saying which one counts.
    """

    held: dict[str, str] = {}
    text = _lines(agent_instructions)
    end = len(text)
    for heading in reversed(list(_HELD_SKILL.finditer(text))):
        held[heading.group(1)] = text[heading.end() : end].strip()
        end = heading.start()

    sent: list[PromptDocument] = []
    for document in documents:
        version = held.get(document.logical_name) if document.kind == "skill" else None
        if version is None:
            sent.append(document)
        elif version != _lines(document.body).strip():
            note = (
                f"Your agent instructions hold another version of `/{document.logical_name}`. "
                "Follow this one instead:"
            )
            sent.append(replace(document, content=f"{note}\n\n{document.content}"))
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
