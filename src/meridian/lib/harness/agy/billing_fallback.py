"""Profile delivery kept in case Google bills custom agents differently again.

Only `[harness.agy] custom_agent = false` selects this fallback. The hook also
recognizes persisted profile blocks from conversations that used that setting, so a
resume or compaction keeps their delivery mode. Missing native agent files are an
ordinary launch case, handled outside this module.
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import TYPE_CHECKING, cast

if TYPE_CHECKING:
    from meridian.lib.harness.agy.context import Segment

_DELIVER_PROFILE_ENV = "_MERIDIAN_AGY_DELIVER_PROFILE"


class _BillingFallback:
    def launch_env(self, agent: str | None) -> dict[str, str]:
        return {_DELIVER_PROFILE_ENV: "1"} if agent else {}

    def profile(self, cwd: Path, segment: Segment) -> str | None:
        from meridian.lib.harness.agy.state import AGENT_ENV, is_safe_id

        if segment.held_profile:
            return None
        name = segment.profile
        if name is None and not segment.answered and os.environ.get(_DELIVER_PROFILE_ENV):
            name = os.environ.get(AGENT_ENV) or None
        if name is None or not is_safe_id(name):
            return None
        block = self.profile_block(cwd, name)
        if block is None:
            raise ValueError(f"profile {name!r}: no installed profile has that name")
        return block

    def profile_block(self, cwd: Path, name: str) -> str | None:
        """The profile *name* as the hook injects it, or None when no Mars layer has it.

        Mars resolves the agent from *cwd*, as a launch does (``mars agents show``), with every
        layer's skill edits applied. Its skills are named in the wording, paragraphs and order
        of the agent file Mars writes for ``agy`` (``compiler/agents/lower.rs``): duplicates
        dropped, and a skill in both lists loaded. ``agy`` lists them and loads them from
        ``.agy/skills/``.
        """

        from meridian.lib.catalog.agent import parse_agent_profile
        from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
        from meridian.lib.harness.agy.context import PROFILE_HEADING
        from meridian.lib.ops.mars import mars_agent_view

        try:
            row = mars_agent_view(cwd, name).row
        except MarsAgentNotFoundError:
            return None
        profile = parse_agent_profile(Path(cast("str", row["source_path"])))
        skills = cast("dict[str, list[str]]", row.get("skills_structured") or {})
        load = tuple(dict.fromkeys(skills.get("load", ())))
        available = tuple(
            skill for skill in dict.fromkeys(skills.get("available", ())) if skill not in load
        )
        parts = [
            f"{PROFILE_HEADING}{name}",
            f"You are running as the Meridian agent profile `{name}`. These instructions apply "
            "for the whole conversation.",
            profile.body.strip(),
        ]
        if load:
            parts.append(
                "Load these skills before starting, unless they are already in your context: "
                f"{_skill_refs(load)}."
            )
        if available:
            parts.append(
                "Additional skills are available if relevant to the task (check their "
                f"descriptions before loading): {_skill_refs(available)}."
            )
        return "\n\n".join(part for part in parts if part)


def _skill_refs(skills: tuple[str, ...]) -> str:
    return ", ".join(f"/{skill}" for skill in skills)


_FALLBACK = _BillingFallback()


def billing_fallback(
    custom_agent: bool | None = None, *, segment: Segment | None = None
) -> _BillingFallback | None:
    """The single branch between native agents and explicit fallback delivery.

    Launch and sync callers supply the setting; a hook reads the launch marker or
    its conversation's recorded fallback mode instead of the process's current config.
    """
    if custom_agent is None:
        custom_agent = not (os.environ.get(_DELIVER_PROFILE_ENV) or (segment and segment.profile))
    return None if custom_agent else _FALLBACK
