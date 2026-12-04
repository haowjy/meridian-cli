"""Normalize stdin from Claude Code and Antigravity CLI's statusline hooks."""

from __future__ import annotations

import json
import math
from dataclasses import dataclass
from typing import cast


@dataclass(frozen=True)
class StatuslineData:
    model: str = "?"
    cwd: str = ""
    ctx_pct: int | None = None
    ctx_size_k: int | None = None
    five_h_pct: int | None = None
    seven_d_pct: int | None = None
    cache_warm: bool | None = None
    cache_expires_at: int | None = None
    branch: str = ""
    term_width: int | None = None
    conversation_id: str = ""
    cost_usd: float | None = None
    ctx_tokens_k: int | None = None


def _object(value: object) -> dict[str, object]:
    return cast("dict[str, object]", value) if isinstance(value, dict) else {}


def _text(value: object) -> str:
    return value if isinstance(value, str) else ""


def _number(value: object) -> int | float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int) or (isinstance(value, float) and math.isfinite(value)):
        return value
    return None


def _round(value: object) -> int | None:
    number = _number(value)
    return round(number) if number is not None else None


def _used_quota(value: object) -> int | None:
    remaining = _number(_object(value).get("remaining_fraction"))
    return round((1 - remaining) * 100) if remaining is not None and 0 <= remaining <= 1 else None


def parse_payload(harness: str, raw_json: str) -> StatuslineData:
    try:
        payload = _object(json.loads(raw_json))
    except (ValueError, RecursionError):
        return StatuslineData()

    model = _object(payload.get("model"))
    name = _text(model.get("display_name")) or "?"
    workspace = _object(payload.get("workspace"))
    cwd = _text(workspace.get("current_dir")) or _text(payload.get("cwd"))
    context = _object(payload.get("context_window"))
    used = _number(context.get("used_percentage"))
    ctx_pct = round(used) if used is not None else None
    size = _number(context.get("context_window_size"))
    size_k = int(size // 1000) if size is not None and size >= 1000 else None
    # Claude's percentage is of its auto-compact window (when on), so take its token count. Agy's
    # percentage is of the window it sends, and its token field leaves out output tokens.
    if harness == "agy":
        tokens = used * size / 100 if used is not None and size is not None else None
    else:
        tokens = _number(context.get("total_input_tokens"))
    tokens_k = int(tokens + 500) // 1000 if tokens is not None and tokens >= 0 else None
    cost = _object(payload.get("cost"))

    if harness == "agy":
        pool = "gemini" if "gemini" in (_text(model.get("id")) or name).lower() else "3p"
        quota = _object(payload.get("quota"))
        return StatuslineData(
            model=name,
            cwd=cwd,
            ctx_pct=ctx_pct,
            ctx_size_k=size_k,
            ctx_tokens_k=tokens_k,
            five_h_pct=_used_quota(quota.get(f"{pool}-5h")),
            seven_d_pct=_used_quota(quota.get(f"{pool}-weekly")),
            branch=_text(_object(payload.get("vcs")).get("branch")),
            term_width=_round(payload.get("terminal_width")),
            conversation_id=_text(payload.get("conversation_id"))
            or _text(payload.get("session_id")),
            cost_usd=_cost(cost.get("total_usd")),
        )

    limits = _object(payload.get("rate_limits"))
    cache = _object(payload.get("prompt_cache"))
    warm = cache.get("warm")
    return StatuslineData(
        model=name,
        cwd=cwd,
        ctx_pct=ctx_pct,
        ctx_size_k=size_k,
        ctx_tokens_k=tokens_k,
        five_h_pct=_round(_object(limits.get("five_hour")).get("used_percentage")),
        seven_d_pct=_round(_object(limits.get("seven_day")).get("used_percentage")),
        cache_warm=warm if isinstance(warm, bool) else None,
        cache_expires_at=_round(cache.get("expires_at")),
        cost_usd=_cost(cost.get("total_cost_usd")),
    )


def _cost(value: object) -> float | None:
    number = _number(value)
    try:
        return float(number) if number is not None and number >= 0 else None
    except OverflowError:
        return None
