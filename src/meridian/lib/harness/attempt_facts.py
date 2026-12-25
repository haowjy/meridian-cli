"""Bounded facts of one attempt, folded before delivery; never a second journal."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Literal

from meridian.lib.core.domain import TokenUsage
from meridian.lib.state.permission_journal import PermissionDenial
from meridian.lib.state.usage_limit import UsageLimit

type ReportStep = Literal["capture", "add", "skip_reply", "clear", "keep"]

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
    _reply_pending: bool = field(default=False, init=False)
    native_turn_ids: tuple[str, ...] = ()
    usage: TokenUsage | None = None
    failure: HarnessFailure | None = None
    usage_limit: UsageLimit | None = None
    """The limit behind the last model error; a later turn that works clears it."""
    incomplete: bool = False
    text_capped: bool = False
    completion_text_capped: bool = False
    permission_denials: list[PermissionDenial] = field(default_factory=list[PermissionDenial])
    """Calls the harness refused under the profile's policy; finalization journals them."""
    warnings: list[str] = field(default_factory=list[str])
    """Where the harness ran differently from what the launch asked for; the report carries them."""

    def set_text(self, text: str) -> None:
        self.final_text, self.text_capped = _capped(text)
        self._reply_pending = True

    def observe(self, session_id: str | None) -> None:
        if self.first_session_id is None and session_id:
            self.first_session_id = session_id

    def update_report(self, step: ReportStep) -> None:
        if step == "keep":
            return
        if step == "clear":
            self.completion_text = None
            self.completion_text_capped = False
            return
        # Keep the last text for fallback, but a later silent turn must not report it again.
        reply = self.final_text if self._reply_pending else None
        self._reply_pending = False
        if step == "skip_reply" or reply is None:
            return
        if step == "add" and self.completion_text is not None:
            if self.completion_text_capped:
                return
            joined = f"{self.completion_text}\n\n---\n\n{reply}"
            self.completion_text, over = _capped(joined)
            self.completion_text_capped = self.text_capped or over
            return
        self.completion_text = reply
        self.completion_text_capped = self.text_capped

    @property
    def report_text_capped(self) -> bool:
        return self.completion_text_capped if self.completion_text is not None else self.text_capped
