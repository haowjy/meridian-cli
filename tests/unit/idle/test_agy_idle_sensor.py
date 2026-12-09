import json
from datetime import datetime
from pathlib import Path

from pytest import MonkeyPatch

from meridian.lib.harness.agy.idle import AgyIdleSensor, detect_ttl
from meridian.lib.harness.agy.transcript import transcript_path
from meridian.lib.harness.idle_types import CacheTtl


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
    assert not event.implies_return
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
    assert sensor._turn_end() is None  # compact() alone reports this outcome.

    person_compact = [{**compact_input, "step_index": 22}, checkpoint]
    monkeypatch.setattr(sensor, "_read_tail", lambda *_args, **_kwargs: (person_compact, 3))
    event = sensor._turn_end(checkpoint_only=True)
    assert event is not None and event.kind == "user_prompt" and event.implies_return


def test_agy_detect_ttl_reads_latest_planner_model(tmp_path: Path) -> None:
    def detect(session_id: str) -> CacheTtl:
        return detect_ttl(session_id=session_id, native_store=tmp_path, provider=None, env={})

    assert detect("missing") == CacheTtl(1800, estimated=True)

    transcript = transcript_path(tmp_path, "conv-1")
    transcript.parent.mkdir(parents=True)

    def append(step: dict[str, object]) -> None:
        with transcript.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(step) + "\n")

    append({"type": "PLANNER_RESPONSE", "model": "gemini-4-neon-medium"})
    assert detect("conv-1") == CacheTtl(3600, estimated=True)

    append({"type": "CHECKPOINT", "content": "summary"})
    assert detect("conv-1") == CacheTtl(3600, estimated=True)

    append({"type": "PLANNER_RESPONSE", "model": "claude-opus-5-5-medium"})
    assert detect("conv-1") == CacheTtl(300, estimated=True)

    append({"type": "PLANNER_RESPONSE", "model": "gpt-oss-120b-medium"})
    assert detect("conv-1") == CacheTtl(1800, estimated=True)

    append({"type": "PLANNER_RESPONSE"})
    assert detect("conv-1") == CacheTtl(1800, estimated=True)
