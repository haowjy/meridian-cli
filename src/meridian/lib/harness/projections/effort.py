"""Harness-native spelling of the effort level Mars resolved.

Mars moves effort to a level the model and harness take, so nothing here clamps. ``none``
is reasoning off; Codex's projector passes the level through as ``model_reasoning_effort``
and Pi spells ``none`` as ``off``.
"""

from __future__ import annotations

from meridian.lib.core.permission_policy import EnforcementReport, ReportLine
from meridian.lib.launch.launch_types import ResolvedLaunchSpec


def project_pi_thinking_level(effort: str | None) -> str | None:
    """Return Pi's ``--thinking`` value: Mars's level, with ``none`` spelled ``off``."""

    level = (effort or "").strip().lower()
    return ("off" if level == "none" else level) or None


def opencode_effort_report(spec: ResolvedLaunchSpec) -> EnforcementReport:

    effort = (spec.effort or "").strip()
    if not effort:
        return ()
    note = f"not applied for OpenCode {'TUI' if spec.interactive else 'streaming'}"
    return (ReportLine(f"effort: {effort}", "unsupported", note),)


__all__ = [
    "opencode_effort_report",
    "project_pi_thinking_level",
]
