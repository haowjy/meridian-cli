from datetime import datetime
from pathlib import Path

from pytest import MonkeyPatch

from meridian.lib.harness.agy.idle import AgyIdleSensor


def test_agy_sensor_classifies_compaction(tmp_path: Path, monkeypatch: MonkeyPatch) -> None:
    sensor = AgyIdleSensor(
        tmp_path, "conversation", stored_turn_id=None, report_activity=lambda _: None
    )
    checkpoint = {"type": "CHECKPOINT"}
    wake_turn = [
        {"type": "SYSTEM_MESSAGE", "content": "a child finished"},
        {"type": "PLANNER_RESPONSE", "content": "I checked the result."},
        checkpoint,
        {"type": "PLANNER_RESPONSE", "content": "The task is complete."},
    ]
    monkeypatch.setattr(sensor, "_read_tail", lambda *_args, **_kwargs: (wake_turn, 1))
    event = sensor._turn_end()
    assert event is not None and event.kind == "turn_end"
    assert event.compacted and not event.implies_return
    assert event.last_assistant_text == "The task is complete."

    submitted = datetime.fromisoformat("2026-12-02T15:25:00Z")
    compact_input = {
        "type": "USER_INPUT",
        "source": "USER_EXPLICIT",
        "content": "<USER_REQUEST>\n /compact \n</USER_REQUEST>",
        "created_at": submitted.isoformat(),
    }
    monkeypatch.setattr(sensor, "_submitted_at", int(submitted.timestamp() * 1000))
    own_compact = [{**compact_input, "step_index": 20}, checkpoint]
    monkeypatch.setattr(sensor, "_read_tail", lambda *_args, **_kwargs: (own_compact, 2))
    event = sensor._turn_end()
    assert event is not None and event.kind == "compaction" and not event.implies_return

    person_compact = [{**compact_input, "step_index": 22}, checkpoint]
    monkeypatch.setattr(sensor, "_read_tail", lambda *_args, **_kwargs: (person_compact, 3))
    event = sensor._turn_end(checkpoint_only=True)
    assert event is not None and event.kind == "user_prompt" and event.implies_return
