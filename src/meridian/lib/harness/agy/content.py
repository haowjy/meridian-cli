"""agy's first stdin message: instructions, references and task in one user turn."""

from meridian.lib.harness.agy.transcript import INSTRUCTIONS_END
from meridian.lib.launch.composition import (
    ComposedLaunchContent,
    ProjectedContent,
    ProjectionChannels,
    build_reference_routing,
    join_content_blocks,
    render_system_instruction_blocks,
    render_task_context,
)


def project_headless_content(content: ComposedLaunchContent) -> ProjectedContent:
    routing = build_reference_routing(content.reference_items)
    # The marker lets the transcript reader split these instructions (passthrough system
    # fragments included) from the task, whatever the instructions say.
    instructions = render_system_instruction_blocks(content)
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
