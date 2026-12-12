import json
from datetime import datetime
from pathlib import Path

from pytest import MonkeyPatch

from meridian.lib.harness.agy.idle import AgyIdleSensor, detect_ttl
from meridian.lib.harness.agy.transcript import transcript_path
from meridian.lib.harness.idle_types import CacheTtl, IdleEvent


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


def _injected(text: str, *, source: str = "SYSTEM_SDK") -> dict[str, object]:
    # How agy records a hook-injected message (1.5.19): a preamble, then the text.
    return {
        "type": "SYSTEM_MESSAGE",
        "source": source,
        "content": "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n"
        "<SYSTEM_MESSAGE>\nThe following system message was injected by a PreInvocation hook:\n"
        f"{text}\n</SYSTEM_MESSAGE>",
    }


def test_agy_prompt_turn_is_not_a_wake_despite_agy_own_messages(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    from meridian.lib.harness.agy.turn_queue import TurnQueueEntry

    sensor = AgyIdleSensor(
        tmp_path, "conversation", stored_turn_id=None, report_activity=lambda _: None
    )

    def turn(*system: dict[str, object]) -> IdleEvent:
        steps = [*system, {"type": "PLANNER_RESPONSE", "content": "stop-waiting"}]
        monkeypatch.setattr(sensor, "_read_tail", lambda *_args, **_kwargs: (steps, 1))
        event = sensor._turn_end()
        assert event is not None
        return event

    watcher_exit = _injected("[Message] sender=c/task-9 content=Task exited", source="SYSTEM")
    stop_hook = _injected("Stop hook blocked termination: start this session's watcher")
    prompt = TurnQueueEntry(
        id="9c5eca173e4a", text="[Meridian] Keepwarm ping.", sender=None, expires_at=1
    )
    peer = TurnQueueEntry(id="62eee88f542a", text="spawn p1 finished", sender=None)
    notice = TurnQueueEntry(
        id="aa", text="[Meridian:end-notice] [Meridian] done.", sender=None, expires_at=1
    )

    answered = turn(watcher_exit, _injected(prompt.render()), stop_hook)
    assert (answered.wake, answered.prompt_nonce) == (False, "9c5eca173e4a")
    assert answered.prompt_replies == ("stop-waiting",)

    woken = turn(watcher_exit, _injected(peer.render()))
    assert (woken.wake, woken.prompt_nonce) == (True, None)

    mixed = turn(_injected(prompt.render()), _injected(peer.render()))
    assert (mixed.wake, mixed.prompt_nonce) == (True, None)

    relayed = turn(watcher_exit, _injected(notice.render()))
    assert (relayed.wake, relayed.prompt_nonce) == (False, None)
