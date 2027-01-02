"""Unit tests for skill type rendering and ordering in launch composition."""

from __future__ import annotations

from meridian.lib.core.domain import AvailableSkillEntry
from meridian.lib.launch.composition import (
    ComposedLaunchContent,
    PromptDocument,
    _render_available_skills_block,
    render_system_instruction_blocks,
)

_METHOD_SUBTITLE = "Working method to follow while loaded; principles override it."


def _empty_content(
    *,
    supplemental_documents: tuple[PromptDocument, ...] = (),
    available_skills: tuple[AvailableSkillEntry, ...] = (),
) -> ComposedLaunchContent:
    return ComposedLaunchContent(
        supplemental_documents=supplemental_documents,
        agent_profile_body="",
        report_instruction="",
        passthrough_system_fragments=(),
        user_task_prompt="",
        reference_items=(),
        prior_output="",
        available_skills=available_skills,
    )


def test_loaded_method_skill_header_and_sort_order() -> None:
    docs = (
        PromptDocument("skill", "ref-a", "skills/ref-a", "Ref body", skill_type="reference"),
        PromptDocument(
            "skill", "method-a", "skills/method-a", "Method A body", skill_type="method"
        ),
        PromptDocument("skill", "custom-a", "skills/custom-a", "Custom body", skill_type="custom"),
        PromptDocument(
            "skill", "check-a", "skills/check-a", "Checkpoint body", skill_type="checkpoint"
        ),
        PromptDocument(
            "skill", "mode-a", "skills/mode-a", "Mode-shift body", skill_type="mode-shift"
        ),
        PromptDocument(
            "skill", "guard-a", "skills/guard-a", "Guardrail body", skill_type="guardrail"
        ),
        PromptDocument(
            "skill", "method-b", "skills/method-b", "Method B body", skill_type="method"
        ),
        PromptDocument(
            "skill", "prin-a", "skills/prin-a", "Principle body", skill_type="principle"
        ),
    )

    rendered = render_system_instruction_blocks(_empty_content(supplemental_documents=docs))

    assert f"## Method\n{_METHOD_SUBTITLE}\n\nMethod A body\n\nMethod B body" in rendered
    assert rendered.count("## Method") == 1

    positions = [
        rendered.index("## Principle"),
        rendered.index("## Guardrail"),
        rendered.index("## Mode-shift"),
        rendered.index("## Checkpoint"),
        rendered.index("## Method"),
        rendered.index("## Reference"),
        rendered.index("## Custom"),
    ]
    assert positions == sorted(positions)


def test_available_method_skill_header_and_sort_order() -> None:
    skills = (
        AvailableSkillEntry(name="ref-a", description="ref", skill_type="reference"),
        AvailableSkillEntry(name="method-a", description="method", skill_type="method"),
        AvailableSkillEntry(name="custom-a", description="custom", skill_type="custom"),
        AvailableSkillEntry(name="check-a", description="check", skill_type="checkpoint"),
        AvailableSkillEntry(name="mode-a", description="mode", skill_type="mode-shift"),
        AvailableSkillEntry(name="guard-a", description="guard", skill_type="guardrail"),
        AvailableSkillEntry(name="prin-a", description="prin", skill_type="principle"),
    )

    rendered = _render_available_skills_block(skills)

    assert rendered.startswith("# Available Skills\n\nNot yet loaded.")
    assert f"## Method\n{_METHOD_SUBTITLE}\n- method-a" in rendered

    positions = [
        rendered.index("## Principle"),
        rendered.index("## Guardrail"),
        rendered.index("## Mode-shift"),
        rendered.index("## Checkpoint"),
        rendered.index("## Method"),
        rendered.index("## Reference"),
        rendered.index("## Custom"),
    ]
    assert positions == sorted(positions)
