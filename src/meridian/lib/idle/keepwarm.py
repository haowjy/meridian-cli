"""Pure idle prompt policy: keepwarm cycle transitions, prompt rendering, and reply parsing.

Owned by Meridian core for every harness (Claude mod over CLI JSON, agy sidecar in-process).
"""

from __future__ import annotations

import re
import uuid
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Literal

from meridian.lib.harness.idle_types import FormatIdlePrompt, IdlePromptContent
from meridian.lib.state.idle_store import IdleState, KeepwarmState, PendingPrompt, PromptKind

STOP = "stop-waiting"
COMPACT = "compact-now"
Choice = Literal["stop-waiting", "compact-now"]
COMPACT_QUIET_MS = 10_000
# Every check before a prompt stops this long before the cache would expire.
EXPIRY_MARGIN_MS = 60_000
NO_PROMPTS_REASON = "Meridian has no more idle prompts for this stretch."
COLD_REASON = "It is too late to send an idle prompt before the cache goes cold."
STOP_REASON = "You chose stop-waiting."

COMPACT_INSTRUCTIONS = (
    "If the session has a work item (`meridian work show`), it holds the current state of the "
    "work; do not repeat it. Keep what it does not: the user's latest requests in their own "
    "words, anything not yet recorded there, and what is needed to pick up where the "
    "conversation stopped."
)

_CHOICE_LINE_RE = re.compile(
    rf"""
    ^\s*
    (?:[-*]\s+)?
    ["'\u2018\u201c`*_]*
    (?P<choice>{re.escape(STOP)}|{re.escape(COMPACT)})
    (?:
        \.?["'\u2019\u201d`*_]*\.?\s*$
        |
        ["'\u2019\u201d`*_]*\s*(?::|\u2014|\u2013|-\s).*$
    )
    """,
    re.IGNORECASE | re.VERBOSE,
)
_REMINDER_TASK = (
    "This turn keeps your prompt cache warm while the user is away; it is about to expire. "
    "Run `meridian work show`. If this session has a work item, update its recorded state in "
    "place: status, decisions with their reasons, open questions, promises to other sessions, "
    "where you stopped. If nothing changed, or there is no work item, write nothing."
)
_CHOICES_INTRO = "Then end your reply with a last line that is exactly one of:"


def reply_choice(reply: str) -> Choice | None:
    """Parse a choice at the start of the last non-empty line.

    Tolerates bullets, quotes, markdown emphasis, trailing periods, and an
    explanation after a colon or dash separator while rejecting prose or
    negations such as ``compact-now is not needed`` or ``I will not compact-now``.
    """

    lines = reply.strip().splitlines()
    if not lines:
        return None
    match = _CHOICE_LINE_RE.match(lines[-1])
    if match is None:
        return None
    choice = match.group("choice").lower()
    if choice == STOP:
        return STOP
    if choice == COMPACT:
        return COMPACT
    return None


def _prompt_choices(*, stop_offered: bool, compact_offered: bool) -> tuple[str, ...]:
    choices: list[str] = []
    if compact_offered:
        choices.append(
            f"- {COMPACT}: what you need to resume is recorded, or fits in the compaction "
            "summary. Meridian compacts the conversation now, while the cache is warm, and the "
            "user returns to a small context. With a work item, update it first; without one, "
            "nothing needs updating."
        )
    if stop_offered:
        choices.append(
            f"- {STOP}: ends this stretch's pings; you accept the cache going cold "
            "before the user returns."
        )
    return tuple(choices)


def _default_format_prompt(prompt: IdlePromptContent) -> str:
    """Neutral harness-free prompt text when a harness provides no formatter."""

    if prompt.kind == "ping":
        body = "Keepwarm ping. Waiting for the user, keeping warm."
        if prompt.stop_offered:
            body += (
                f" To end this stretch's pings, end your reply with a last line that is "
                f"exactly {STOP}: you then accept the cache going cold before the user returns."
            )
        return body
    base = f"State reminder. {prompt.reminder_task}"
    if not prompt.choices:
        return base
    return f"{base} {prompt.choices_intro}\n" + "\n".join(
        [*prompt.choices, "- anything else: keep waiting with the conversation as it is."]
    )


def render_prompt(
    kind: PromptKind,
    *,
    nonce: str,
    stop_offered: bool,
    compact_offered: bool,
    format_prompt: FormatIdlePrompt | None = None,
) -> str:
    """Render one idle prompt (keepwarm ping or state reminder) using core policy text."""

    content = IdlePromptContent(
        kind=kind,
        nonce=nonce,
        stop_offered=stop_offered,
        stop_word=STOP,
        reminder_task=_REMINDER_TASK,
        choices=_prompt_choices(stop_offered=stop_offered, compact_offered=compact_offered),
        choices_intro=_CHOICES_INTRO,
    )
    formatter = format_prompt if format_prompt is not None else _default_format_prompt
    return formatter(content)


def next_kind(kw: KeepwarmState) -> PromptKind | None:
    """What the stretch sends next: an owed reminder first, else a ping while slots remain."""

    if kw.ended or (kw.on and kw.sent >= kw.limit):
        return None
    if kw.reminder_owed:
        return "reminder"
    return "ping" if kw.on else None


def _derived_lead_ms(idle_state: IdleState) -> int | None:
    if idle_state.schedule.warn_at is None or idle_state.idle_since_ms is None:
        return None
    lead = idle_state.schedule.warn_at - idle_state.idle_since_ms
    return lead if lead > 0 else None


def _ended(
    kw: KeepwarmState, *, clear_cold: bool = False, clear_pending: bool = False
) -> KeepwarmState:
    update: dict[str, object] = {
        "ended": True,
        "reminder_owed": False,
        "next_prompt_at_ms": None,
    }
    if clear_cold:
        update["cold_at_ms"] = None
    if clear_pending:
        update["pending_prompt"] = None
    return kw.model_copy(update=update)


def for_open_stretch(
    current: KeepwarmState | None,
    idle_state: IdleState,
    *,
    default_on: bool,
    limit: int,
    now_ms: int,
    lead_ms: int | None = None,
) -> KeepwarmState:
    """Return the active cycle for ``idle_state``, resetting if the stretch does not match."""

    effective_lead = (
        lead_ms if lead_ms is not None and lead_ms > 0 else _derived_lead_ms(idle_state)
    )
    if current is None or current.stretch != idle_state.stretch:
        override = current.keepwarm_override if current is not None else None
        return KeepwarmState(
            harness=idle_state.harness,
            session=idle_state.session,
            keepwarm_override=override,
            stretch=idle_state.stretch,
            on=default_on if override is None else override,
            limit=limit,
            lead_ms=effective_lead,
            updated_at_ms=now_ms,
        )
    if current.lead_ms is None and effective_lead is not None:
        return current.model_copy(update={"lead_ms": effective_lead})
    return current


@dataclass(frozen=True)
class ArmPromptOutcome:
    prompt_action: Literal["schedule", "compact", "end"] | None = None
    next_prompt_at: int | None = None
    prompt_cold_at: int | None = None
    prompt_kind: PromptKind | None = None
    compact_deadline_ms: int | None = None
    compact_instructions: str | None = None
    end_reason: str | None = None


@dataclass(frozen=True)
class WarnPromptOutcome:
    prompt_action: Literal["send", "end"] | None = None
    prompt_kind: PromptKind | None = None
    prompt_cold_at: int | None = None
    end_reason: str | None = None


@dataclass(frozen=True)
class ClaimResult:
    action: Literal["send", "skip", "end"]
    reason: str | None = None
    kind: PromptKind | None = None
    nonce: str | None = None
    slot: int | None = None
    text: str | None = None
    stop_offered: bool | None = None
    compact_offered: bool | None = None
    compact_skip_reason: str | None = None

    def to_wire(self) -> dict[str, object]:
        if self.action == "skip":
            return {"action": "skip", "reason": self.reason}
        if self.action == "end":
            return {
                "action": "end",
                "reason": self.reason,
            }
        return {
            "action": "send",
            "kind": self.kind,
            "nonce": self.nonce,
            "slot": self.slot,
            "text": self.text,
            "stop_offered": bool(self.stop_offered),
            "compact_offered": bool(self.compact_offered),
            "compact_skip_reason": self.compact_skip_reason,
        }


@dataclass(frozen=True)
class EndPromptsResult:
    ended: bool
    reason: str | None = None

    def to_wire(self) -> dict[str, object]:
        payload: dict[str, object] = {"ended": self.ended}
        if self.reason is not None:
            payload["reason"] = self.reason
        return payload


@dataclass(frozen=True)
class KeepwarmStatusResult:
    on: bool
    sent: int
    limit: int
    stretch: int | None = None
    next_prompt_at: int | None = None
    prompt_cold_at: int | None = None
    prompt_kind: PromptKind | None = None

    def to_wire(self) -> dict[str, object]:
        payload: dict[str, object] = {
            "on": self.on,
            "sent": self.sent,
            "limit": self.limit,
        }
        if self.stretch is not None:
            payload["stretch"] = self.stretch
        if (
            self.next_prompt_at is not None
            and self.prompt_cold_at is not None
            and self.prompt_kind is not None
        ):
            payload["next_prompt_at"] = self.next_prompt_at
            payload["prompt_cold_at"] = self.prompt_cold_at
            payload["prompt_kind"] = self.prompt_kind
        return payload


def on_arm(
    current: KeepwarmState | None,
    idle_state: IdleState,
    *,
    default_on: bool,
    limit: int,
    warn_minutes: int,
    warn_at: int | None,
    now_ms: int,
    prompt_nonce: str | None = None,
    prompt_replies: Sequence[str] = (),
) -> tuple[KeepwarmState, ArmPromptOutcome]:
    """Update keepwarm state on ``idle arm`` and decide any prompt follow-up."""

    lead_ms = warn_at - now_ms if warn_at is not None and warn_at > now_ms else None
    kw = for_open_stretch(
        current,
        idle_state,
        default_on=default_on,
        limit=limit,
        now_ms=now_ms,
        lead_ms=lead_ms,
    )

    if (
        prompt_nonce is not None
        and kw.pending_prompt is not None
        and kw.pending_prompt.nonce == prompt_nonce
    ):
        pending = kw.pending_prompt
        kw = kw.model_copy(update={"pending_prompt": None})
        if not kw.ended:
            choice = next(
                (
                    parsed
                    for reply in prompt_replies
                    if (parsed := reply_choice(reply)) == STOP
                    or (parsed == COMPACT and pending.compact_offered)
                ),
                None,
            )
            if choice == COMPACT:
                kw = _ended(kw, clear_cold=True)
                warn_ms = warn_minutes * 60_000
                deadline = (
                    now_ms + kw.lead_ms + warn_ms - EXPIRY_MARGIN_MS
                    if kw.lead_ms is not None and warn_ms > EXPIRY_MARGIN_MS
                    else None
                )
                return kw, ArmPromptOutcome(
                    prompt_action="compact",
                    compact_deadline_ms=deadline,
                    compact_instructions=COMPACT_INSTRUCTIONS,
                )
            if choice == STOP:
                return _ended(kw, clear_cold=True), ArmPromptOutcome(
                    prompt_action="end",
                    end_reason=STOP_REASON,
                )
            if next_kind(kw) is None:
                return _ended(kw, clear_cold=True), ArmPromptOutcome(
                    prompt_action="end",
                    end_reason=NO_PROMPTS_REASON,
                )

    due_kind = next_kind(kw)
    if (
        not kw.ended
        and kw.warned
        and kw.lead_ms is not None
        and due_kind is not None
        and warn_at is None
    ):
        next_at = now_ms + kw.lead_ms
        cold_at = next_at + warn_minutes * 60_000 - EXPIRY_MARGIN_MS
        kw = kw.model_copy(update={"next_prompt_at_ms": next_at, "cold_at_ms": cold_at})
        return kw, ArmPromptOutcome(
            prompt_action="schedule",
            next_prompt_at=next_at,
            prompt_cold_at=cold_at,
            prompt_kind=due_kind,
        )

    if kw.next_prompt_at_ms is not None:
        kw = kw.model_copy(update={"next_prompt_at_ms": None})
    return kw, ArmPromptOutcome()


def on_warn(
    current: KeepwarmState | None,
    idle_state: IdleState,
    *,
    default_on: bool,
    limit: int,
    warn_minutes: int,
    state_reminder: bool,
    now_ms: int,
) -> tuple[KeepwarmState, WarnPromptOutcome]:
    """Update keepwarm state when ``fire warn`` acts."""

    kw = for_open_stretch(
        current,
        idle_state,
        default_on=default_on,
        limit=limit,
        now_ms=now_ms,
    )
    due_at = idle_state.schedule.warn_at if idle_state.schedule.warn_at is not None else now_ms
    cold_at = due_at + warn_minutes * 60_000 - EXPIRY_MARGIN_MS
    kw = kw.model_copy(
        update={
            "warned": True,
            "reminder_owed": kw.reminder_owed or state_reminder,
            "cold_at_ms": cold_at,
            "next_prompt_at_ms": None,
        }
    )
    kind = next_kind(kw)
    if kind is not None:
        return kw, WarnPromptOutcome(
            prompt_action="send",
            prompt_kind=kind,
            prompt_cold_at=cold_at,
        )
    kw = kw.model_copy(update={"ended": True, "reminder_owed": False})
    return kw, WarnPromptOutcome()


def claim(
    current: KeepwarmState | None,
    idle_state: IdleState | None,
    *,
    stretch: int,
    warn_minutes: int,
    compact_min_tokens: int,
    now_ms: int,
    context_tokens: int | None = None,
    small_reason: str | None = None,
    can_compact: bool = True,
    compact_unavailable_reason: str | None = None,
    format_prompt: FormatIdlePrompt | None = None,
) -> tuple[KeepwarmState | None, ClaimResult]:
    """Reserve and render the next due idle prompt, or skip/end if no longer eligible."""

    if idle_state is None or not idle_state.stretch_open or idle_state.stretch != stretch:
        return None, ClaimResult(action="skip", reason="stretch-closed")
    if current is None or current.stretch != stretch or not current.warned or current.ended:
        return None, ClaimResult(action="skip", reason="no-prompt-due")
    kind = next_kind(current)
    if kind is None:
        return None, ClaimResult(action="skip", reason="no-prompt-due")
    if small_reason is not None:
        # Before the cold check: a small session may go cold, so being late ends nothing. The
        # prompt stays owed with no time set, and the next turn's arm schedules it.
        return (
            current.model_copy(update={"next_prompt_at_ms": None}),
            ClaimResult(action="skip", reason=small_reason),
        )

    if warn_minutes * 60_000 <= EXPIRY_MARGIN_MS or (
        current.cold_at_ms is not None and now_ms >= current.cold_at_ms
    ):
        return _ended(current), ClaimResult(action="end", reason=COLD_REASON)

    compact_offered = False
    compact_skip_reason: str | None = None
    if kind == "reminder":
        if not can_compact:
            compact_skip_reason = compact_unavailable_reason or "compaction unavailable"
        elif context_tokens is None:
            compact_skip_reason = "context token count unavailable"
        elif context_tokens < compact_min_tokens:
            compact_skip_reason = (
                f"context {context_tokens} tokens below compact_min_tokens {compact_min_tokens}"
            )
        else:
            compact_offered = True

    slot = current.sent + 1 if current.on else 0
    new_sent = slot if current.on else current.sent
    nonce = uuid.uuid4().hex[:12]
    text = render_prompt(
        kind,
        nonce=nonce,
        stop_offered=current.on,
        compact_offered=compact_offered,
        format_prompt=format_prompt,
    )
    updated = current.model_copy(
        update={
            "sent": new_sent,
            "reminder_owed": False,
            "next_prompt_at_ms": None,
            "pending_prompt": PendingPrompt(
                nonce=nonce,
                kind=kind,
                compact_offered=compact_offered,
                slot=slot,
                claimed_at_ms=now_ms,
            ),
        }
    )
    return updated, ClaimResult(
        action="send",
        kind=kind,
        nonce=nonce,
        slot=slot,
        text=text,
        stop_offered=current.on,
        compact_offered=compact_offered,
        compact_skip_reason=compact_skip_reason,
    )


def end(
    current: KeepwarmState | None,
    idle_state: IdleState | None,
    *,
    stretch: int,
    reason: str,
) -> tuple[KeepwarmState | None, EndPromptsResult]:
    """End prompts for ``stretch`` (auto-compaction)."""

    if (
        idle_state is None
        or not idle_state.stretch_open
        or idle_state.stretch != stretch
        or current is None
        or current.stretch != stretch
        or current.ended
    ):
        return None, EndPromptsResult(ended=False)
    return _ended(current, clear_pending=True), EndPromptsResult(ended=True, reason=reason)


def status_result(
    current: KeepwarmState | None,
    idle_state: IdleState | None,
    *,
    default_on: bool,
    limit: int,
) -> KeepwarmStatusResult:
    """Build the status reply for ``keepwarm status|on|off|toggle``."""

    override = current.keepwarm_override if current is not None else None
    effective_on = default_on if override is None else override
    if idle_state is None or not idle_state.stretch_open:
        return KeepwarmStatusResult(on=effective_on, sent=0, limit=limit, stretch=None)
    if current is None or current.stretch != idle_state.stretch:
        return KeepwarmStatusResult(
            on=effective_on,
            sent=0,
            limit=limit,
            stretch=idle_state.stretch,
        )
    due_kind = next_kind(current)
    scheduled = (
        current.warned
        and not current.ended
        and "warn" in idle_state.done
        and due_kind is not None
        and current.next_prompt_at_ms is not None
        and current.cold_at_ms is not None
    )
    return KeepwarmStatusResult(
        on=current.on,
        sent=current.sent,
        limit=current.limit,
        stretch=current.stretch,
        next_prompt_at=current.next_prompt_at_ms if scheduled else None,
        prompt_cold_at=current.cold_at_ms if scheduled else None,
        prompt_kind=due_kind if scheduled else None,
    )


def control(
    current: KeepwarmState | None,
    idle_state: IdleState | None,
    *,
    harness: str,
    session: str,
    action: Literal["status", "on", "off", "toggle"],
    default_on: bool,
    limit: int,
    now_ms: int,
) -> tuple[KeepwarmState | None, KeepwarmStatusResult]:
    """Read or update the session's keepwarm setting."""

    if action == "status":
        return None, status_result(current, idle_state, default_on=default_on, limit=limit)

    open_idle = idle_state if idle_state is not None and idle_state.stretch_open else None
    matches = open_idle is not None and current is not None and current.stretch == open_idle.stretch
    override = current.keepwarm_override if current is not None else None
    current_on = (
        current.on
        if matches and current is not None
        else (default_on if override is None else override)
    )
    new_on = (not current_on) if action == "toggle" else (action == "on")

    if open_idle is not None:
        base = for_open_stretch(current, open_idle, default_on=new_on, limit=limit, now_ms=now_ms)
        updated = base.model_copy(update={"keepwarm_override": new_on, "on": new_on})
    else:
        updated = KeepwarmState(
            harness=harness,
            session=session,
            keepwarm_override=new_on,
            on=new_on,
            limit=limit,
            updated_at_ms=now_ms,
        )
    return updated, status_result(updated, idle_state, default_on=default_on, limit=limit)


__all__ = [
    "COLD_REASON",
    "COMPACT",
    "COMPACT_INSTRUCTIONS",
    "COMPACT_QUIET_MS",
    "EXPIRY_MARGIN_MS",
    "NO_PROMPTS_REASON",
    "STOP",
    "STOP_REASON",
    "ArmPromptOutcome",
    "Choice",
    "ClaimResult",
    "EndPromptsResult",
    "KeepwarmStatusResult",
    "WarnPromptOutcome",
    "claim",
    "control",
    "end",
    "for_open_stretch",
    "next_kind",
    "on_arm",
    "on_warn",
    "render_prompt",
    "reply_choice",
    "status_result",
]
