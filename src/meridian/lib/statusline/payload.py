"""Normalize stdin from Claude Code and Antigravity CLI's statusline hooks."""

from __future__ import annotations

import json
import math
from bisect import bisect_right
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


def _claude_context_size(
    size: int | float | None, used: int | float | None, tokens: int | float | None
) -> int | float | None:
    if not (
        isinstance(size, int)
        and 0 < size < 2**53
        and isinstance(used, int)
        and 0 < used <= 100
        and isinstance(tokens, int)
        and tokens > 0
    ):
        return size

    # Claude rounds to a whole percent and caps it at 100. Only show a size
    # when exactly one candidate (the full window or a 100k picker step) fits.
    def usage(window: int) -> float:
        return min(tokens, window) / window * 100

    low, high = used - 0.5, used + 0.5
    steps = range(100_000, size, 100_000)
    # Usage decreases as the candidate window grows.
    first = bisect_right(steps, -high, key=lambda window: -usage(window))
    full_fits = low <= usage(size) < high
    if first == len(steps) or usage(steps[first]) < low:
        return size if full_fits else None
    if full_fits or (first + 1 < len(steps) and usage(steps[first + 1]) >= low):
        return None
    return steps[first]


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
    if harness == "claude":
        size = _claude_context_size(size, used, _number(context.get("total_input_tokens")))
    size_k = int(size // 1000) if size is not None and size >= 1000 else None
    cost = _object(payload.get("cost"))

    if harness == "agy":
        pool = "gemini" if "gemini" in (_text(model.get("id")) or name).lower() else "3p"
        quota = _object(payload.get("quota"))
        return StatuslineData(
            model=name,
            cwd=cwd,
            ctx_pct=ctx_pct,
            ctx_size_k=size_k,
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
