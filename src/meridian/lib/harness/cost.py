from __future__ import annotations

from typing import Literal

from meridian.lib.core.domain import TokenUsage
from meridian.lib.core.types import HarnessId
from meridian.lib.utils.json_shapes import json_object, loads_json_object

CostSemantics = Literal["additive", "openai_inclusive"]


def _float(value: object) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int | float):
        return float(value)
    if isinstance(value, str) and value.strip():
        try:
            return float(value.strip().lstrip("$"))
        except ValueError:
            return None
    return None


def _cost_semantics(model: dict[str, object], harness_id: str | None) -> CostSemantics:
    """Return token bucket semantics for catalog-based estimation.

    OpenAI/Codex reports expose cache-read and reasoning as breakdowns of inclusive
    input/output totals. OpenCode artifacts observed in the wild expose additive
    buckets, even when the underlying model provider is OpenAI.
    """

    normalized_harness = (harness_id or "").strip().lower()
    if normalized_harness == HarnessId.OPENCODE.value:
        return "additive"
    if normalized_harness == HarnessId.CODEX.value:
        return "openai_inclusive"

    provider = str(model.get("provider_key", "")).strip().lower()
    if provider == "openai":
        return "openai_inclusive"
    return "additive"


def uncached_input_tokens(
    harness_id: str | None,
    input_tokens: int | None,
    cache_read_input_tokens: int | None,
    cache_creation_input_tokens: int | None,
) -> int | None:
    """Reported input that neither read nor wrote the prompt cache.

    Codex counts cache reads and writes inside its input total; the other harnesses report
    them beside it, so adding the three buckets double-counts Codex's cache.
    """
    if input_tokens is None:
        return None
    if _cost_semantics({}, harness_id) != "openai_inclusive":
        return input_tokens
    cached = (cache_read_input_tokens or 0) + (cache_creation_input_tokens or 0)
    return max(input_tokens - cached, 0)


def _opt_int(value: object) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        return int(value)
    return None


def _dedup_key(raw_id: object, seq: int) -> tuple[str, str | int]:
    if isinstance(raw_id, str) and raw_id:
        return ("id", raw_id)
    return ("seq", seq)


def _usage_and_key(
    event: dict[str, object], seq: int
) -> tuple[dict[str, object], tuple[str, str | int]] | None:
    """Locate a per-turn usage dict and stable dedup key across Claude, Codex, Pi and OpenCode."""

    msg = json_object(event.get("message"))
    if msg is not None:
        usage = json_object(msg.get("usage"))
        if usage is not None:
            # Claude streaming emits multiple events per turn sharing message.id; Pi has no
            # message.id (its outer event["id"] is unique per entry).
            return usage, _dedup_key(msg.get("id"), seq)

    payload = json_object(event.get("payload"))
    if payload is not None:
        info = json_object(payload.get("info"))
        usage = json_object(info.get("last_token_usage")) if info is not None else None
        if usage is not None:
            return usage, ("seq", seq)

    # OpenCode V2 DB message events store tokens under event["data"]["tokens"].
    data = json_object(event.get("data"))
    if data is not None:
        usage = json_object(data.get("tokens")) or json_object(data.get("usage"))
        if usage is not None:
            return usage, _dedup_key(data.get("id"), seq)

    # OpenCode V1 DB message events store a JSON string in event["row"]["data"].
    if event.get("table") == "message":
        row = json_object(event.get("row"))
        if row is not None:
            raw_data = row.get("data")
            row_data = (
                loads_json_object(raw_data) if isinstance(raw_data, str) else json_object(raw_data)
            )
            usage = json_object(row_data.get("tokens")) if row_data is not None else None
            if usage is not None:
                return usage, _dedup_key(row.get("id"), seq)

    usage = json_object(event.get("tokens")) or json_object(event.get("usage"))
    if usage is not None:
        return usage, _dedup_key(event.get("id"), seq)

    return None


def _turn_cache_bucket(
    event: dict[str, object], harness_id: str | None, seq: int
) -> tuple[tuple[str, str | int], int | None, int | None, int | None] | None:
    """Extract ``(dedup_key, cache_read, cache_write, uncached_input)`` from one event."""

    found = _usage_and_key(event, seq)
    if found is None:
        return None
    usage, dedup_key = found

    nested_cache = json_object(usage.get("cache"))
    cache_read = _opt_int(
        usage.get("cache_read_input_tokens")
        if "cache_read_input_tokens" in usage
        else usage.get("cacheReadInputTokens")
        if "cacheReadInputTokens" in usage
        else usage.get("cached_input_tokens")
        if "cached_input_tokens" in usage
        else usage.get("cachedInputTokens")
        if "cachedInputTokens" in usage
        else usage.get("cacheRead")
        if "cacheRead" in usage
        else usage.get("cache_read")
        if "cache_read" in usage
        else nested_cache.get("read")
        if nested_cache is not None
        else None
    )
    cache_write = _opt_int(
        usage.get("cache_creation_input_tokens")
        if "cache_creation_input_tokens" in usage
        else usage.get("cacheCreationInputTokens")
        if "cacheCreationInputTokens" in usage
        else usage.get("cacheWrite")
        if "cacheWrite" in usage
        else usage.get("cache_write")
        if "cache_write" in usage
        else nested_cache.get("write")
        if nested_cache is not None
        else None
    )
    raw_input = _opt_int(
        usage.get("input_tokens")
        if "input_tokens" in usage
        else usage.get("inputTokens")
        if "inputTokens" in usage
        else usage.get("input")
    )
    if cache_read is None and cache_write is None:
        return None
    uncached = uncached_input_tokens(harness_id, raw_input, cache_read, cache_write)
    return dedup_key, cache_read, cache_write, uncached


class CacheMissCounter:
    """Counts main-session prompt-cache busts across a single streamed transcript pass.

    A miss is a turn after Turn 0 where the prior turn had at least 5k cached/input tokens,
    the context did not shrink by compaction (``ctx >= 0.6 * prev_ctx``), and less than half
    of the previous context was served from cache. ``finish()`` returns ``None`` when the
    transcript has no per-turn cache usage fields.
    """

    def __init__(self, harness_id: str | None) -> None:
        self._harness_id = harness_id
        self._seq = 0
        self._by_key: dict[tuple[str, str | int], tuple[int, int, int]] = {}
        self._order: list[tuple[str, str | int]] = []

    def observe(self, event: dict[str, object]) -> None:
        seq = self._seq
        self._seq += 1
        parsed = _turn_cache_bucket(event, self._harness_id, seq)
        if parsed is None:
            return
        key, cr, cw, uncached = parsed
        if key not in self._by_key:
            self._order.append(key)
        self._by_key[key] = (cr or 0, cw or 0, uncached or 0)

    def finish(self) -> int | None:
        if not self._order:
            return None
        misses = 0
        prev_ctx = 0
        for index, key in enumerate(self._order):
            cr, cw, uncached = self._by_key[key]
            ctx = cr + cw + uncached
            if index > 0 and prev_ctx >= 5_000 and ctx >= prev_ctx * 0.6 and cr < prev_ctx * 0.5:
                misses += 1
            if ctx > 0:
                prev_ctx = ctx
        return misses


def estimate_usage_cost(
    *,
    catalog_row: dict[str, object] | None,
    usage: TokenUsage,
    harness_id: str | None = None,
) -> TokenUsage:
    """Return usage with estimated total cost from a Mars ``routing.catalog_row``.

    Catalog prices are per million tokens. If cache-read pricing is absent,
    cached input falls back to 10% of normal input cost.
    """
    if usage.total_cost_usd is not None or catalog_row is None:
        return usage
    model = catalog_row

    input_per_m = _float(model.get("cost_input"))
    output_per_m = _float(model.get("cost_output"))
    cache_read_per_m = _float(model.get("cost_cache_read"))
    cache_write_per_m = _float(model.get("cost_cache_write"))
    # Mars's catalog row carries no reasoning price: reasoning tokens bill at the output rate.
    reasoning_per_m = _float(model.get("cost_output"))

    if input_per_m is None and output_per_m is None:
        return usage
    if cache_read_per_m is None and input_per_m is not None:
        cache_read_per_m = input_per_m * 0.10
    if cache_write_per_m is None:
        cache_write_per_m = input_per_m

    semantics = _cost_semantics(model, harness_id)
    total = 0.0
    if semantics == "openai_inclusive":
        cached_input = usage.cache_read_input_tokens or 0
        cache_created = usage.cache_creation_input_tokens or 0
        if usage.input_tokens is not None and input_per_m is not None:
            uncached_input = max(usage.input_tokens - cached_input - cache_created, 0)
            total += uncached_input * input_per_m / 1_000_000
        if usage.cache_read_input_tokens is not None and cache_read_per_m is not None:
            total += usage.cache_read_input_tokens * cache_read_per_m / 1_000_000
        if usage.output_tokens is not None and output_per_m is not None:
            total += usage.output_tokens * output_per_m / 1_000_000
        elif usage.reasoning_tokens is not None and reasoning_per_m is not None:
            total += usage.reasoning_tokens * reasoning_per_m / 1_000_000
    else:
        if usage.input_tokens is not None and input_per_m is not None:
            total += usage.input_tokens * input_per_m / 1_000_000
        if usage.output_tokens is not None and output_per_m is not None:
            total += usage.output_tokens * output_per_m / 1_000_000
        if usage.cache_read_input_tokens is not None and cache_read_per_m is not None:
            total += usage.cache_read_input_tokens * cache_read_per_m / 1_000_000
        if usage.reasoning_tokens is not None and reasoning_per_m is not None:
            total += usage.reasoning_tokens * reasoning_per_m / 1_000_000
    if usage.cache_creation_input_tokens is not None and cache_write_per_m is not None:
        total += usage.cache_creation_input_tokens * cache_write_per_m / 1_000_000
    if total <= 0:
        return usage
    return usage.model_copy(update={"total_cost_usd": total, "cost_is_estimate": True})
