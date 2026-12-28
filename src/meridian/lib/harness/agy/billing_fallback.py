"""Profile delivery kept in case Google bills custom agents differently again.

Only `[harness.agy] custom_agent = false` selects this fallback. The hook also
recognizes persisted profile blocks from conversations that used that setting, so a
resume or compaction keeps their delivery mode. Missing native agent files are an
ordinary launch case, handled outside this module.
"""

from __future__ import annotations

import os
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, cast

if TYPE_CHECKING:
    from meridian.lib.harness.agy.context import Segment

_DELIVER_PROFILE_ENV = "_MERIDIAN_AGY_DELIVER_PROFILE"


class _BillingFallback:
    def launch_env(self, agent: str | None) -> dict[str, str]:
        return {_DELIVER_PROFILE_ENV: "1"} if agent else {}

    def profile(self, cwd: Path, segment: Segment, agent: Callable[[], str | None]) -> str | None:
        from meridian.lib.harness.agy.state import is_safe_id

        if segment.held_profile:
            return None
        starts_here = not segment.answered and os.environ.get(_DELIVER_PROFILE_ENV)
        if segment.profile is None and not starts_here:
            return None
        name = agent()
        if name is None or not is_safe_id(name):
            return None
        block = self.profile_block(cwd, name)
        if block is None:
            raise ValueError(f"profile {name!r}: no installed profile has that name")
        return block

    def profile_block(self, cwd: Path, name: str) -> str | None:
        """The profile *name* as the hook injects it, or None when no Mars layer has it.

        Mars resolves the agent from *cwd*, as a launch does (``mars agents show``), with every
        layer's skill edits applied. Its skills come in the wording, paragraphs and order of the
        agent file Mars writes for ``agy`` (``compiler/agents/lower.rs``): the full text of the
        loaded ones, duplicates dropped, and a skill in both lists loaded. The text is the copy
        installed in ``.agy/skills/``, a personal one included, and a skill with none there is
        named for ``agy`` to load.
        """

        from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
        from meridian.lib.harness.agy.content import close_open_fence
        from meridian.lib.harness.agy.context import PROFILE_HEADING
        from meridian.lib.ops.mars import mars_agent_view

        try:
            view = mars_agent_view(cwd, name)
        except MarsAgentNotFoundError:
            return None
        skills = cast("dict[str, list[str]]", view.row.get("skills_structured") or {})
        load = tuple(dict.fromkeys(skills.get("load", ())))
        available = tuple(
            skill for skill in dict.fromkeys(skills.get("available", ())) if skill not in load
        )
        texts = {
            skill: close_open_fence(text.replace("\r\n", "\n").replace("\r", "\n"))
            for skill in load
            if (text := _installed_skill(cwd, skill)) is not None
        }
        to_load = tuple(skill for skill in load if skill not in texts)
        parts = [
            f"{PROFILE_HEADING}{name}",
            f"You are running as the Meridian agent profile `{name}`. These instructions apply "
            "for the whole conversation.",
            view.profile.body.strip(),
        ]
        if to_load:
            parts.append(
                "Load these skills before starting, unless they are already in your context: "
                f"{_skill_refs(to_load)}."
            )
        if available:
            parts.append(
                "Additional skills are available if relevant to the task (check their "
                f"descriptions before loading): {_skill_refs(available)}."
            )
        if texts:
            parts.append(
                "The full text of the skills below is already loaded. Relative paths in a skill "
                "start from its `Files` folder, which is given from the project root."
            )
            parts += (
                f"# Skill: /{skill} (loaded)\n\nFiles: `.agy/skills/{skill}/`\n\n{text}"
                if text
                else f"# Skill: /{skill} (loaded)\n\nFiles: `.agy/skills/{skill}/`"
                for skill, text in texts.items()
            )
        return "\n\n".join(part for part in parts if part)


def _installed_skill(cwd: Path, skill: str) -> str | None:
    """The body of *skill*'s copy in ``.agy/skills/``, or None without a readable one."""

    import frontmatter  # pyright: ignore[reportMissingTypeStubs]  # No stubs upstream.
    from yaml import YAMLError

    from meridian.lib.harness.agy.state import is_safe_id

    # A profile's skill names are free text, so one could name a path outside the folder.
    if not is_safe_id(skill):
        return None
    try:
        document = (cwd / ".agy" / "skills" / skill / "SKILL.md").read_text(encoding="utf-8")
        return frontmatter.loads(document).content.strip()
    except (OSError, ValueError, YAMLError):
        return None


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
