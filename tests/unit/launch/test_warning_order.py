from __future__ import annotations

from meridian.lib.launch.context import _build_composition_warnings
from meridian.lib.launch.launch_types import CompositionWarning
from meridian.lib.launch.policies import _policy_warnings


def test_route_warning_leads_whichever_path_gathered_it() -> None:
    """The pause line comes first, ahead of a request's note and a replay's later additions."""

    policy = (
        *_policy_warnings(profile_warning="profile", model_warning="route"),
        CompositionWarning(code="project_tool_rules_agent", message="rules"),
        CompositionWarning(code="model_warning", message="replayed route"),
    )
    warnings = _build_composition_warnings(
        request_warning="task dir set aside",
        policy_warnings=policy,
        missing_skills_warning="skills",
        continuation_warning="continued",
    )

    assert [w.message for w in warnings] == [
        "route\nprofile",
        "replayed route",
        "task dir set aside",
        "rules",
        "skills",
        "continued",
    ]
