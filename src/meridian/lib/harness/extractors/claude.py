from __future__ import annotations

import re
from collections.abc import Mapping
from contextlib import suppress
from datetime import datetime
from pathlib import Path
from typing import TYPE_CHECKING, cast

from meridian.lib.core.domain import TokenUsage
from meridian.lib.harness.claude_sessions import resolve_claude_config_root
from meridian.lib.harness.common import (
    coerce_optional_float,
    coerce_optional_int,
    extract_text,
    utc_timestamp,
)
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.harness.permission_broker import HEADLESS_REJECT_REASON
from meridian.lib.harness.projections.permissions_claude import compile_claude_permissions
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.state.permission_journal import PermissionDenial
from meridian.lib.state.usage_limit import UsageLimit
from meridian.lib.utils.json_shapes import json_object

from .base import AttemptFold, HarnessExtractor

if TYPE_CHECKING:
    from pydantic import JsonValue


class ClaudeHarnessExtractor(HarnessExtractor[ResolvedLaunchSpec]):
    """Extractor implementation for Claude artifacts and events."""

    def detect_session_id_from_event(self, event: RawHarnessEvent) -> str | None:
        if event.event_type not in {"system", "result", "assistant", "user"}:
            return None
        for key in ("session_id", "sessionId", "sessionID"):
            value = event.payload.get(key)
            if isinstance(value, str) and value.strip():
                return value.strip()
        return None

    def create_fold(self, seed: Mapping[str, JsonValue] | None = None) -> AttemptFold:
        return ClaudeFold(self, seed=seed)


def _permission_denial_detail(tool: str, tool_input: object) -> str:
    if isinstance(tool_input, dict):
        values = cast("dict[str, object]", tool_input)
        for key in ("command", "file_path", "path"):
            value = values.get(key)
            if isinstance(value, str) and value.strip():
                return value.strip()
    return tool


_USAGE_KEYS = {
    "input_tokens": ("inputTokens", "input_tokens"),
    "output_tokens": ("outputTokens", "output_tokens"),
    "cache_read_input_tokens": ("cacheReadInputTokens", "cache_read_input_tokens"),
    "cache_creation_input_tokens": ("cacheCreationInputTokens", "cache_creation_input_tokens"),
}


def _usage_values(rows: list[Mapping[str, object]]) -> dict[str, int]:
    """Each token field summed over ``rows``; fields no row reports are left out."""
    values: dict[str, int] = {}
    for field, keys in _USAGE_KEYS.items():
        known = [
            n
            for row in rows
            if (n := coerce_optional_int(row.get(keys[0], row.get(keys[1])))) is not None
        ]
        if known:
            values[field] = sum(known)
    return values


def _token_usage(
    values: dict[str, int], cost: float | None, cumulative: dict[str, JsonValue] | None = None
) -> TokenUsage:
    return TokenUsage(
        input_tokens=values.get("input_tokens"),
        output_tokens=values.get("output_tokens"),
        cache_read_input_tokens=values.get("cache_read_input_tokens"),
        cache_creation_input_tokens=values.get("cache_creation_input_tokens"),
        total_cost_usd=cost,
        harness_cumulative=cumulative,
    )


def _dict_rows(raw: object) -> dict[str, Mapping[str, object]]:
    if not isinstance(raw, dict):
        return {}
    return {
        str(name): cast("Mapping[str, object]", row)
        for name, row in cast("dict[object, object]", raw).items()
        if isinstance(row, dict)
    }


# Claude's init event names the manual mode ``default``.
_INIT_MODE_NAME = {"manual": "default"}


# Claude has no field for a spend limit set on an API organization: ``error`` is "unknown".
_API_SPEND_LIMIT = "reached your specified API usage limits"
_API_SPEND_RESET = re.compile(r"regain access on (\d{4}-\d\d-\d\d) at (\d\d:\d\d) UTC")
_KEY_SOURCES = frozenset(
    {"ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "apiKeyHelper"}
)


def _env_account(env: Mapping[str, str], cwd: Path) -> str | None:
    """What the child signs in with when it uses no API key: a token variable or its login."""
    for name in ("ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"):
        if env.get(name):
            return name
    if any(name.startswith("CLAUDE_CODE_USE_") and value for name, value in env.items()):
        return None  # Bedrock, Vertex and the like charge a cloud account.
    return str(resolve_claude_config_root(env, cwd))


class ClaudeFold(AttemptFold):
    expected_permission_mode: str | None = None
    account: str | None = None
    rejected_limit: Mapping[str, object] | None = None

    def bind_launch(self, spec: ResolvedLaunchSpec, *, env: Mapping[str, str], cwd: Path) -> None:
        self.account = _env_account(env, cwd)
        mode = compile_claude_permissions(spec)[0].permission_mode
        self.expected_permission_mode = _INIT_MODE_NAME.get(mode, mode) if mode else None

    def fold_event(self, kind: str, payload: Mapping[str, object]) -> None:
        facts = self.facts
        self._fold_usage_limit(kind, payload)
        if kind == "system" and payload.get("subtype") == "init":
            self.rejected_limit = None
            facts.usage_limit = None
            key_source = payload.get("apiKeySource")
            if isinstance(key_source, str) and key_source not in {"none", "oauth"}:
                self.account = key_source if key_source in _KEY_SOURCES else None
            actual = payload.get("permissionMode")
            expected = self.expected_permission_mode
            if expected is not None and isinstance(actual, str) and actual != expected:
                warning = (
                    f"Claude ran with permissionMode {actual}, not the {expected} the launch "
                    "asked for. It falls back when the model or the account does not offer "
                    "that mode, so calls the profile expected to run may have been refused."
                )
                # Claude emits an init event on every turn.
                if warning not in facts.warnings:
                    facts.warnings.append(warning)
        if kind == "result":
            text = extract_text(payload.get("result"))
            if text:
                self.set_text(text, "claude_result")
            self._fold_result_usage(payload)
            raw_denials = payload.get("permission_denials")
            if isinstance(raw_denials, list):
                recorded = {denial.request_id for denial in facts.permission_denials}
                for raw_denial in cast("list[object]", raw_denials):
                    if not isinstance(raw_denial, dict):
                        continue
                    denial = cast("dict[str, object]", raw_denial)
                    request_id = denial.get("tool_use_id")
                    tool = denial.get("tool_name")
                    if (
                        not isinstance(request_id, str)
                        or not request_id.strip()
                        or not isinstance(tool, str)
                        or not tool.strip()
                        or request_id in recorded
                    ):
                        continue
                    facts.permission_denials.append(
                        PermissionDenial(
                            request_id=request_id,
                            tool=tool,
                            detail=_permission_denial_detail(tool, denial.get("tool_input")),
                            reason=HEADLESS_REJECT_REASON,
                        )
                    )
                    recorded.add(request_id)
        elif kind == "assistant" and self.text_source != "claude_result":
            text = extract_text(payload.get("content")) or extract_text(payload.get("message"))
            if text:
                self.set_text(text, "claude_assistant")

    def _fold_usage_limit(self, kind: str, payload: Mapping[str, object]) -> None:
        if kind == "rate_limit_event":
            info = json_object(payload.get("rate_limit_info")) or {}
            # Only a plan window names a type; a short-term 429 is "rejected" without one.
            named = info.get("status") == "rejected" and info.get("rateLimitType")
            self.rejected_limit = info if named else None
        elif kind == "assistant" and payload.get("parent_tool_use_id") is None:
            self.facts.usage_limit = self._usage_limit(payload)
        elif kind == "result":
            self.rejected_limit = None
            if not payload.get("is_error"):
                self.facts.usage_limit = None

    def _usage_limit(self, message: Mapping[str, object]) -> UsageLimit | None:
        error = message.get("error")
        if not error:
            return None
        if error == "billing_error":
            return UsageLimit(reported_by="Claude", kind="credit", account=self.account)
        if error == "rate_limit":
            params = json_object(message.get("api_error_params")) or {}
            window = json_object(params.get("rate_limit_info"))
            if not window or not window.get("rateLimitType"):
                window = self.rejected_limit
            if message.get("api_error") != "usage_limit_reached" and window is None:
                return UsageLimit(reported_by="Claude", kind="rate_limit", account=self.account)
            return UsageLimit(
                reported_by="Claude",
                kind="quota",
                account=self.account,
                resets_at=utc_timestamp((window or {}).get("resetsAt")),
            )
        if error != "unknown":
            return None
        text = extract_text(message.get("message")) or ""
        if _API_SPEND_LIMIT not in text:
            return None
        reset = _API_SPEND_RESET.search(text)
        resets_at = None
        if reset:
            with suppress(ValueError):
                resets_at = datetime.fromisoformat(f"{reset[1]}T{reset[2]}+00:00")
        return UsageLimit(
            reported_by="Claude",
            kind="quota",
            account=self.account,
            resets_at=resets_at,
        )

    def _fold_result_usage(self, payload: Mapping[str, object]) -> None:
        """Fold one ``result`` event's usage into this launch's facts.

        ``modelUsage`` (a row per model, subagents included) and ``total_cost_usd`` are
        cumulative over the whole Claude session, earlier launches of a resumed session
        too. This launch's usage is that cumulative minus the seed (the previous launch's
        stored cumulative; empty for a fresh launch), per model, so tokens and cost are
        exact. The cumulative itself is kept for the next launch. A ``result`` without
        ``modelUsage`` carries no usage this fold uses.
        """
        rows = _dict_rows(payload.get("modelUsage"))
        cost = coerce_optional_float(payload.get("total_cost_usd"))
        if not rows:
            return
        # Empty interrupted results do not reset conversation totals.
        if (self.seed or self.facts.usage) and not any(_usage_values(list(rows.values())).values()):
            if not self.usage_is_specific and self.seed:
                self.usage_is_specific = True
                self.facts.usage = _token_usage(
                    {key: 0 for key in _USAGE_KEYS}, 0.0, dict(self.seed)
                )
            return
        if cost is None:
            costs = [coerce_optional_float(row.get("costUSD")) for row in rows.values()]
            known_costs = [c for c in costs if c is not None]
            cost = sum(known_costs) if known_costs else None
        seed_rows = _dict_rows(self.seed.get("modelUsage") if self.seed else None)
        seed_cost = coerce_optional_float(self.seed.get("cost") if self.seed else None) or 0.0
        own: dict[str, int] = {}
        for model, row in rows.items():
            seed_values = _usage_values([seed_rows[model]]) if model in seed_rows else {}
            for field, value in _usage_values([row]).items():
                own[field] = own.get(field, 0) + max(0, value - seed_values.get(field, 0))
        self.usage_is_specific = True
        self.facts.usage = _token_usage(
            own,
            None if cost is None else max(0.0, cost - seed_cost),
            {
                "modelUsage": cast("dict[str, JsonValue]", dict(rows)),
                "cost": cost,
            },
        )


CLAUDE_EXTRACTOR = ClaudeHarnessExtractor()

__all__ = ["CLAUDE_EXTRACTOR", "ClaudeFold", "ClaudeHarnessExtractor"]
