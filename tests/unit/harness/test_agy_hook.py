"""Pins what ``agy`` reads from the hook and how queued messages are confirmed."""

import json
import os
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path

import pytest

from meridian.lib.core.delivery import MessageSender
from meridian.lib.harness.agy import turn_queue
from meridian.lib.harness.agy.holds import HeldRow, call_env
from meridian.lib.harness.agy.hook import run_hook
from meridian.lib.harness.agy.mcp_server import root_conversation
from meridian.lib.harness.agy.notices import send_owed_notices
from meridian.lib.harness.agy.state import (
    ADOPT_ENV,
    agy_root,
    asked_path,
    busy_path,
    format_adopt_handle,
    inflight_path,
    is_safe_id,
    process_dir,
    read_json,
    request_path,
    watch_lock_path,
    write_private_json,
)
from meridian.lib.ops.mars import MarsAgentView
from meridian.lib.platform import fcntl
from tests.support.fakes import FakeClock


@pytest.fixture(autouse=True)
def agy_home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    return tmp_path


@pytest.fixture(autouse=True)
def agy_argv(monkeypatch: pytest.MonkeyPatch) -> list[bytes]:
    # The hook sees pytest's process, whose -p is not agy print mode.
    cmdline = Path(f"/proc/{os.getpid()}/cmdline")
    read_bytes = Path.read_bytes
    argv = [b"agy"]

    def agy_cmdline(path: Path) -> bytes:
        return b"\0".join(argv) + b"\0" if path == cmdline else read_bytes(path)

    monkeypatch.setattr(Path, "read_bytes", agy_cmdline)
    return argv


def _sender(spawn_id: str) -> MessageSender:
    return MessageSender(spawn_id, "/other/project")


def _payload(conversation: str, store: Path, **extra: object) -> str:
    transcript = store / "brain" / conversation / ".system_generated" / "logs" / "t.jsonl"
    return json.dumps(
        {
            "conversationId": conversation,
            "artifactDirectoryPath": str(store / "brain" / conversation),
            "transcriptPath": str(transcript),
            **extra,
        }
    )


def _messages(reply: str | None) -> list[str]:
    assert reply is not None
    return [step["systemMessage"]["systemMessage"] for step in json.loads(reply)["injectSteps"]]


def _acknowledged_row(proc: Path, home: Path) -> None:
    write_private_json(
        proc / "rows" / "c1.json",
        {
            "spawn_id": "p1",
            "chat_id": "c1",
            "project_root": str(home),
            "runtime_root": str(home / "runtime"),
        },
    )


def _step(kind: str, text: str = "") -> str:
    return json.dumps({"type": kind, "content": text}, separators=(",", ":")) + "\n"


def test_static_guidance_and_session_facts_are_each_injected_once(agy_home: Path) -> None:
    pid = os.getpid()
    payload = _payload("c1", agy_home, cwd=str(agy_home))

    # The first call registers the conversation, whatever its event, and carries the guidance.
    (static,) = _messages(run_hook("PreInvocation", pid, payload))
    assert "# Meridian capabilities" in static
    assert run_hook("PreInvocation", pid, payload) is None

    proc = process_dir(pid)
    assert proc is not None
    _acknowledged_row(proc, agy_home)
    (facts,) = _messages(run_hook("PreInvocation", pid, payload))
    assert facts.startswith("# Meridian session")
    assert "MERIDIAN_" not in facts
    assert run_hook("PreInvocation", pid, payload) is None


def test_guidance_follows_the_model_context_across_resume_and_compaction(
    agy_home: Path,
) -> None:
    pid = os.getpid()
    payload = _payload("c1", agy_home, cwd=str(agy_home))
    transcript = Path(json.loads(payload)["transcriptPath"])
    transcript.parent.mkdir(parents=True)
    proc = process_dir(pid)
    assert proc is not None
    _acknowledged_row(proc, agy_home)

    # A resumed conversation: this process registers it, and the transcript already holds both.
    held = _messages(run_hook("PreInvocation", pid, payload))
    transcript.write_text("".join(_step("SYSTEM_MESSAGE", text) for text in held))
    for directory in ("requests", "briefed", "seen"):
        for path in (proc / directory).glob("*"):
            path.unlink()
    assert run_hook("PreInvocation", pid, payload) is None

    # A compaction drops both; a half-written last line is not read yet.
    with transcript.open("a") as handle:
        handle.write(_step("CHECKPOINT", "summary"))
        handle.write('{"type":"USER_INPUT","con')
    after = _messages(run_hook("PreInvocation", pid, payload))
    assert [text.startswith("# Meridian") for text in after] == [True, True]
    assert run_hook("PreInvocation", pid, payload) is None


def test_profile_reaches_a_fresh_conversation_and_returns_after_compaction(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The flag is process-wide: an older conversation in that process never gains a profile."""

    pid = os.getpid()
    rev = agy_home / "rev.md"
    rev.write_text("---\nname: rev\n---\n\n# Rev\n\nReview it.\n")
    # Mars resolves the name and its skills; the parity test runs the real one.
    monkeypatch.setattr(
        "meridian.lib.ops.mars.mars_agent_view",
        lambda _cwd, _name: MarsAgentView(
            row={
                "source_path": rev.as_posix(),
                "skills_structured": {"load": ["a"], "available": ["b", "a"]},
            }
        ),
    )
    monkeypatch.setenv("_MERIDIAN_AGY_AGENT", "rev")
    monkeypatch.setenv("_MERIDIAN_AGY_DELIVER_PROFILE", "1")

    fresh = _payload("c1", agy_home, cwd=str(agy_home))
    profile, *_ = _messages(run_hook("SessionStart", pid, fresh))
    assert profile.startswith("# Agent Profile: rev\n")
    assert "# Rev\n\nReview it." in profile
    assert profile.endswith(
        "Load these skills before starting, unless they are already in your context: /a.\n\n"
        "Additional skills are available if relevant to the task (check their descriptions "
        "before loading): /b."
    )

    # Opened in the same process, a conversation the model already answered gets none.
    older = _payload("c2", agy_home, cwd=str(agy_home))
    transcript = Path(json.loads(older)["transcriptPath"])
    transcript.parent.mkdir(parents=True)
    transcript.write_text(_step("USER_INPUT", "hi") + _step("PLANNER_RESPONSE", "hello"))
    assert not any(
        text.startswith("# Agent Profile")
        for text in _messages(run_hook("SessionStart", pid, older))
    )

    # A profile block before a compaction comes back, even without the launch command's env.
    monkeypatch.delenv("_MERIDIAN_AGY_AGENT")
    monkeypatch.delenv("_MERIDIAN_AGY_DELIVER_PROFILE")
    transcript.write_text(
        _step("SYSTEM_MESSAGE", profile)
        + _step("PLANNER_RESPONSE", "ok")
        + _step("CHECKPOINT", "s")
    )
    proc = process_dir(pid)
    assert proc is not None
    (proc / "seen" / "c2").unlink()
    assert _messages(run_hook("PreInvocation", pid, older))[0] == profile


def test_unwritable_markers_never_stop_the_inbox(agy_home: Path) -> None:
    pid = os.getpid()
    payload = _payload("c1", agy_home, cwd=str(agy_home))
    run_hook("PreInvocation", pid, payload)
    proc = process_dir(pid)
    assert proc is not None
    for marker in ("seen", "briefed"):
        for path in (proc / marker).glob("*"):
            path.unlink()
        if (proc / marker).exists():
            (proc / marker).rmdir()
        (proc / marker).write_text("not a directory")
    write_private_json(
        proc / "rows" / "c1.json",
        {"spawn_id": "p1", "chat_id": "c1", "project_root": str(agy_home), "runtime_root": "r"},
    )
    turn_queue.enqueue("c1", "hello", _sender("p9"))

    texts = _messages(run_hook("PreInvocation", pid, payload))
    assert any("hello" in text for text in texts)


def test_no_opinion_prints_nothing_and_bad_input_never_raises(agy_home: Path) -> None:
    assert run_hook("PreInvocation", os.getpid(), "not json") is None
    assert run_hook("Stop", os.getpid(), _payload("c1", agy_home)) is None


def test_subagent_is_marked_and_ignored(agy_home: Path) -> None:
    parent_subagents = agy_home / "brain" / "par" / ".system_generated" / "subagents"
    parent_subagents.mkdir(parents=True)
    (parent_subagents / "kid.json").write_text("{}")
    pid = os.getpid()
    run_hook("SessionStart", pid, _payload("par", agy_home))
    turn_queue.enqueue("kid", "hello", None)

    assert run_hook("SessionStart", pid, _payload("kid", agy_home)) is None
    assert run_hook("PreInvocation", pid, _payload("kid", agy_home)) is None
    proc = process_dir(pid)
    assert proc is not None
    kid = read_json(request_path(proc, "kid"))
    par = read_json(request_path(proc, "par"))
    assert kid is not None and kid["role"] == "subagent"
    assert par is not None and par["role"] == "primary"


def _stop_after_turn(agy_home: Path, conversation: str, **payload: object) -> str | None:
    proc = process_dir(os.getpid())
    assert proc is not None
    busy = busy_path(proc, conversation)
    busy.parent.mkdir(parents=True, exist_ok=True)
    busy.touch()  # what guard.sh does on every PreInvocation
    return run_hook("Stop", os.getpid(), _payload(conversation, agy_home, **payload))


def test_stop_asks_for_the_watcher_once_a_turn_then_ends_the_turn(agy_home: Path) -> None:
    pid = os.getpid()
    run_hook("SessionStart", pid, _payload("c1", agy_home))
    proc = process_dir(pid)
    assert proc is not None

    reply = json.loads(_stop_after_turn(agy_home, "c1") or "")

    assert reply["decision"] == "continue"
    assert "/usr/bin/perl" in reply["reason"]
    assert f"{proc.name} c1" in reply["reason"]
    assert "Bypass" not in reply["reason"]
    assert busy_path(proc, "c1").exists()  # the turn goes on
    assert asked_path(proc, "c1").exists()

    # The continuation's own Stop: declined or not, the turn ends and nothing asks again.
    assert _stop_after_turn(agy_home, "c1") is None
    assert not busy_path(proc, "c1").exists()
    assert not asked_path(proc, "c1").exists()


@pytest.mark.parametrize("reason", ["watcher", "cancelled", "subagent", "print-mode"])
def test_stop_does_not_ask_for_a_watcher_when_ineligible(
    agy_home: Path, agy_argv: list[bytes], reason: str
) -> None:
    pid = os.getpid()
    proc = process_dir(pid)
    assert proc is not None
    run_hook("SessionStart", pid, _payload("c1", agy_home))

    if reason == "subagent":
        subagents = agy_home / "brain" / "c1" / ".system_generated" / "subagents"
        subagents.mkdir(parents=True)
        (subagents / "kid.json").write_text("{}")
        run_hook("SessionStart", pid, _payload("kid", agy_home))
        conversation = "kid"
    else:
        conversation = "c1"

    if reason == "watcher":
        with _held_watch_lock(proc, conversation):
            assert _stop_after_turn(agy_home, conversation) is None
            assert not busy_path(proc, conversation).exists()
    elif reason == "print-mode":
        agy_argv.append(b"--print")
        assert _stop_after_turn(agy_home, conversation) is None
        agy_argv.pop()
    else:
        payload = {"terminationReason": "USER_CANCELED"} if reason == "cancelled" else {}
        assert _stop_after_turn(agy_home, conversation, **payload) is None
    assert not busy_path(proc, conversation).exists()
    assert _stop_after_turn(agy_home, "c1") is not None


def test_stop_backs_off_after_two_declined_asks_then_asks_again_on_schedule(
    agy_home: Path,
) -> None:
    pid = os.getpid()
    for conversation in ("c1", "c2"):
        run_hook("SessionStart", pid, _payload(conversation, agy_home))
    proc = process_dir(pid)
    assert proc is not None

    def declined_ask() -> None:
        assert _stop_after_turn(agy_home, "c1") is not None  # asked
        assert _stop_after_turn(agy_home, "c1") is None  # the continuation ended, no watcher

    declined_ask()
    declined_ask()
    for _ in range(2):  # skips 2 turn ends, then asks once more
        assert _stop_after_turn(agy_home, "c1") is None
    declined_ask()
    for _ in range(4):  # a further miss doubles the skip
        assert _stop_after_turn(agy_home, "c1") is None
    assert _stop_after_turn(agy_home, "c1") is not None
    assert _stop_after_turn(agy_home, "c2") is not None  # a new conversation starts fresh

    with _held_watch_lock(proc, "c1"):
        assert _stop_after_turn(agy_home, "c1") is None  # a running watcher resets it all
    assert _stop_after_turn(agy_home, "c1") is not None


@contextmanager
def _held_watch_lock(proc: Path, conversation: str) -> Generator[None]:
    path = watch_lock_path(proc, conversation)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_RDONLY | os.O_CREAT, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX)
    try:
        yield
    finally:
        os.close(fd)


@pytest.mark.parametrize("shown_on_retry", [True, False], ids=["confirmed", "exhausted"])
def test_stop_retries_unconfirmed_inbox_entries(agy_home: Path, shown_on_retry: bool) -> None:
    pid = os.getpid()
    payload = _payload("c1", agy_home)
    transcript = Path(json.loads(payload)["transcriptPath"])
    run_hook("SessionStart", pid, payload)
    sender = _sender("p7")
    entry = turn_queue.enqueue("c1", "[Meridian] Message from spawn p7. Reply.\n\nping", sender)

    assert _messages(run_hook("PreInvocation", pid, payload)) == entry.render_steps()
    assert entry.sender == sender
    assert run_hook("PreInvocation", pid, payload) is None  # no extra send mid-turn
    _stop_after_turn(agy_home, "c1")
    assert not inflight_path("c1").exists()

    if shown_on_retry:
        assert _messages(run_hook("PreInvocation", pid, payload)) == entry.render_steps()
        transcript.parent.mkdir(parents=True)
        transcript.write_text(f"injected by a PreInvocation hook: [meridian:{entry.id}] ping\n")
        _stop_after_turn(agy_home, "c1")
        assert not inflight_path("c1").exists()
        assert not turn_queue.inbox_path("c1").exists()
    else:
        for _ in range(turn_queue.MAX_ATTEMPTS - 1):
            assert _messages(run_hook("PreInvocation", pid, payload)) == entry.render_steps()
            _stop_after_turn(agy_home, "c1")
        assert run_hook("PreInvocation", pid, payload) is None
        _stop_after_turn(agy_home, "c1")
        assert inflight_path("c1").exists()  # kept for the notice sweep


def test_confirm_reads_from_the_earliest_batch_left_by_a_turn_without_stop(
    agy_home: Path,
) -> None:
    transcript = agy_home / "t.jsonl"
    transcript.write_text("[meridian:old1] from an older build\n")
    flight = inflight_path("c1")
    flight.parent.mkdir(parents=True)
    flight.write_text('{"id":"old1","text":"x","sender":null,"attempts":1}\n')  # no offset

    cancelled = turn_queue.enqueue("c1", "cancelled turn", None)
    assert turn_queue.claim("c1", str(transcript), proc_dir=agy_home / "proc") != []
    with transcript.open("a") as handle:  # an Esc: the marker landed, no Stop ran
        handle.write(f"[meridian:{cancelled.id}] cancelled turn\n")
    shown = turn_queue.enqueue("c1", "next turn", None)
    lost = turn_queue.enqueue("c1", "lost", None)
    turn_queue.claim("c1", str(transcript), proc_dir=agy_home / "proc")
    with transcript.open("a") as handle:
        handle.write(f"[meridian:{shown.id}] next turn\n")

    turn_queue.confirm("c1", str(transcript))

    queued = [json.loads(line) for line in turn_queue.inbox_path("c1").read_text().splitlines()]
    assert [e["id"] for e in queued] == [lost.id]
    assert not inflight_path("c1").exists()


def test_crash_in_claim_then_stop_shows_the_message_once(agy_home: Path) -> None:
    transcript = agy_home / "t.jsonl"
    transcript.write_text("x\n")
    entry = turn_queue.enqueue("c1", "ping", None)
    batch = turn_queue.claim("c1", str(transcript), proc_dir=agy_home / "proc")
    # claim was killed before it unlinked the inbox: nothing was injected, the id is in both.
    turn_queue.inbox_path("c1").write_text(entry.to_line() + "\n")

    turn_queue.confirm("c1", str(transcript))  # the turn's Stop: no marker

    assert [e.id for e in turn_queue.claim("c1", str(transcript), proc_dir=agy_home / "proc")] == [
        entry.id
    ]
    assert len(batch) == 1
    flying = [json.loads(line) for line in inflight_path("c1").read_text().splitlines()]
    assert [(e["id"], e["attempts"]) for e in flying] == [(entry.id, 2)]


def test_prompts_are_queued_with_no_sender_only_while_a_watcher_runs(agy_home: Path) -> None:
    import asyncio

    from meridian.lib.harness.agy.idle import AgyIdleSensor

    FAR = 2**62
    proc = agy_home / "proc"
    sensor = AgyIdleSensor(proc, "c1", stored_turn_id=None, report_activity=lambda _activity: None)

    # No watcher: it could not wake the session, so prompt_facts refuses.
    no_watcher = asyncio.run(sensor.prompt_facts("reminder"))
    assert no_watcher.refusal is not None
    assert no_watcher.refusal.reason == "no watcher is running"
    assert turn_queue.claim("c1", None, proc_dir=agy_home / "proc") == []

    # A busy mark (a running turn, or an Esc that left it) means no wake is possible.
    busy = busy_path(proc, "c1")
    busy.parent.mkdir(parents=True, exist_ok=True)
    busy.touch()
    with _held_watch_lock(proc, "c1"):
        busy_facts = asyncio.run(sensor.prompt_facts("ping"))
        assert busy_facts.refusal is not None
        assert busy_facts.refusal.reason == "a turn is running"
    busy.unlink()

    with _held_watch_lock(proc, "c1"):
        ready = asyncio.run(sensor.prompt_facts("ping"))
        assert ready.refusal is None
        sent_outcome = asyncio.run(
            sensor.send(nonce="abc123def456", text="keepwarm ping", expires_at=FAR)
        )
        assert sent_outcome.refusal is None
    (entry,) = turn_queue.claim("c1", None, proc_dir=agy_home / "proc")
    assert entry.sender is None
    assert entry.id == "abc123def456"
    assert entry.text == "keepwarm ping"


@pytest.mark.parametrize(
    ("latest", "expected_tokens"),
    [
        ({"type": "PLANNER_RESPONSE", "input_tokens": 2, "cache_read_tokens": 99_998}, 100_000),
        ({"type": "PLANNER_RESPONSE", "input_tokens": 1, "cache_read_tokens": 99_998}, 99_999),
        ({"type": "PLANNER_RESPONSE", "content": "usage missing"}, 200_000),
        ({"type": "CHECKPOINT"}, None),
    ],
)
def test_agy_reminder_reports_latest_context_tokens_and_compaction_capability(
    agy_home: Path,
    monkeypatch: pytest.MonkeyPatch,
    latest: dict[str, object],
    expected_tokens: int | None,
) -> None:
    import asyncio

    from meridian.lib.harness.agy.idle import AgyIdleSensor
    from meridian.lib.harness.agy.state import native_store
    from meridian.lib.harness.agy.terminal import Terminal
    from meridian.lib.harness.agy.transcript import transcript_path

    async def verify(_terminal: Terminal, _proc: Path) -> None:
        pass

    monkeypatch.setattr(Terminal, "verify", verify)
    proc = agy_home / "proc"
    write_private_json(request_path(proc, "c1"), {"terminal": {"herdr_terminal": "t1"}})
    transcript = transcript_path(native_store(), "c1")
    transcript.parent.mkdir(parents=True)
    transcript.write_text(
        "".join(
            json.dumps(step) + "\n"
            for step in [
                {"type": "PLANNER_RESPONSE", "input_tokens": 200_000, "cache_read_tokens": 0},
                latest,
                {"type": "SYSTEM_MESSAGE", "content": "not a response"},
            ]
        )
    )
    sensor = AgyIdleSensor(proc, "c1", stored_turn_id=None, report_activity=lambda _activity: None)
    with _held_watch_lock(proc, "c1"):
        facts = asyncio.run(sensor.prompt_facts("reminder"))
    assert facts.refusal is None
    assert facts.context_tokens == expected_tokens
    assert facts.can_compact is True
    assert facts.compact_unavailable_reason is None


def test_meridian_prompts_expire_when_the_cache_goes_cold(agy_home: Path) -> None:
    clock = FakeClock(start=1000)
    now = int(clock.time() * 1000)
    turn_queue.enqueue("c1", "stale", None, expires_at=now - 1)
    live = turn_queue.enqueue("c1", "live", None, expires_at=now + 60_000)
    turn_queue.enqueue("c1", "near expiry", None, expires_at=now + 1_000)
    # An older build's line has no ``expires_at``; so does a peer message.
    with turn_queue.inbox_path("c1").open("a") as handle:
        handle.write('{"id":"old","text":"old","sender":null,"attempts":0}\n')
    peer = turn_queue.enqueue("c1", "from a peer", _sender("p1"))

    claimed = turn_queue.claim("c1", None, proc_dir=agy_home / "proc", clock=clock)
    assert [e.text for e in claimed] == ["live", "near expiry", "old", "from a peer"]
    assert "received it" not in live.render_steps()[0]
    assert "say in your reply that you received it" in peer.render_steps()[0]

    # Shown nowhere, so ``confirm`` re-queues them; one that expired since the claim is dropped.
    clock.advance(1)
    turn_queue.confirm("c1", None, clock=clock)
    assert sorted(e.text for e in turn_queue._read_entries(turn_queue.inbox_path("c1"))) == [
        "from a peer",
        "live",
        "old",
    ]


def test_claim_gives_up_while_another_process_holds_the_lock(agy_home: Path) -> None:
    from meridian.lib.platform import fcntl

    turn_queue.enqueue("c1", "ping", None)
    lock_path = turn_queue._lock_path("c1")  # pyright: ignore[reportPrivateUsage]
    fd = os.open(lock_path, os.O_RDWR)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        assert turn_queue.claim("c1", None, proc_dir=agy_home / "proc") == []
    finally:
        os.close(fd)
    assert len(turn_queue.claim("c1", None, proc_dir=agy_home / "proc")) == 1


def test_tool_call_runs_as_its_root_conversations_row() -> None:
    meta = {
        "antigravity.google/conversation_id": "kid",
        "antigravity.google/root_conversation_id": "root",
    }
    assert root_conversation(meta) == "root"
    assert root_conversation({"antigravity.google/conversation_id": "solo"}) == "solo"
    assert root_conversation({"antigravity.google/root_conversation_id": "../x"}) is None

    row = HeldRow("p4", "c4", Path("/proj"), Path("/runtime"), Path("/proj"), may_spawn=True)
    env = call_env(row)
    assert (env["MERIDIAN_SPAWN_ID"], env["MERIDIAN_CHAT_ID"]) == ("p4", "c4")
    assert env["MERIDIAN_PROJECT_DIR"] == "/proj"
    assert env["_MERIDIAN_DEPTH"] == "0"


def test_closed_conversation_notifies_only_for_undelivered_messages(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    sent: list[str] = []
    monkeypatch.setattr(
        "meridian.lib.harness.agy.notices._send",
        lambda sender, text: sent.append(sender.spawn_id),
    )
    transcript = agy_home / "t.jsonl"
    write_private_json(
        agy_root() / "999999-1" / "requests" / "c1.json",
        {"role": "primary", "transcript_path": str(transcript)},
    )
    seen = turn_queue.enqueue("c1", "first", _sender("p8"))
    turn_queue.enqueue("c1", "second", _sender("p9"))
    turn_queue.enqueue("c1", "third", None)
    turn_queue.claim(
        "c1", None, proc_dir=agy_home / "proc"
    )  # all go out; the transcript will show only the first
    transcript.write_text(f"[meridian:{seen.id}] first\n")

    send_owed_notices()

    assert sent == ["p9"]
    assert not inflight_path("c1").exists()
    assert not turn_queue.inbox_path("c1").exists()
    send_owed_notices()
    assert sent == ["p9"]


def test_reopened_hold_releases_its_launch_slot_when_the_hold_fails(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from types import SimpleNamespace

    from meridian.lib.harness.agy import holds
    from meridian.lib.launch import primary_hold

    class Slot:
        released = False

        def __enter__(self) -> "Slot":
            return self

        def __exit__(self, *exc: object) -> None:
            self.released = True

    slot = Slot()
    spawn = SimpleNamespace(id="p1")
    reopened = holds._Reopen("c1", SimpleNamespace(slot=slot, spawn=spawn))  # pyright: ignore[reportArgumentType]
    monkeypatch.setattr(holds, "_reopen", lambda *_, **__: reopened)

    def fail(*_args: object, **_kwargs: object) -> None:
        raise RuntimeError("hold failed")

    monkeypatch.setattr(primary_hold, "primary_hold", fail)

    with pytest.raises(RuntimeError, match="hold failed"):
        holds._hold_row(holds._Hold("conv"), {"cwd": str(agy_home)}, agy_home)
    assert slot.released


def test_launch_directory_handle_files_the_row_under_the_launch_project(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = agy_home / "project"
    context = agy_home / "home" / "context" / "p" / "archive" / "work"
    # agy reports cwd as the first of its sorted workspace paths.
    payload = _payload(
        "c1", agy_home, cwd=str(context), workspacePaths=[str(context), str(project)]
    )
    monkeypatch.setenv("_MERIDIAN_AGY_PROJECT", str(project))

    run_hook("SessionStart", os.getpid(), payload)
    proc_dir = process_dir(os.getpid())
    assert proc_dir is not None
    request = read_json(request_path(proc_dir, "c1"))

    assert request is not None
    assert request["cwd"] == str(project)


@pytest.mark.parametrize(
    "entry",
    [
        {"command": "custom-meridian", "args": ["harness-mcp", "agy"]},
        {"command": "meridian", "args": ["different"]},
    ],
)
def test_hook_warns_without_overwriting_a_conflicting_mcp_server(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch, entry: dict[str, object]
) -> None:
    monkeypatch.setenv("HOME", str(agy_home))
    path = agy_home / ".gemini" / "config" / "mcp_config.json"
    write_private_json(path, {"mcpServers": {"meridian": entry}})
    original = path.read_bytes()

    run_hook("SessionStart", os.getpid(), _payload("c1", agy_home, cwd=str(agy_home)))

    assert path.read_bytes() == original
    assert (
        f"{path}: keeping the existing meridian MCP entry; "
        'expected command "meridian" with args ["harness-mcp", "agy"]'
        in (agy_root() / "hook-errors.log").read_text()
    )


def test_adopt_handle_requires_matching_launcher_parent(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    handle = format_adopt_handle("p1", launcher_pid=os.getppid())
    assert not is_safe_id(handle)
    monkeypatch.setenv(ADOPT_ENV, handle)

    run_hook("SessionStart", os.getpid(), _payload("c1", agy_home, cwd=str(agy_home)))

    proc_dir = process_dir(os.getpid())
    assert proc_dir is not None
    request = read_json(request_path(proc_dir, "c1"))
    assert request is not None
    assert request.get("adopt_spawn_id") == "p1"


@pytest.mark.parametrize(
    "handle",
    [
        "nonexistent:notapid:birth",
        "../bad:1:2",
        "p1:{ppid}:wrongbirth",
    ],
)
def test_adopt_handle_ignores_non_matching_or_malformed_handles(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch, handle: str
) -> None:
    monkeypatch.setenv(ADOPT_ENV, handle.format(ppid=os.getppid()))

    run_hook("SessionStart", os.getpid(), _payload("c1", agy_home, cwd=str(agy_home)))

    proc_dir = process_dir(os.getpid())
    assert proc_dir is not None
    request = read_json(request_path(proc_dir, "c1"))
    assert request is not None
    assert "adopt_spawn_id" not in request


def test_adopt_handle_rejects_nested_agy_parent(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Simulate a nested agy whose parent is not the launcher that issued the handle.
    monkeypatch.setenv(ADOPT_ENV, format_adopt_handle("p1", launcher_pid=os.getpid()))

    run_hook("SessionStart", os.getpid(), _payload("c1", agy_home, cwd=str(agy_home)))

    proc_dir = process_dir(os.getpid())
    assert proc_dir is not None
    request = read_json(request_path(proc_dir, "c1"))
    assert request is not None
    assert "adopt_spawn_id" not in request


def test_adopt_handle_falls_back_for_plain_spawn_id(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(ADOPT_ENV, "p1")

    run_hook("SessionStart", os.getpid(), _payload("c1", agy_home, cwd=str(agy_home)))

    proc_dir = process_dir(os.getpid())
    assert proc_dir is not None
    request = read_json(request_path(proc_dir, "c1"))
    assert request is not None
    assert request.get("adopt_spawn_id") == "p1"


def test_append_instructions_lifecycle_and_new_conversation(
    agy_home: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Pins agy hook delivery: once, after compaction, on model change, and on /new."""
    from meridian.lib.core.domain import AppendInstructionPiece
    from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
    from meridian.lib.harness.agy.state import AGENT_ENV, PROJECT_ENV
    from meridian.lib.ops.runtime import resolve_runtime_root
    from meridian.lib.state import spawn_store

    monkeypatch.delenv("_MERIDIAN_AGY_RUNNER", raising=False)
    monkeypatch.setenv(PROJECT_ENV, str(agy_home))
    monkeypatch.setenv(AGENT_ENV, "coder")
    pid = os.getpid()
    runtime_root = resolve_runtime_root(agy_home)

    def _record_launch(
        spawn_id: str,
        *,
        model: str,
        pieces: tuple[AppendInstructionPiece, ...] | None,
    ) -> None:
        spawn_store.start_spawn(
            runtime_root,
            chat_id="c1",
            model=model,
            agent="coder",
            harness="agy",
            kind="primary",
            prompt="",
            spawn_id=spawn_id,
            launch_policy_snapshot=LaunchPolicySnapshot(
                model=model,
                harness="agy",
                agent="coder",
                model_selection_canonical_id=model,
                append_instructions=pieces,
            ),
        )

    luna_piece = AppendInstructionPiece(source="alias", name="luna", text="LUNA_GUIDANCE")
    terra_piece = AppendInstructionPiece(source="alias", name="terra", text="TERRA_GUIDANCE")
    _record_launch("p-luna", model="model-luna", pieces=(luna_piece,))
    monkeypatch.setenv(ADOPT_ENV, format_adopt_handle("p-luna", launcher_pid=os.getppid()))

    payload_c1 = _payload("c1", agy_home, cwd=str(agy_home))
    transcript_c1 = Path(json.loads(payload_c1)["transcriptPath"])
    transcript_c1.parent.mkdir(parents=True, exist_ok=True)
    transcript_c1.write_text("", encoding="utf-8")

    # 1. First call delivers static guidance + append_instructions once.
    first_msgs = _messages(run_hook("PreInvocation", pid, payload_c1))
    luna_blocks = [m for m in first_msgs if "LUNA_GUIDANCE" in m]
    assert len(luna_blocks) == 1
    assert "# Instructions for model-luna" in luna_blocks[0]
    transcript_c1.write_text(
        "".join(_step("SYSTEM_MESSAGE", m) for m in first_msgs), encoding="utf-8"
    )

    # 2. Not duplicated on repeat PreInvocation or when row appears (facts_due).
    assert run_hook("PreInvocation", pid, payload_c1) is None
    proc = process_dir(pid)
    assert proc is not None
    write_private_json(
        proc / "rows" / "c1.json",
        {
            "spawn_id": "p-luna",
            "chat_id": "c1",
            "project_root": str(agy_home),
            "runtime_root": str(runtime_root),
        },
    )
    facts_msgs = _messages(run_hook("PreInvocation", pid, payload_c1))
    assert any(m.startswith("# Meridian session") for m in facts_msgs)
    assert not any("LUNA_GUIDANCE" in m for m in facts_msgs)
    with transcript_c1.open("a", encoding="utf-8") as handle:
        for m in facts_msgs:
            handle.write(_step("SYSTEM_MESSAGE", m))

    # 3. Re-injected after compaction (CHECKPOINT drops earlier context).
    with transcript_c1.open("a", encoding="utf-8") as handle:
        handle.write(_step("CHECKPOINT", "compacted"))
    post_compact_msgs = _messages(run_hook("PreInvocation", pid, payload_c1))
    assert sum("LUNA_GUIDANCE" in m for m in post_compact_msgs) == 1
    with transcript_c1.open("a", encoding="utf-8") as handle:
        for m in post_compact_msgs:
            handle.write(_step("SYSTEM_MESSAGE", m))

    # 4. New block injected after model change (resumed launch row with new model).
    _record_launch("p-terra", model="model-terra", pieces=(terra_piece,))
    write_private_json(
        proc / "rows" / "c1.json",
        {
            "spawn_id": "p-terra",
            "chat_id": "c1",
            "project_root": str(agy_home),
            "runtime_root": str(runtime_root),
        },
    )
    with transcript_c1.open("a", encoding="utf-8") as handle:
        handle.write(_step("CHECKPOINT", "recheck"))
    switched_msgs = _messages(run_hook("PreInvocation", pid, payload_c1))
    terra_blocks = [m for m in switched_msgs if "TERRA_GUIDANCE" in m]
    assert len(terra_blocks) == 1
    assert "# Instructions for model-terra" in terra_blocks[0]
    assert not any("LUNA_GUIDANCE" in m for m in switched_msgs)

    # 5. /new second conversation in the same agy process also gets the launch's text.
    payload_c2 = _payload("c2", agy_home, cwd=str(agy_home))
    transcript_c2 = Path(json.loads(payload_c2)["transcriptPath"])
    transcript_c2.parent.mkdir(parents=True, exist_ok=True)
    transcript_c2.write_text("", encoding="utf-8")
    c2_first_msgs = _messages(run_hook("PreInvocation", pid, payload_c2))
    assert sum("LUNA_GUIDANCE" in m for m in c2_first_msgs) == 1
    c2_req = read_json(request_path(proc, "c2"))
    assert c2_req is not None
    assert "adopt_spawn_id" not in c2_req

    # Even after holds.py writes c2's own minimal row (append_instructions=None), compaction
    # in /new still falls back to the launcher's snapshot and re-delivers LUNA_GUIDANCE.
    _record_launch("p-c2-minimal", model="model-luna", pieces=None)
    write_private_json(
        proc / "rows" / "c2.json",
        {
            "spawn_id": "p-c2-minimal",
            "chat_id": "c2",
            "project_root": str(agy_home),
            "runtime_root": str(runtime_root),
        },
    )
    transcript_c2.write_text(_step("CHECKPOINT", "compacted"), encoding="utf-8")
    c2_post_compact = _messages(run_hook("PreInvocation", pid, payload_c2))
    assert sum("LUNA_GUIDANCE" in m for m in c2_post_compact) == 1
