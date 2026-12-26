"""The visible first turn of a fresh Codex primary.

Codex names an untitled thread after its first message, so this line is also what the TUI's
``thread-name`` status-line item shows: it carries the IDs the person needs.
"""

from __future__ import annotations

import re
from typing import Final

BOOTSTRAP_TURN_PROMPT: Final[str] = "Meridian started"
_BOOTSTRAP_PATTERN: Final = re.compile(
    re.escape(BOOTSTRAP_TURN_PROMPT) + r"(?: \((?:agent|chat): \S[^\n]*\))?"
)


def bootstrap_turn_prompt(agent_name: str | None, chat_id: str | None) -> str:
    details = ", ".join(
        f"{label}: {value.strip()}"
        for label, value in (("agent", agent_name), ("chat", chat_id))
        if value and value.strip()
    )
    return f"{BOOTSTRAP_TURN_PROMPT} ({details})" if details else BOOTSTRAP_TURN_PROMPT


def is_bootstrap_turn_prompt(value: object) -> bool:
    return isinstance(value, str) and _BOOTSTRAP_PATTERN.fullmatch(value) is not None


__all__ = [
    "BOOTSTRAP_TURN_PROMPT",
    "bootstrap_turn_prompt",
    "is_bootstrap_turn_prompt",
]
