"""``agy``'s idle sensor through ``run_hold_idle``, a real ``IdleService`` and a real store."""

import asyncio
import json
from contextlib import aclosing
from pathlib import Path
from types import MappingProxyType

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.agy import turn_queue
from meridian.lib.harness.agy.idle import AgyIdleSensor, detect_ttl
from meridian.lib.harness.agy.state import (
    busy_path,
    injections_path,
    native_store,
    read_sensor_state,
    watch_lock_path,
)
from meridian.lib.harness.idle_types import SidecarContext
from meridian.lib.launch.hold_idle import run_hold_idle
from meridian.lib.state.idle_store import IdleState, IdleStore, KeepwarmStore
from meridian.lib.state.paths import LaunchPaths
from tests.support.launch import LaunchClock

CONVERSATION = "c1"
SENSOR_POLL_SECONDS = 1.0


class Session:
    def __init__(self, root: Path) -> None:
        self.root = root
        self.proc = root / "proc"
        self.proc.mkdir()
        self.mark = busy_path(self.proc, CONVERSATION)
        self.mark.parent.mkdir(parents=True)
        self.transcript = (
            native_store() / CONVERSATION / ".system_generated" / "logs" / "transcript_full.jsonl"
        )
        self.transcript.parent.mkdir(parents=True)
        self.steps = 0
        self.store = IdleStore(root=root / "idle")
        self.kw_store = KeepwarmStore(root=root / "idle")
        self.clock = LaunchClock(start=1_800_000_000)

    def state(self) -> IdleState | None:
        return self.store.read("agy", CONVERSATION)

    def write(self, **step: object) -> int:
        offset = self.transcript.stat().st_size if self.transcript.exists() else 0
        step |= {"step_index": self.steps, "created_at": "2026-11-23T22:15:50Z"}
        with self.transcript.open("a") as handle:
            handle.write(json.dumps(step) + "\n")
        self.steps += 1
        return offset

    def record_injection(self, record: dict[str, object], *, proc: Path | None = None) -> None:
        path = injections_path(proc or self.proc, CONVERSATION)
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(record, separators=(",", ":")) + "\n")

    def sensor(self, stored: str | None = None, *, proc: Path | None = None) -> AgyIdleSensor:
        return AgyIdleSensor(
            proc or self.proc,
            CONVERSATION,
            stored_turn_id=stored,
            report_activity=lambda _activity: None,
            poll_seconds=SENSOR_POLL_SECONDS,
            clock=self.clock,
        )

    async def hold(self, *, reattach: bool, proc: Path | None = None) -> None:
        ctx = SidecarContext(
            harness_id=HarnessId.AGY,
            harness_session_id=CONVERSATION,
            env=MappingProxyType(
                {"MERIDIAN_HOME": str(self.root), "MERIDIAN_PROJECT_DIR": str(self.root)}
            ),
            tui_alive=lambda: True,
            launch=LaunchPaths(self.root / "runtime", SpawnId("p1"), None),
        )
        await run_hold_idle(
            lambda stored: self.sensor(stored, proc=proc),
            ctx,
            reattach=reattach,
            clock=self.clock,
            detect_ttl=detect_ttl,
        )

    async def play_turn(self, *, reattach: bool, typed: bool, proc: Path | None = None) -> None:
        mark = busy_path(proc or self.proc, CONVERSATION)
        mark.parent.mkdir(parents=True, exist_ok=True)
        mark.touch()
        async with asyncio.TaskGroup() as group:
            task = group.create_task(self.hold(reattach=reattach, proc=proc))
            deadline = await self.clock.wait_for_timer(SENSOR_POLL_SECONDS)
            if typed:
                self.write(
                    source="USER_EXPLICIT",
                    type="USER_INPUT",
                    content="<USER_REQUEST>\nhi\n</USER_REQUEST>",
                )
            else:
                self.write(source="SYSTEM", type="SYSTEM_MESSAGE", content="task exited")
            mark.unlink()
            self.clock.advance_to(deadline)
            # The sensor only requests another poll after its consumer has handled the turn.
            await self.clock.wait_for_timer(SENSOR_POLL_SECONDS)
            task.cancel()


@pytest.fixture
def session(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Session:
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path))
    return Session(tmp_path)


@pytest.mark.asyncio
@pytest.mark.parametrize("reattach", [False, True], ids=["new-process", "same-process"])
async def test_a_wake_does_not_count_as_a_return(session: Session, reattach: bool) -> None:
    await session.play_turn(reattach=False, typed=True)
    typed = session.state()
    assert typed is not None
    assert typed.last_turn_id == "0"

    second_proc = session.proc if reattach else session.root / "proc-2"
    second_proc.mkdir(exist_ok=True)
    await session.play_turn(reattach=reattach, typed=False, proc=second_proc)
    after = session.state()
    assert after is not None
    assert after.stretch == typed.stretch + (not reattach)
    assert after.anchor > typed.anchor
    if reattach:
        assert after.last_turn_id == "0"


@pytest.mark.asyncio
async def test_a_hold_stopped_before_its_first_turn_ends_closes_cleanly(session: Session) -> None:
    # No stretch is open yet: the user quit while the first turn ran.
    session.mark.touch()
    async with asyncio.TaskGroup() as group:
        task = group.create_task(session.hold(reattach=False))
        await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        task.cancel()
    assert task.cancelled()


@pytest.mark.asyncio
async def test_the_reply_to_a_prompt_meridian_sent_is_reported_with_the_turn_end(
    session: Session,
) -> None:
    import os

    from meridian.lib.platform import fcntl

    sensor = session.sensor()
    lock = watch_lock_path(session.proc, CONVERSATION)
    lock.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(lock, os.O_RDONLY | os.O_CREAT)
    fcntl.flock(fd, fcntl.LOCK_EX)  # a watcher runs
    try:
        assert (await sensor.prompt_facts("ping")).refusal is None
        assert (
            await sensor.send(nonce="a1b2c3d4e5f6", text="ping", expires_at=2**62)
        ).refusal is None
    finally:
        os.close(fd)
    (entry,) = turn_queue.claim(CONVERSATION, str(session.transcript), proc_dir=session.proc)
    assert entry.id == "a1b2c3d4e5f6"
    session.record_injection({"offset": entry.offset, "kind": "prompt", "nonce": entry.id})

    async def end_turn(first: str, reply: str) -> tuple[str, ...]:
        session.mark.touch()
        next_event = asyncio.create_task(anext(events))
        deadline = await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        # The first stream observation and later busy probes both see the turn start.
        assert await sensor.busy()
        session.write(type="SYSTEM_MESSAGE", content=first)
        session.write(type="PLANNER_RESPONSE", source="MODEL", content=reply)
        session.mark.unlink()
        session.clock.advance_to(deadline)
        return (await next_event).prompt_replies

    async with aclosing(sensor.events()) as events:
        assert await end_turn(f"[meridian:{entry.id}] ping", "ok\nstop-waiting") == (
            "ok\nstop-waiting",
        )
        assert await end_turn("task exited", "later") == ()


@pytest.mark.asyncio
async def test_mcp_reattach_preserves_pending_prompt_and_reopen_drops_it(
    session: Session,
) -> None:
    """Reattaching in the same proc_dir honours stop-waiting; reopening drops stale prompts."""

    from meridian.lib.idle.service import IdleService

    # Turn 1 opens stretch 2 and persists SensorState(armed=True).
    await session.play_turn(reattach=False, typed=True)
    saved = read_sensor_state(session.proc, CONVERSATION)
    assert saved is not None and saved.armed

    # Simulate warn acted and ping 1 claimed & queued by this process.
    service = IdleService(
        env=MappingProxyType(
            {"MERIDIAN_HOME": str(session.root), "MERIDIAN_PROJECT_DIR": str(session.root)}
        ),
        interactive=True,
        now_ms=lambda: int(session.clock.time() * 1000),
    )
    open_state = session.state()
    assert open_state is not None
    # Force warn_at to now so fire("warn") acts.
    service.store.mutate(
        "agy",
        CONVERSATION,
        lambda st: (
            st.model_copy(
                update={
                    "schedule": st.schedule.model_copy(
                        update={"warn_at": int(session.clock.time() * 1000)}
                    )
                }
            )
            if st is not None
            else None,
            None,
        ),
    )
    fired = service.fire(
        "warn",
        harness="agy",
        session=CONVERSATION,
        stretch=open_state.stretch,
        anchor=open_state.anchor,
    )
    assert fired.decision == "act"
    claimed = service.claim_prompt(harness="agy", session=CONVERSATION, stretch=open_state.stretch)
    assert claimed.action == "send" and claimed.nonce is not None
    turn_queue.enqueue(
        CONVERSATION,
        claimed.text or "ping",
        None,
        entry_id=claimed.nonce,
        expires_at=2**62,
        origin_process=session.proc.name,
    )

    # A different agy process (reopen) drops the foreign-process prompt on claim.
    other_proc = session.root / "proc-other"
    other_proc.mkdir()
    # Keep a copy of inbox before proving reopen drops it: test reopen on a second entry.
    turn_queue.enqueue(
        CONVERSATION,
        "stale prompt",
        None,
        entry_id="deadbeef0000",
        expires_at=2**62,
        origin_process="999-old",
    )
    claimed_entries = turn_queue.claim(CONVERSATION, str(session.transcript), proc_dir=session.proc)
    assert [e.id for e in claimed_entries] == [claimed.nonce]
    session.record_injection(
        {"offset": claimed_entries[0].offset, "kind": "prompt", "nonce": claimed.nonce}
    )

    # Prompt turn finishes while MCP server is down (busy already removed).
    session.write(type="SYSTEM_MESSAGE", content=claimed_entries[0].render())
    session.write(type="PLANNER_RESPONSE", source="MODEL", content="stop-waiting")

    # MCP server restarts in the SAME proc_dir (reattach=True) and catches the finished turn.
    async with asyncio.TaskGroup() as group:
        task = group.create_task(session.hold(reattach=True))
        deadline = await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        session.clock.advance_to(deadline)
        await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        task.cancel()

    kw = session.kw_store.read("agy", CONVERSATION)
    assert kw is not None
    assert kw.ended is True
    assert kw.pending_prompt is None


@pytest.mark.asyncio
async def test_mcp_reattach_recovers_warned_unclaimed_prompt(session: Session) -> None:
    """If MCP restarts after warn acted but before claim succeeded, reattach sends the prompt."""

    import os

    from meridian.lib.harness.agy.state import inbox_stamp_path
    from meridian.lib.idle.service import IdleService
    from meridian.lib.platform import fcntl

    await session.play_turn(reattach=False, typed=True)
    service = IdleService(
        env=MappingProxyType(
            {"MERIDIAN_HOME": str(session.root), "MERIDIAN_PROJECT_DIR": str(session.root)}
        ),
        interactive=True,
        now_ms=lambda: int(session.clock.time() * 1000),
    )
    open_state = session.state()
    assert open_state is not None
    service.store.mutate(
        "agy",
        CONVERSATION,
        lambda st: (
            st.model_copy(
                update={
                    "schedule": st.schedule.model_copy(
                        update={"warn_at": int(session.clock.time() * 1000)}
                    )
                }
            )
            if st is not None
            else None,
            None,
        ),
    )
    fired = service.fire(
        "warn",
        harness="agy",
        session=CONVERSATION,
        stretch=open_state.stretch,
        anchor=open_state.anchor,
    )
    assert fired.decision == "act"

    # Watcher is now running when MCP reattaches.
    lock = watch_lock_path(session.proc, CONVERSATION)
    lock.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(lock, os.O_RDONLY | os.O_CREAT)
    fcntl.flock(fd, fcntl.LOCK_EX)
    try:
        async with asyncio.TaskGroup() as group:
            task = group.create_task(session.hold(reattach=True))
            for _ in range(200):
                if inbox_stamp_path(CONVERSATION).exists():
                    break
                await asyncio.sleep(0.01)
            task.cancel()
    finally:
        os.close(fd)

    kw = session.kw_store.read("agy", CONVERSATION)
    assert kw is not None
    assert kw.pending_prompt is not None
    claimed = turn_queue.claim(CONVERSATION, str(session.transcript), proc_dir=session.proc)
    assert [e.id for e in claimed] == [kw.pending_prompt.nonce]


@pytest.mark.asyncio
async def test_child_result_wake_after_acted_warning_starts_new_cycle(
    session: Session, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A finished spawn's result injected by hook.py after an acted warning opens a new stretch."""

    from meridian.lib.harness.agy import hook
    from meridian.lib.harness.agy.state import child_stamp_path, request_path, write_private_json
    from meridian.lib.idle.service import IdleService

    # A lifetime with room for the default warning, which agy's own estimate leaves none for.
    monkeypatch.setenv("MERIDIAN_HARNESS_IDLE_TTL_SECONDS_AGY", "3600")
    write_private_json(
        request_path(session.proc, CONVERSATION),
        {
            "conversation_id": CONVERSATION,
            "role": "primary",
            "cwd": str(session.root),
            "initial_offset": 0,
        },
    )
    await session.play_turn(reattach=False, typed=True)
    service = IdleService(
        env=MappingProxyType(
            {"MERIDIAN_HOME": str(session.root), "MERIDIAN_PROJECT_DIR": str(session.root)}
        ),
        interactive=True,
        now_ms=lambda: int(session.clock.time() * 1000),
    )
    first = session.state()
    assert first is not None
    service.store.mutate(
        "agy",
        CONVERSATION,
        lambda st: (
            st.model_copy(
                update={
                    "schedule": st.schedule.model_copy(
                        update={"warn_at": int(session.clock.time() * 1000)}
                    )
                }
            )
            if st is not None
            else None,
            None,
        ),
    )
    assert (
        service.fire(
            "warn",
            harness="agy",
            session=CONVERSATION,
            stretch=first.stretch,
            anchor=first.anchor,
        ).decision
        == "act"
    )

    # A child finishes: hook.py injects its report and writes a wake record to the journal.
    stamp = child_stamp_path(session.proc, CONVERSATION)
    stamp.parent.mkdir(parents=True, exist_ok=True)
    stamp.touch()
    monkeypatch.setattr(hook, "process_dir", lambda _pid: session.proc)
    monkeypatch.setattr(hook, "_guidance", lambda *_a, **_kw: [])
    monkeypatch.setattr(
        "meridian.lib.harness.agy.child_results.collect_for_turn",
        lambda _p, _c: "[Meridian] Spawn p9 finished.",
    )
    raw = hook.run_hook(
        "PreInvocation",
        100,
        json.dumps({"conversationId": CONVERSATION, "transcriptPath": str(session.transcript)}),
    )
    assert raw is not None
    injected_text = json.loads(raw)["injectSteps"][0]["systemMessage"]["systemMessage"]
    session.write(
        type="SYSTEM_MESSAGE",
        source="SYSTEM_SDK",
        content="The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n"
        "<SYSTEM_MESSAGE>\nThe following system message was injected by a PreInvocation hook:\n"
        f"{injected_text}\n</SYSTEM_MESSAGE>",
    )
    session.write(type="PLANNER_RESPONSE", source="MODEL", content="Saw p9 finished.")

    async with asyncio.TaskGroup() as group:
        task = group.create_task(session.hold(reattach=True))
        deadline = await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        session.clock.advance_to(deadline)
        await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        task.cancel()

    after = session.state()
    assert after is not None
    assert after.stretch == first.stretch + 1
    assert after.anchor == 1
    assert after.done == {}
    assert after.schedule.warn_at is not None


@pytest.mark.asyncio
async def test_the_sensor_is_busy_from_the_mark_going_until_the_turn_end_is_reported(
    session: Session,
) -> None:
    sensor = session.sensor()
    session.transcript.touch()
    async with aclosing(sensor.events()) as events:
        session.mark.touch()
        assert await sensor.busy()
        first = asyncio.create_task(anext(events))
        deadline = await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        session.clock.advance_to(deadline)
        deadline = await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        assert not first.done()  # a poll while the busy mark is present cannot end the turn
        session.mark.unlink()
        assert await sensor.busy()
        session.clock.advance_to(deadline)
        await first
        assert await sensor.busy()  # the consumer has not asked the sensor to resume its yield
        async with asyncio.TaskGroup() as group:
            next_event = group.create_task(anext(events))
            deadline = await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
            assert not await sensor.busy()
            session.clock.advance_to(deadline)
            await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
            assert not next_event.done()  # an idle poll with no checkpoint emits nothing
            next_event.cancel()
