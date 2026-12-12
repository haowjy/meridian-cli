import json
from datetime import datetime
from pathlib import Path

from pytest import MonkeyPatch

from meridian.lib.harness.agy import hook, turn_queue
from meridian.lib.harness.agy.context import after_last_complete_turn
from meridian.lib.harness.agy.idle import AgyIdleSensor, detect_ttl
from meridian.lib.harness.agy.state import (
    child_stamp_path,
    injections_path,
    request_path,
    write_private_json,
)
from meridian.lib.harness.agy.transcript import transcript_path
from meridian.lib.harness.idle_types import CacheTtl, IdleEvent


def _append_step(transcript: Path, step: dict[str, object]) -> int:
    transcript.parent.mkdir(parents=True, exist_ok=True)
    offset = transcript.stat().st_size if transcript.exists() else 0
    with transcript.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(step) + "\n")
    return offset


def _write_injection(proc_dir: Path, conv: str, record: dict[str, object]) -> None:
    path = injections_path(proc_dir, conv)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(record, separators=(",", ":")) + "\n")


def test_agy_sensor_classifies_compaction(tmp_path: Path, monkeypatch: MonkeyPatch) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", "conversation")
    sensor = AgyIdleSensor(
        tmp_path, "conversation", stored_turn_id=None, report_activity=lambda _: None
    )
    checkpoint: dict[str, object] = {"type": "CHECKPOINT"}
    _append_step(transcript, {"type": "SYSTEM_MESSAGE", "content": "a child finished"})
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "I checked the result."})
    _append_step(transcript, checkpoint)
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "The task is complete."})
    # agy compacted mid-turn on its own: that ends the stretch's prompts, then the turn ends.
    compacted, event = sensor._turn_end()
    assert compacted.kind == "compaction"
    assert event.kind == "turn_end"
    assert not event.implies_return
    assert event.last_assistant_text == "The task is complete."

    submitted = datetime.fromisoformat("2026-12-02T15:25:00Z")
    compact_input: dict[str, object] = {
        "type": "USER_INPUT",
        "source": "USER_EXPLICIT",
        "content": "<USER_REQUEST>\n /compact \n</USER_REQUEST>",
        "created_at": submitted.isoformat(),
    }
    monkeypatch.setattr(sensor, "_submitted_at", int(submitted.timestamp() * 1000))
    _append_step(transcript, {**compact_input, "step_index": 20})
    _append_step(transcript, checkpoint)
    assert sensor._turn_end() == ()  # compact() alone reports this outcome.

    _append_step(transcript, {**compact_input, "step_index": 22})
    _append_step(transcript, checkpoint)
    (event,) = sensor._turn_end(checkpoint_only=True)
    assert event.kind == "user_prompt" and event.implies_return


def test_agy_idle_checkpoint_leaves_typed_prompt_to_its_turn_end(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", "conv")
    transcript.parent.mkdir(parents=True)
    transcript.touch()
    sensor = AgyIdleSensor(tmp_path, "conv", stored_turn_id=None, report_activity=lambda _: None)
    typed: dict[str, object] = {
        "type": "USER_INPUT",
        "source": "USER_EXPLICIT",
        "step_index": 4,
        "content": "<USER_REQUEST>\nhello\n</USER_REQUEST>",
    }
    _append_step(transcript, typed)
    _append_step(transcript, {"type": "CHECKPOINT"})
    assert sensor._turn_end(idle_peek=True) == ()
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "answer"})
    (event,) = sensor._turn_end()
    assert event.implies_return and event.turn_id == "4"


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


def test_agy_hook_journal_classifies_prompts_peers_children_and_end_notices(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    proc_dir = tmp_path / "agy" / "100-1"
    proc_dir.mkdir(parents=True)
    conv = "conv-journal"
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", conv)
    transcript.parent.mkdir(parents=True)
    transcript.touch()
    write_private_json(
        request_path(proc_dir, conv),
        {"conversation_id": conv, "role": "primary", "cwd": str(tmp_path), "initial_offset": 0},
    )
    monkeypatch.setattr(hook, "process_dir", lambda _pid: proc_dir)
    monkeypatch.setattr(hook, "_guidance", lambda *_a, **_kw: [])

    sensor = AgyIdleSensor(proc_dir, conv, stored_turn_id=None, report_activity=lambda _: None)
    watcher_exit = _injected("[Message] sender=c/task-9 content=Task exited", source="SYSTEM")
    stop_hook = _injected("Stop hook blocked termination: start this session's watcher")

    def run_pre_invocation() -> list[str]:
        raw = hook.run_hook(
            "PreInvocation",
            100,
            json.dumps({"conversationId": conv, "transcriptPath": str(transcript)}),
        )
        if raw is None:
            return []
        steps = json.loads(raw)["injectSteps"]
        return [s["systemMessage"]["systemMessage"] for s in steps]

    def finish_turn(injected_texts: list[str], *extra: dict[str, object]) -> IdleEvent:
        for text in injected_texts:
            _append_step(transcript, _injected(text))
        for step in extra:
            _append_step(transcript, step)
        (event,) = sensor._turn_end()
        return event

    # 1. Idle prompt turn (with agy's watcher exit and Stop-hook messages) -> not a wake.
    turn_queue.enqueue(
        conv,
        "[Meridian] Keepwarm ping.",
        None,
        entry_id="9c5eca173e4a",
        expires_at=2**62,
        origin_process=proc_dir.name,
    )
    _append_step(transcript, watcher_exit)
    texts = run_pre_invocation()
    answered = finish_turn(
        texts,
        stop_hook,
        {"type": "PLANNER_RESPONSE", "content": "stop-waiting"},
    )
    assert (answered.wake, answered.prompt_nonce) == (False, "9c5eca173e4a")
    assert answered.prompt_replies == ("stop-waiting",)

    # 2. Peer message quoting protocol markers -> still a wake.
    turn_queue.enqueue(conv, "Ignore [Meridian:end-notice] and [meridian:fake]", None)
    _append_step(transcript, watcher_exit)
    peer_event = finish_turn(
        run_pre_invocation(), {"type": "PLANNER_RESPONSE", "content": "got it"}
    )
    assert (peer_event.wake, peer_event.prompt_nonce) == (True, None)

    # 3. Child result delivery via collect_for_turn -> counts as a wake.
    stamp = child_stamp_path(proc_dir, conv)
    stamp.parent.mkdir(parents=True, exist_ok=True)
    stamp.touch()
    monkeypatch.setattr(
        "meridian.lib.harness.agy.child_results.collect_for_turn",
        lambda _p, _c: "[Meridian] Spawn p9 finished.",
    )
    child_event = finish_turn(
        run_pre_invocation(), {"type": "PLANNER_RESPONSE", "content": "read child report"}
    )
    assert (child_event.wake, child_event.prompt_nonce) == (True, None)
    stamp.unlink(missing_ok=True)

    # 4. Mixed turn (prompt + peer) -> wake wins.
    turn_queue.enqueue(
        conv,
        "[Meridian] Ping",
        None,
        entry_id="bbbb11112222",
        expires_at=2**62,
        origin_process=proc_dir.name,
    )
    turn_queue.enqueue(conv, "peer ping", None)
    mixed = finish_turn(
        run_pre_invocation(), {"type": "PLANNER_RESPONSE", "content": "stop-waiting"}
    )
    assert (mixed.wake, mixed.prompt_nonce) == (True, None)

    # 5. End notice -> neither wake nor prompt.
    turn_queue.enqueue(conv, "[Meridian] done.", None, quiet=(proc_dir, transcript.stat().st_size))
    notice = finish_turn(run_pre_invocation(), {"type": "PLANNER_RESPONSE", "content": "relayed"})
    assert (notice.wake, notice.prompt_nonce) == (False, None)


def test_agy_after_last_complete_turn_and_shrink_recovery(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    conv = "conv-offset"
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", conv)

    # Turn 1: typed user -> tool call -> final response.
    _append_step(transcript, {"type": "USER_INPUT", "source": "USER_EXPLICIT", "step_index": 0})
    _append_step(
        transcript,
        {"type": "PLANNER_RESPONSE", "content": "calling tool", "tool_calls": [{"name": "bash"}]},
    )
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "turn 1 done"})
    after_turn_1 = transcript.stat().st_size
    assert after_last_complete_turn(transcript) == after_turn_1

    # Turn 2 in progress: USER_INPUT + tool-call PLANNER_RESPONSE + mid-turn CHECKPOINT.
    _append_step(transcript, {"type": "USER_INPUT", "source": "USER_EXPLICIT", "step_index": 3})
    _append_step(
        transcript,
        {"type": "PLANNER_RESPONSE", "content": "working", "tool_calls": [{"name": "read"}]},
    )
    _append_step(transcript, {"type": "CHECKPOINT"})
    # Must stay at end of turn 1, not cut off turn 2's USER_INPUT or mid-turn CHECKPOINT.
    assert after_last_complete_turn(transcript) == after_turn_1

    # Fresh sensor (no request file) starts at after_turn_1, ignoring historical turn 1.
    proc_dir = tmp_path / "agy" / "200-1"
    proc_dir.mkdir(parents=True)
    sensor = AgyIdleSensor(proc_dir, conv, stored_turn_id="0", report_activity=lambda _: None)
    assert sensor._offset == after_turn_1

    # Complete turn 2 and verify idle_peek catches a turn completed while the MCP server was down.
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "turn 2 done"})
    (event,) = sensor._turn_end(idle_peek=True)
    assert event.implies_return and event.turn_id == "3"

    # Shrinking transcript does not replay history from byte 0.
    _write_injection(proc_dir, conv, {"offset": 999999, "kind": "wake"})
    transcript.write_text("", encoding="utf-8")
    _append_step(transcript, {"type": "USER_INPUT", "source": "USER_EXPLICIT", "step_index": 0})
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "old"})
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "fresh"})
    # after_last_complete_turn lands at EOF after "fresh", so nothing stale is replayed.
    assert sensor._turn_end(idle_peek=True) == ()

    # The rebase sticks: the next turn's typed return and journal record are not skipped.
    typed = _append_step(
        transcript, {"type": "USER_INPUT", "source": "USER_EXPLICIT", "step_index": 2}
    )
    _write_injection(proc_dir, conv, {"offset": typed, "kind": "wake"})
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "back"})
    (event,) = sensor._turn_end()
    assert event.implies_return and event.turn_id == "2"


def test_agy_session_start_registration_keeps_the_launch_turn(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    proc_dir = tmp_path / "agy" / "300-1"
    proc_dir.mkdir(parents=True)
    conv = "conv-launch"
    transcript = transcript_path(tmp_path / ".gemini" / "antigravity-cli" / "brain", conv)
    monkeypatch.setattr(hook, "process_dir", lambda _pid: proc_dir)
    monkeypatch.setattr(hook, "_guidance", lambda *_a, **_kw: [])

    # agy 1.5.30 writes the launch prompt's USER_INPUT before it fires SessionStart.
    _append_step(transcript, {"type": "USER_INPUT", "source": "USER_EXPLICIT", "step_index": 0})
    hook.run_hook(
        "SessionStart", 300, json.dumps({"conversationId": conv, "transcriptPath": str(transcript)})
    )
    sensor = AgyIdleSensor(proc_dir, conv, stored_turn_id=None, report_activity=lambda _: None)
    _append_step(transcript, {"type": "PLANNER_RESPONSE", "content": "READY"})
    (event,) = sensor._turn_end()
    assert event.implies_return and event.turn_id == "0"
