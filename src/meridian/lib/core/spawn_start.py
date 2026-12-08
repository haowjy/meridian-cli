from __future__ import annotations

import re
from dataclasses import dataclass
from typing import TYPE_CHECKING
from uuid import UUID

from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot

if TYPE_CHECKING:
    from pydantic import JsonValue


@dataclass(frozen=True)
class SpawnStartMetadata:
    forked_from_history_id: UUID | None = None
    desc: str | None = None
    work_id: str | None = None
    goal: str | None = None
    launch_policy_snapshot: LaunchPolicySnapshot | None = None
    usage_seed: dict[str, JsonValue] | None = None
    """The source launch's ``harness_cumulative`` when this spawn resumes the source's native
    session (a fork): the first launch's usage is counted from there."""


_PROMPT_LABEL_MAX_CHARS = 120
_MARKDOWN_HEADING = re.compile(r"^#{1,6}\s+(\S.*)$")
_FENCE_OPEN = re.compile(r"^(`{3,}|~{3,})")


def _prose_lines(prompt: str) -> list[str]:
    """The prompt's non-empty lines outside fenced code blocks, where `#` is a comment."""

    lines: list[str] = []
    fence: str | None = None
    for raw in prompt.splitlines():
        line = raw.strip()
        if fence is not None:
            if line.startswith(fence) and not line.strip(fence[0]):
                fence = None
        elif match := _FENCE_OPEN.match(line):
            fence = match.group(1)
        elif line:
            lines.append(line)
    return lines


def compact_prompt_summary(prompt: str) -> str | None:
    """A prompt's label: its first Markdown heading, else its first line, cut to 120 chars.

    Fenced code blocks are skipped, so a prompt that is all code gets no label.
    """

    lines = _prose_lines(prompt)
    if not lines:
        return None
    heading = next(
        (match.group(1) for line in lines if (match := _MARKDOWN_HEADING.match(line))),
        None,
    )
    label = " ".join((heading or lines[0]).split()).rstrip("#").strip()
    if len(label) <= _PROMPT_LABEL_MAX_CHARS:
        return label
    return f"{label[: _PROMPT_LABEL_MAX_CHARS - 3].rstrip()}..."


def derive_display_label(
    *,
    goal: str | None,
    desc: str | None,
    prompt: str,
) -> str | None:

    if (goal or desc or "").strip():
        return None
    return compact_prompt_summary(prompt)


def resolve_spawn_display_label(
    goal: str | None,
    desc: str | None,
    display_label: str | None,
) -> str | None:

    label = (goal or desc or display_label or "").strip()
    return label or None
