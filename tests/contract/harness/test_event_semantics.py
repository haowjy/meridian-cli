"""Cross-harness contracts for raw event semantic normalization."""

from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import get_launch_registry
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.harness.semantics import (
    MERIDIAN_CONNECTION_CLOSED_EVENT,
    normalize_event,
)


def _event(harness_id: HarnessId, event_type: str) -> RawHarnessEvent:
    return RawHarnessEvent(
        harness_id=harness_id.value,
        event_type=event_type,
        payload={"unrecognized_upstream_field": object()},
    )


def test_same_event_name_is_classified_independently_by_harness_id() -> None:
    claude_event = _event(HarnessId.CLAUDE, "tool_call")
    opencode_event = _event(HarnessId.OPENCODE, "tool_call")

    assert normalize_event(claude_event).semantics.activity is None
    assert normalize_event(opencode_event).semantics.activity == "turn_active"


def test_every_bundle_reserves_meridian_connection_close_semantics() -> None:
    for bundle in get_launch_registry().values():
        assert MERIDIAN_CONNECTION_CLOSED_EVENT in bundle.semantics.events
        normalized = normalize_event(_event(bundle.harness_id, MERIDIAN_CONNECTION_CLOSED_EVENT))
        assert normalized.semantics.terminal is not None


def test_claude_subagent_assistant_is_not_parent_activity() -> None:
    event = _event(HarnessId.CLAUDE, "assistant")
    assert normalize_event(event).semantics.activity == "turn_active"
    event.payload["parent_tool_use_id"] = None
    assert normalize_event(event).semantics.activity == "turn_active"
    event.payload["parent_tool_use_id"] = "toolu-background-agent"
    assert normalize_event(event).semantics.activity is None
