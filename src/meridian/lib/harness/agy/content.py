"""agy's first stdin message: instructions, references and task in one user turn."""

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
    return ProjectedContent(
        system_prompt="",
        user_turn_content=join_content_blocks(
            render_system_instruction_blocks(content),
            render_task_context(content.reference_items, routing, content.prior_output),
            content.user_task_prompt,
        ),
        reference_routing=routing,
        channels=ProjectionChannels(
            system_instruction="user-turn", user_task_prompt="user-turn", task_context="user-turn"
        ),
    )
