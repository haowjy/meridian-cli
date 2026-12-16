"""Outcome and report evidence from agy's stream-json protocol (1.5.21)."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from meridian.lib.core.domain import SpawnStatus, TokenUsage
from meridian.lib.harness.common import coerce_optional_int
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.harness.extractors.base import AttemptFold, HarnessExtractor
from meridian.lib.harness.semantics import (
    MERIDIAN_CONNECTION_CLOSED_EVENT,
    EventSemantics,
    HarnessSemantics,
    TerminalEventOutcome,
    connection_closed_outcome,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.utils.json_shapes import json_list, json_object

if TYPE_CHECKING:
    from pydantic import JsonValue


def denied_reason(result: Mapping[str, object]) -> str | None:
    denied = json_list(result.get("denied_actions"))
    if not denied:
        return None
    names = [
        name
        for item in denied
        if (action := json_object(item)) is not None
        and isinstance(name := action.get("display_name"), str)
    ]
    actions = ", ".join(names) or "the requested actions"
    return (
        f"agy refused {actions}: nothing can approve it headless; "
        "allow it in agy's settings or set `approval: never`"
    )


def result_outcome(event: RawHarnessEvent) -> TerminalEventOutcome:
    result = json_object(event.payload.get("result")) or {}
    denied = denied_reason(result)
    if result.get("status") == "SUCCESS" and not (denied and not result.get("response")):
        return TerminalEventOutcome(SpawnStatus.SUCCEEDED, 0)
    error = denied or str(result.get("error") or result.get("finished_reason") or "agy failed")
    return TerminalEventOutcome(SpawnStatus.FAILED, 1, error=error)


AGY_SEMANTICS = HarnessSemantics(
    events={
        "init": EventSemantics(activity="turn_active"),
        "step_update": EventSemantics(activity="turn_active", work=True),
        "result": EventSemantics(clears_signal=True),
        MERIDIAN_CONNECTION_CLOSED_EVENT: EventSemantics(),
    },
    payload_resolvers={
        "result": result_outcome,
        MERIDIAN_CONNECTION_CLOSED_EVENT: connection_closed_outcome,
    },
)

_USAGE_FIELDS = {
    "input_tokens": "input_tokens",
    "output_tokens": "output_tokens",
    "cache_read_tokens": "cache_read_input_tokens",
    "thinking_tokens": "reasoning_tokens",
}


class AgyExtractor(HarnessExtractor[ResolvedLaunchSpec]):
    def detect_session_id_from_event(self, event: RawHarnessEvent) -> str | None:
        value = event.payload.get("conversation_id")
        if event.event_type == "result":
            value = (json_object(event.payload.get("result")) or {}).get("conversation_id")
        return value.strip() if isinstance(value, str) and value.strip() else None

    def create_fold(self, seed: Mapping[str, JsonValue] | None = None) -> AttemptFold:
        return AgyFold(self, seed=seed)


def _auto_mode_fallback_line(stderr: str) -> str | None:
    for raw_line in stderr.splitlines():
        line = raw_line.strip()
        lower = line.lower()
        if (
            lower.startswith("warning:")
            and "--mode auto" in lower
            and ("not available" in lower or "continuing in the default mode" in lower)
        ):
            return line
    return None


@dataclass
class AgyFold(AttemptFold):
    generic_usage = False

    _step: object = None
    _parts: list[str] = field(default_factory=list[str])
    _approval: str = "default"

    def bind_launch(self, spec: ResolvedLaunchSpec) -> None:
        self._approval = spec.permission_policy.approval

    def fold_stderr(self, text: str) -> None:
        if self._approval != "auto":
            return
        line = _auto_mode_fallback_line(text)
        if line is None:
            return
        detail = line.split(":", 1)[1].strip() or line
        warning = (
            f"agy fell back to default mode ({detail}); "
            "background shell commands outside the allow list will be denied"
        )
        if warning not in self.facts.warnings:
            self.facts.warnings.append(warning)

    def fold_event(self, kind: str, payload: Mapping[str, object]) -> None:
        if kind == "step_update":
            step = json_object(payload.get("step_update")) or {}
            if step.get("step_type") == "user_input":
                self._step, self._parts = None, []
            elif step.get("step_type") == "agent_response":
                index = step.get("step_index")
                if index != self._step:
                    self._step, self._parts = index, []
                delta = step.get("text_delta")
                if isinstance(delta, str):
                    self._parts.append(delta)
        elif kind == "result":
            result = json_object(payload.get("result")) or {}
            text = "".join(self._parts) or result.get("response")
            if isinstance(text, str):
                self.set_text(text, "agy_result")
            if warning := denied_reason(result):
                self.facts.warnings.append(warning)
            usage = json_object(result.get("usage"))
            if usage is not None:
                # Empty interrupted results do not reset conversation totals.
                if (self.seed or self.facts.usage) and not any(
                    coerce_optional_int(usage.get(key)) for key in _USAGE_FIELDS
                ):
                    if self.facts.usage is None and self.seed:
                        self.usage_is_specific = True
                        self.facts.usage = TokenUsage(
                            input_tokens=0,
                            output_tokens=0,
                            harness_cumulative=dict(self.seed),
                        )
                    return
                values = {
                    target: max(
                        0, value - (coerce_optional_int((self.seed or {}).get(source)) or 0)
                    )
                    for source, target in _USAGE_FIELDS.items()
                    if (value := coerce_optional_int(usage.get(source))) is not None
                }
                self.usage_is_specific = True
                self.facts.usage = TokenUsage(
                    input_tokens=values.get("input_tokens"),
                    output_tokens=values.get("output_tokens"),
                    cache_read_input_tokens=values.get("cache_read_input_tokens"),
                    reasoning_tokens=values.get("reasoning_tokens"),
                    harness_cumulative={
                        key: value
                        for key in _USAGE_FIELDS
                        if (value := coerce_optional_int(usage.get(key))) is not None
                    },
                )


AGY_EXTRACTOR = AgyExtractor()
