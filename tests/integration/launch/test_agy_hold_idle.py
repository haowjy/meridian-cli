"""``agy``'s idle sensor through ``run_hold_idle``, a real ``IdleService`` and a real store."""

import asyncio
import json
from contextlib import aclosing
from pathlib import Path
from types import MappingProxyType

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.agy.idle import AgyIdleSensor, detect_ttl
from meridian.lib.harness.agy.state import busy_path, native_store
from meridian.lib.harness.idle_types import SidecarContext
from meridian.lib.launch.hold_idle import run_hold_idle
from meridian.lib.state.idle_store import IdleState, IdleStore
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
        self.clock = LaunchClock(start=1_800_000_000)

    def state(self) -> IdleState | None:
        return self.store.read("agy", CONVERSATION)

    def write(self, **step: object) -> None:
        step |= {"step_index": self.steps, "created_at": "2026-11-23T22:15:50Z"}
        with self.transcript.open("a") as handle:
            handle.write(json.dumps(step) + "\n")
        self.steps += 1

    def sensor(self, stored: str | None = None) -> AgyIdleSensor:
        return AgyIdleSensor(
            self.proc,
            CONVERSATION,
            stored_turn_id=stored,
            report_activity=lambda _activity: None,
            poll_seconds=SENSOR_POLL_SECONDS,
            clock=self.clock,
        )

    async def hold(self, *, readopted: bool) -> None:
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
            self.sensor, ctx, readopted=readopted, clock=self.clock, detect_ttl=detect_ttl
        )

    async def play_turn(self, *, readopted: bool, typed: bool) -> None:
        self.mark.touch()
        async with asyncio.TaskGroup() as group:
            task = group.create_task(self.hold(readopted=readopted))
            deadline = await self.clock.wait_for_timer(SENSOR_POLL_SECONDS)
            if typed:
                self.write(
                    source="USER_EXPLICIT",
                    type="USER_INPUT",
                    content="<USER_REQUEST>\nhi\n</USER_REQUEST>",
                )
            else:
                self.write(source="SYSTEM", type="SYSTEM_MESSAGE", content="task exited")
            self.mark.unlink()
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
@pytest.mark.parametrize("readopted", [False, True], ids=["new-process", "same-process"])
async def test_a_wake_does_not_count_as_a_return(session: Session, readopted: bool) -> None:
    await session.play_turn(readopted=False, typed=True)
    typed = session.state()
    assert typed is not None
    assert typed.last_turn_id == "0"

    await session.play_turn(readopted=readopted, typed=False)
    after = session.state()
    assert after is not None
    assert after.stretch == typed.stretch + (not readopted)
    assert after.anchor > typed.anchor
    if readopted:
        assert after.last_turn_id == "0"


@pytest.mark.asyncio
async def test_a_hold_stopped_before_its_first_turn_ends_closes_cleanly(session: Session) -> None:
    # No stretch is open yet: the user quit while the first turn ran.
    session.mark.touch()
    async with asyncio.TaskGroup() as group:
        task = group.create_task(session.hold(readopted=False))
        await session.clock.wait_for_timer(SENSOR_POLL_SECONDS)
        task.cancel()
    assert task.cancelled()


@pytest.mark.asyncio
async def test_the_reply_to_a_prompt_meridian_sent_is_reported_with_the_turn_end(
    session: Session,
) -> None:
    import os

    from meridian.lib.harness.agy import turn_queue
    from meridian.lib.harness.agy.state import watch_lock_path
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
    (entry,) = turn_queue.claim(CONVERSATION, None, proc_dir=session.proc)
    assert entry.id == "a1b2c3d4e5f6"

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
