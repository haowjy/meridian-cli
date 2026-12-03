"""Keepwarm through the real sidecar and a real ``IdleService``, with a fake clock and sensor."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from pathlib import Path
from types import SimpleNamespace
from typing import TYPE_CHECKING, Literal

from meridian.lib.config.models import MeridianConfig
from meridian.lib.harness.agy.idle import AgyIdleSensor
from meridian.lib.harness.idle_types import CompactionOutcome, IdleEvent
from meridian.lib.idle import keepwarm, sidecar
from meridian.lib.idle.service import IdleService
from meridian.lib.idle.timeline import epoch_ms
from tests.support.fakes import FakeClock
from tests.unit.idle.test_service import MemoryStore, Sender

if TYPE_CHECKING:
    from pytest import MonkeyPatch

SESSION = "c1"


class KeepwarmClock(FakeClock):
    """Sleeping to a deadline moves time there at once, as the event-driven rewrite
    of these tests will replace."""

    async def sleep_until(self, deadline: float) -> None:
        if deadline > self.monotonic():
            self.advance(deadline - self.monotonic())
        await asyncio.sleep(0)

    async def sleep(self, seconds: float) -> None:
        # Only the store poll uses a relative sleep. Park it until teardown so
        # it doesn't jump past prompt deadlines while the service runs in a thread.
        await asyncio.Future[None]()


class Sensor:
    external_events = True

    def __init__(self, *, delivers: bool = True) -> None:
        self.events_in: asyncio.Queue[IdleEvent] = asyncio.Queue()
        self.sent: list[tuple[str, bool]] = []
        self.notices: list[tuple[int, str]] = []
        self.notice_offsets: list[int | None] = []
        self.errors: list[BaseException] = []
        self.delivers = delivers
        self.running = False
        self.busy_after_send = False

    def on_raw_event(self, event: object) -> None:
        _ = event

    async def busy(self) -> bool:
        return self.running

    async def end_waiting(
        self, reason: str, *, last_turn_id: str | None, notice_offset: int | None = None
    ) -> None:
        _ = last_turn_id
        self.notice_offsets.append(notice_offset)
        self.notices.append((len(self.sent), reason))

    async def send(
        self,
        kind: Literal["reminder", "ping"],
        *,
        stop_offered: bool,
        expires_at: int,
        compact_min_tokens: int,
    ) -> bool:
        self.sent.append((kind, stop_offered))
        self.running = self.busy_after_send
        return self.delivers

    async def events(self) -> AsyncIterator[IdleEvent]:
        while True:
            yield await self.events_in.get()


def _turn(
    *,
    typed: str | None = None,
    replies: tuple[str, ...] = (),
    compact_offered: bool = False,
) -> IdleEvent:
    return IdleEvent(
        kind="turn_end",
        harness_session_id=SESSION,
        turn_id=typed,
        implies_return=typed is not None,
        prompt_delivered=bool(replies),
        prompt_replies=replies,
        compact_offered=compact_offered,
    )


def _run(
    sensor: Sensor,
    script: list[IdleEvent],
    *,
    keepwarm_on: bool = True,
    work_item: bool = False,
    pings: int = 3,
    warn_minutes: int = 3,
) -> Sender:
    idle_config = {
        "ttl_seconds": 600,
        "warn_minutes": warn_minutes,
        "keepwarm": keepwarm_on,
        "keepwarm_pings": pings,
    }
    config = MeridianConfig.model_validate({"harness": {"agy": {"idle": idle_config}}})
    clock = KeepwarmClock(start=1_000.0)
    sender = Sender()
    svc = IdleService(
        store=MemoryStore(),
        config=config,
        env={"MERIDIAN_SESSION_ROLE": "primary"},
        now_ms=lambda: epoch_ms(clock),
        notify_sender=sender,
    )
    svc._has_work_item = lambda: work_item  # type: ignore[method-assign]
    alive = {"yes": True}
    ctx = SimpleNamespace(
        harness_id="agy",
        harness_session_id=SESSION,
        tui_alive=lambda: alive["yes"],
        env={},
        launch=None,
    )

    async def drive() -> None:
        task = asyncio.create_task(
            sidecar.run(
                sensor,  # type: ignore[arg-type]
                ctx,  # type: ignore[arg-type]
                service=svc,
                clock=clock,
                error_reporter=SimpleNamespace(  # type: ignore[arg-type]
                    record=lambda *, phase, error: sensor.errors.append(error),
                    record_session_mismatch=lambda **_: None,
                    record_compaction=lambda _: None,
                    close=lambda: None,
                ),
            )
        )
        for event in script:
            await sensor.events_in.put(event)
            quiet = 0
            while quiet < 4:  # the sidecar works in threads: wait until nothing more is sent
                before = len(sensor.sent)
                await asyncio.sleep(0.05)
                quiet = quiet + 1 if len(sensor.sent) == before and sensor.events_in.empty() else 0
        alive["yes"] = False
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)

    asyncio.run(drive())
    return sender


def test_pings_follow_the_warning_one_per_turn_end_up_to_the_limit() -> None:
    sensor = Sensor()
    waiting = _turn(replies=("Still waiting.",))
    _run(sensor, [_turn(typed="1"), waiting, waiting, waiting, _turn()])

    assert sensor.sent == [("ping", True)] * 3
    assert sensor.notices == [(3, "Meridian has no more idle prompts for this stretch.")]

    no_reply = Sensor()
    _run(no_reply, [_turn(typed="1"), _turn(), _turn(typed="2")], pings=1)

    assert no_reply.notices == []


def test_a_ping_the_sensor_could_not_deliver_spends_no_slot() -> None:
    sensor = Sensor(delivers=False)
    _run(sensor, [_turn(typed="1"), _turn(), _turn(), _turn(), _turn()])

    assert len(sensor.sent) == 5  # the warning's and every later turn end's, none counted


def test_a_reply_ending_in_stop_waiting_ends_the_stretchs_pings() -> None:
    sensor = Sensor()
    _run(
        sensor,
        [
            _turn(typed="1"),
            _turn(replies=("Nothing to do.\n`stop-waiting`", "Watcher restarted.")),
            _turn(),
            _turn(),
        ],
    )

    assert sensor.sent == [("ping", True)]
    assert sensor.notices == [(1, "You chose stop-waiting.")]


class CompactSensor(Sensor):
    def __init__(self, outcome: CompactionOutcome | None = None) -> None:
        super().__init__()
        self.outcome = outcome if outcome is not None else CompactionOutcome()
        self.compactions = 0

    async def compact(self, *, expires_at: int | None) -> CompactionOutcome:
        self.compactions += 1
        return self.outcome


_COMPACT_REPLY = _turn(replies=("compact-now",), compact_offered=True)


def test_only_a_reminder_that_offered_compaction_can_trigger_it() -> None:
    ping = CompactSensor()
    _run(ping, [_turn(typed="1"), _turn(replies=("compact-now",)), _turn()])
    assert ping.compactions == 0
    assert ping.sent == [("ping", True)] * 3

    reminder = CompactSensor(CompactionOutcome(notice_offset=42))
    _run(reminder, [_turn(typed="1"), _COMPACT_REPLY, _turn()], work_item=True)
    assert reminder.compactions == 1
    assert reminder.sent == [("reminder", True)]
    assert reminder.notices == [(1, "Idle compaction finished.")]
    assert reminder.notice_offsets == [42]


def test_compaction_skipped_in_the_sensor_ends_waiting_with_its_reason_and_draft_note() -> None:
    sensor = CompactSensor(CompactionOutcome("the box changed", 42, "The draft was restored."))
    _run(sensor, [_turn(typed="1"), _COMPACT_REPLY, _turn()], work_item=True)

    assert sensor.notices == [
        (1, "Compaction was skipped: the box changed. The draft was restored.")
    ]
    assert sensor.notice_offsets == [42]


def test_compaction_skipped_before_touching_the_terminal_ends_waiting() -> None:
    sensor = CompactSensor()
    sensor.busy_after_send = True
    _run(sensor, [_turn(typed="1"), _COMPACT_REPLY, _turn()], work_item=True)

    assert sensor.compactions == 0
    assert sensor.notices == [(1, "Compaction was skipped: another turn is running.")]


def test_cancelling_an_active_compaction_only_notifies_if_the_user_did_not_return() -> None:
    class Interrupted(CompactSensor):
        def __init__(self, during_compaction: IdleEvent) -> None:
            super().__init__()
            self.during_compaction = during_compaction

        async def compact(self, *, expires_at: int | None) -> CompactionOutcome:
            self.compactions += 1
            await self.events_in.put(self.during_compaction)
            await asyncio.Future[None]()
            raise AssertionError("compaction not cancelled")

    wake = Interrupted(_turn())
    _run(wake, [_turn(typed="1"), _COMPACT_REPLY, _turn()], work_item=True)
    assert wake.compactions == 1
    assert wake.notices == [(1, "Compaction was skipped: another turn ended.")]

    returned = Interrupted(_turn(typed="2"))
    _run(returned, [_turn(typed="1"), _COMPACT_REPLY], work_item=True)
    assert returned.compactions == 1
    assert returned.notices == []


def test_a_turn_running_at_the_timer_skips_the_ping_without_a_slot() -> None:
    sensor = Sensor()
    sensor.busy_after_send = True  # the ping's turn is still running when the next timer fires

    _run(sensor, [_turn(typed="1"), _turn(), _turn()])

    assert sensor.sent == [("ping", True)]  # the later timers found a turn running

    again = Sensor()
    _run(again, [_turn(typed="1"), _turn(), _turn()])
    assert len(again.sent) == 3  # with no running turn each end sends the next ping


def test_reminder_takes_the_first_slot_and_keepwarm_off_sends_only_the_reminder() -> None:
    on = Sensor()
    _run(on, [_turn(typed="1"), _turn(), _turn(), _turn()], work_item=True)
    assert on.sent == [("reminder", True), ("ping", True), ("ping", True)]

    off = Sensor()
    _run(
        off,
        [_turn(typed="1"), _turn(replies=("Still waiting.",)), _turn()],
        keepwarm_on=False,
        work_item=True,
    )
    assert off.sent == [("reminder", False)]
    assert off.notices == [(1, "Meridian has no more idle prompts for this stretch.")]

    off_without_item = Sensor()
    _run(off_without_item, [_turn(typed="1"), _turn()], keepwarm_on=False)
    assert off_without_item.sent == []
    assert off_without_item.notices == [(0, "Meridian has no more idle prompts for this stretch.")]


def test_reply_choices_match_the_claude_mod() -> None:
    for choice in ("stop-waiting", "compact-now"):
        for reply in (choice, f"  {choice}\n", f'"{choice}"', f"ok\n\n`{choice}`", f"“{choice}”"):
            assert keepwarm.reply_choice(reply) == choice
        for reply in (f"{choice}.", f"I will {choice}", f'""{choice}""', "", f"{choice}\nok"):
            assert keepwarm.reply_choice(reply) is None


def test_a_send_cancelled_by_a_turn_end_stays_spent() -> None:
    class Slow(Sensor):
        async def send(
            self,
            kind: Literal["reminder", "ping"],
            *,
            stop_offered: bool,
            expires_at: int,
            compact_min_tokens: int,
        ) -> bool:
            self.sent.append((kind, stop_offered))
            if len(self.sent) == 2:  # a turn ends while this ping's inbox write is in flight
                await self.events_in.put(_turn())
                await asyncio.sleep(0.2)
            return True

    sensor = Slow()
    _run(sensor, [_turn(typed="1"), _turn(), _turn(), _turn()], pings=2)

    assert len(sensor.sent) == 2


def test_a_reminder_that_could_not_be_sent_is_the_next_prompt_before_any_ping() -> None:
    class RefusesFirst(Sensor):
        async def send(
            self,
            kind: Literal["reminder", "ping"],
            *,
            stop_offered: bool,
            expires_at: int,
            compact_min_tokens: int,
        ) -> bool:
            self.sent.append((kind, stop_offered))
            return len(self.sent) > 1

    sensor = RefusesFirst()
    _run(sensor, [_turn(typed="1")] + [_turn()] * 4, work_item=True)

    assert [kind for kind, _ in sensor.sent] == ["reminder", "reminder", "ping", "ping"]


def test_a_warn_lead_of_a_minute_or_less_sends_no_prompt_at_all() -> None:
    sensor = Sensor()
    _run(sensor, [_turn(typed="1"), _turn()], work_item=True, warn_minutes=1)

    assert sensor.sent == []
    assert sensor.notices == [
        (0, "It is too late to send an idle prompt before the cache goes cold.")
    ]


def _agy_turn(
    tmp_path: Path, monkeypatch: MonkeyPatch, steps: list[dict[str, object]], *, prompt: bool
) -> IdleEvent:
    sensor = AgyIdleSensor(tmp_path, SESSION, stored_turn_id="1", report_activity=lambda _: None)
    if prompt:
        sensor._prompts["ping"] = False
    monkeypatch.setattr(sensor, "_read_tail", lambda *_args, **_kwargs: (steps, 1))
    event = sensor._turn_end()
    assert event is not None
    return event


def test_auto_compaction_during_a_child_result_turn_leaves_idle_prompts_owed(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    child_turn = _agy_turn(
        tmp_path,
        monkeypatch,
        [{"type": "SYSTEM_MESSAGE", "content": "A child finished."}, {"type": "CHECKPOINT"}],
        prompt=False,
    )
    sensor = Sensor()
    _run(sensor, [_turn(typed="1"), child_turn, _turn(replies=("Still waiting.",)), child_turn])

    assert sensor.sent == [("ping", True)] * 3
    assert sensor.notices == []


def test_the_last_idle_prompt_ends_waiting_even_without_a_text_reply(
    tmp_path: Path, monkeypatch: MonkeyPatch
) -> None:
    ping_turn = _agy_turn(
        tmp_path,
        monkeypatch,
        [{"type": "SYSTEM_MESSAGE", "content": "[meridian:ping]"}],
        prompt=True,
    )
    sensor = Sensor()
    _run(sensor, [_turn(typed="1"), ping_turn], pings=1)

    assert sensor.notices == [(1, "Meridian has no more idle prompts for this stretch.")]


def test_a_failed_end_notice_does_not_drop_the_turns_notification_schedule() -> None:
    class CannotNotify(Sensor):
        async def end_waiting(
            self, reason: str, *, last_turn_id: str | None, notice_offset: int | None = None
        ) -> None:
            raise OSError("inbox unavailable")

    sensor = CannotNotify()
    sender = _run(sensor, [_turn(replies=("stop-waiting",))])

    assert [str(error) for error in sensor.errors] == ["inbox unavailable"]
    assert sender.notices  # the cache warning still fired
