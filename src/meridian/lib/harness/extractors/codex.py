from __future__ import annotations

import re
from collections.abc import Mapping
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, cast

from meridian.lib.core.domain import TokenUsage
from meridian.lib.harness.codex_rollout import resolve_codex_home
from meridian.lib.harness.common import coerce_optional_int, extract_codex_thread_id, extract_text
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.state.usage_limit import UsageLimit
from meridian.lib.utils.json_shapes import json_object

from .base import AttemptFold, HarnessExtractor

if TYPE_CHECKING:
    from pydantic import JsonValue


def _owned_session_id(payload: Mapping[str, object], event_type: str) -> str | None:
    if event_type.replace("/", ".") not in {"thread.started", "session_id"}:
        return None
    for key in ("thread_id", "threadId", "session_id"):
        value = payload.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    thread = payload.get("thread")
    if isinstance(thread, dict):
        value = cast("dict[str, object]", thread).get("id")
        if isinstance(value, str) and value.strip():
            return value.strip()
    return None


class CodexHarnessExtractor(HarnessExtractor[ResolvedLaunchSpec]):
    """Extractor implementation for Codex artifacts and events."""

    def detect_session_id_from_event(self, event: RawHarnessEvent) -> str | None:
        return _owned_session_id(event.payload, event.event_type)

    def create_fold(self, seed: Mapping[str, JsonValue] | None = None) -> AttemptFold:
        return CodexFold(self, seed=seed)


_QUOTA_ERRORS = frozenset(
    {
        "usageLimitExceeded",
        "apiKeySpendLimitExceeded",
        "projectSpendLimitExceeded",
        "organizationSpendLimitExceeded",
        "gatewaySpendLimitExceeded",
    }
)
# Codex reports a plan without Codex as ``usageLimitExceeded`` too; only the text differs.
_PLAN_WITHOUT_CODEX = "To use Codex with your ChatGPT plan"
# "try again at Dec 10th, 2026 2:38 AM", or the time alone for today, in this machine's zone.
_TRY_AGAIN_AT = re.compile(
    r"try again at (?:(\w{3} \d{1,2})(?:st|nd|rd|th), (\d{4}) )?(\d{1,2}:\d\d [AP]M)", re.IGNORECASE
)


def _reset_from_text(message: str) -> datetime | None:
    found = _TRY_AGAIN_AT.search(message)
    if found is None:
        return None
    day = f"{found[1]} {found[2]}" if found[1] else datetime.now().strftime("%b %d %Y")
    try:
        return datetime.strptime(f"{day} {found[3]}", "%b %d %Y %I:%M %p").astimezone(UTC)
    except ValueError:
        return None


class CodexFold(AttemptFold):
    main_thread_id: str | None = None
    account: str | None = None
    limit_type: str = ""
    spent_until: datetime | None = None
    """Reset time of the used-up plan window in Codex's last rate-limit update."""

    def bind_launch(self, spec: ResolvedLaunchSpec, *, env: Mapping[str, str], cwd: Path) -> None:
        self.account = str(resolve_codex_home(env))

    def accepts(self, kind: str, event: RawHarnessEvent) -> bool:
        thread_id = extract_codex_thread_id(event.payload)
        owners = (self.scope_session_id, self.main_thread_id)
        return not thread_id or all(not owner or owner == thread_id for owner in owners)

    def fold_event(self, kind: str, payload: Mapping[str, object]) -> None:
        facts = self.facts
        if kind == "account.ratelimits.updated":
            self._fold_rate_limits(json_object(payload.get("rateLimits")) or {})
        elif kind == "thread.started":
            provider = (json_object(payload.get("thread")) or {}).get("modelProvider")
            if isinstance(provider, str) and provider != "openai":
                self.account = provider
        elif kind == "turn.completed":
            facts.usage_limit = self._usage_limit(json_object(payload.get("turn")) or {})
        if kind == "turn.started" and self.main_thread_id is None:
            self.main_thread_id = extract_codex_thread_id(dict(payload))
        item = payload.get("item")
        if isinstance(item, dict):
            item = cast("dict[str, object]", item)
            item_type = str(item.get("type", "")).lower().replace("_", "")
            if kind == "item.completed" and item_type == "agentmessage":
                text = extract_text(item.get("text"))
                if text:
                    self.set_text(text, "codex_agent_message")
            elif kind == "item.started" and item_type == "commandexecution":
                facts.final_text = None
                self.text_source = None
        if kind == "thread.tokenusage.updated":
            token_usage = payload.get("tokenUsage") or _nested_get(payload, "payload", "tokenUsage")
            if isinstance(token_usage, dict):
                self._fold_thread_usage(cast("dict[str, object]", token_usage))
        elif kind == "turn.completed":
            usage = payload.get("usage") or _nested_get(payload, "payload", "usage")
            if isinstance(usage, dict):
                self.usage_is_specific = True
                facts.usage = _token_usage(cast("dict[str, object]", usage))

    def _fold_rate_limits(self, limits: Mapping[str, object]) -> None:
        self.limit_type = str(limits.get("rateLimitReachedType") or "")
        windows = [
            window for name in ("primary", "secondary") if (window := json_object(limits.get(name)))
        ]
        if not windows:
            return  # An update may leave the windows out; that does not clear them.
        resets = [
            reset
            for window in windows
            if (coerce_optional_int(window.get("usedPercent")) or 0) >= 100
            and (reset := coerce_optional_int(window.get("resetsAt")))
        ]
        self.spent_until = datetime.fromtimestamp(max(resets), UTC) if resets else None

    def _usage_limit(self, turn: Mapping[str, object]) -> UsageLimit | None:
        error = json_object(turn.get("error"))
        if turn.get("status") != "failed" or error is None:
            return None
        info = error.get("codexErrorInfo")
        message = str(error.get("message") or "")
        if isinstance(info, str) and info in _QUOTA_ERRORS:
            if message.startswith(_PLAN_WITHOUT_CODEX):
                return None
            if self.limit_type.endswith("_credits_depleted"):
                return UsageLimit(reported_by="Codex", kind="credit", account=self.account)
            return UsageLimit(
                reported_by="Codex",
                kind="quota",
                account=self.account,
                resets_at=self.spent_until or _reset_from_text(message),
            )
        gave_up = json_object(_nested_get(info, "responseTooManyFailedAttempts")) or {}
        if info == "rateLimitExceeded" or gave_up.get("httpStatusCode") == 429:
            return UsageLimit(reported_by="Codex", kind="rate_limit", account=self.account)
        return None

    def _fold_thread_usage(self, token_usage: dict[str, object]) -> None:
        """Codex reports the thread's running ``total``, earlier launches of a resumed thread
        included. This launch's usage is that total minus the seed (the previous launch's
        stored total; empty for a fresh launch); the total is kept for the next launch.
        """
        total = token_usage.get("total")
        if not isinstance(total, dict):
            return
        total = cast("dict[str, object]", total)
        self.usage_is_specific = True
        self.facts.usage = _minus(
            _token_usage(total),
            _token_usage(dict(self.seed)) if self.seed else TokenUsage(),
        ).model_copy(update={"harness_cumulative": cast("dict[str, JsonValue]", total)})


def _minus(usage: TokenUsage, before: TokenUsage) -> TokenUsage:
    def diff(now: int | None, then: int | None) -> int | None:
        return None if now is None else max(0, now - (then or 0))

    return TokenUsage(
        input_tokens=diff(usage.input_tokens, before.input_tokens),
        output_tokens=diff(usage.output_tokens, before.output_tokens),
        cache_read_input_tokens=diff(usage.cache_read_input_tokens, before.cache_read_input_tokens),
        cache_creation_input_tokens=diff(
            usage.cache_creation_input_tokens, before.cache_creation_input_tokens
        ),
        reasoning_tokens=diff(usage.reasoning_tokens, before.reasoning_tokens),
    )


def _token_usage(usage: dict[str, object]) -> TokenUsage:
    return TokenUsage(
        input_tokens=coerce_optional_int(usage.get("inputTokens", usage.get("input_tokens"))),
        output_tokens=coerce_optional_int(usage.get("outputTokens", usage.get("output_tokens"))),
        cache_read_input_tokens=coerce_optional_int(
            usage.get("cachedInputTokens", usage.get("cached_input_tokens"))
        ),
        cache_creation_input_tokens=coerce_optional_int(
            usage.get("cacheCreationInputTokens", usage.get("cache_creation_input_tokens"))
        ),
        reasoning_tokens=coerce_optional_int(
            usage.get("reasoningOutputTokens", usage.get("reasoning_output_tokens"))
        ),
    )


CODEX_EXTRACTOR = CodexHarnessExtractor()

__all__ = ["CODEX_EXTRACTOR", "CodexHarnessExtractor"]


def _nested_get(payload: object, *keys: str) -> object:
    current: object = payload
    for key in keys:
        if not isinstance(current, Mapping):
            return None
        current = cast("Mapping[str, object]", current).get(key)
    return current
