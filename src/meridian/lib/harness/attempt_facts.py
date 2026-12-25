"""Bounded facts of one attempt, folded before delivery; never a second journal."""

from __future__ import annotations

from dataclasses import dataclass, field

from meridian.lib.core.domain import TokenUsage
from meridian.lib.state.permission_journal import PermissionDenial

_TEXT_LIMIT = 1024 * 1024


def _capped(text: str) -> tuple[str, bool]:
    encoded = text.encode("utf-8")
    return encoded[:_TEXT_LIMIT].decode("utf-8", errors="ignore"), len(encoded) > _TEXT_LIMIT


@dataclass(frozen=True)
class HarnessFailure:
    message: str
    kind: str


@dataclass
class AttemptFacts:
    first_session_id: str | None = None
    output_seen: bool = False
    final_text: str | None = None
    completion_text: str | None = None
    native_turn_ids: tuple[str, ...] = ()
    usage: TokenUsage | None = None
    failure: HarnessFailure | None = None
    incomplete: bool = False
    text_capped: bool = False
    completion_text_capped: bool = False
    permission_denials: list[PermissionDenial] = field(default_factory=list[PermissionDenial])
    """Calls the harness refused under the profile's policy; finalization journals them."""
    warnings: list[str] = field(default_factory=list[str])
    """Where the harness ran differently from what the launch asked for; the report carries them."""

    def set_text(self, text: str) -> None:
        self.final_text, self.text_capped = _capped(text)

    def observe(self, session_id: str | None) -> None:
        if self.first_session_id is None and session_id:
            self.first_session_id = session_id

    def capture_completion_candidate(self, *, add: bool = False) -> None:
        """Take the turn's reply as the report, or *add* it below the one already taken."""
        # Codex clears `final_text` at each command, so a `done`-only turn ends with none.
        if self.final_text is None:
            return
        if add and self.completion_text is not None:
            joined = f"{self.completion_text}\n\n---\n\n{self.final_text}"
            self.completion_text, over = _capped(joined)
            self.completion_text_capped = self.completion_text_capped or self.text_capped or over
            return
        self.completion_text = self.final_text
        self.completion_text_capped = self.text_capped

    def clear_completion_candidate(self) -> None:
        """Forget a report whose completion candidate was explicitly rearmed."""
        self.completion_text = None
        self.completion_text_capped = False

    @property
    def report_text_capped(self) -> bool:
        return self.completion_text_capped if self.completion_text is not None else self.text_capped
