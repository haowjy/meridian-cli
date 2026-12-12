"""Keepwarm through the real sidecar and a real ``IdleService``, with a fake clock and sensor."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from contextlib import suppress
from pathlib import Path
from types import SimpleNamespace
from typing import TYPE_CHECKING, Literal, TypedDict

import pytest

from meridian.lib.config.models import MeridianConfig
from meridian.lib.harness.agy.idle import AgyIdleSensor
from meridian.lib.harness.idle_types import CompactionOutcome, IdleEvent, SendOutcome
from meridian.lib.idle import keepwarm, sidecar
from tests.support.idle import IdleClock, Sender, service

if TYPE_CHECKING:
    from pytest import MonkeyPatch

SESSION = "c1"


class Sensor:
    external_events = True

    def __init__(self, outcome: CompactionOutcome | None = None) -> None:
        self.outcome = outcome if outcome is not None else CompactionOutcome()
        self.compactions = 0
        self.events_in: asyncio.Queue[IdleEvent] = asyncio.Queue()
        self.sent: list[tuple[str, bool]] = []
        self.notices: list[tuple[int, str]] = []
        self.notice_offsets: list[int | None] = []
        self.errors: list[BaseException] = []
        self.compaction_notes: list[str] = []
        self.prompt_skips: list[tuple[str, str, bool]] = []
        self.stage_skips: list[tuple[str, str]] = []
        self.running = False
        self.busy_after_send = False
        self.refuse_first = False
        self.refuse_all = False
        self.refuse_reason = "no watcher is running"
        self.refuse_retryable = True
        self.compact_skip_reason: str | None = None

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
    ) -> SendOutcome:
        self.sent.append((kind, stop_offered))
        self.running = self.busy_after_send
        refused = self.refuse_all or (self.refuse_first and len(self.sent) == 1)
        return SendOutcome(
            sent=not refused,
            refused_reason=self.refuse_reason if refused else None,
            retryable=self.refuse_retryable,
            compact_skip_reason=self.compact_skip_reason if kind == "reminder" else None,
        )

    async def compact(self, *, expires_at: int | None) -> CompactionOutcome:
        self.compactions += 1
        return self.outcome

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


# One script step either delivers sensor input or advances elapsed time. Each
# finishes at a named sidecar acknowledgement, not at a period of silence.
type Tick = tuple[float, Literal["stage", "ping", "compaction", "event"]]
type Step = IdleEvent | Tick
WARN: Tick = (420, "stage")
PING: Tick = (420, "ping")
COMPACT: Tick = (10, "compaction")
TURN = _turn()
TYPED = _turn(typed="1")
EXHAUSTED = "Meridian has no more idle prompts for this stretch."


def _run(
    sensor: Sensor,
    script: list[Step],
    *,
    keepwarm_on: bool = True,
    reminder: bool = False,
    pings: int = 3,
    warn_minutes: int = 3,
) -> Sender:
    idle_config = {
        "ttl_seconds": 600,
        "warn_minutes": warn_minutes,
        "keepwarm": keepwarm_on,
        "keepwarm_pings": pings,
        "state_reminder": reminder,
    }
    config = MeridianConfig.model_validate({"harness": {"agy": {"idle": idle_config}}})
    svc, clock, _, sender = service(config=config, clock=IdleClock(start=1_000))
    ctx = SimpleNamespace(
        harness_id="agy",
        harness_session_id=SESSION,
        tui_alive=lambda: True,
        env={},
        launch=None,
    )

    async def drive() -> None:
        progress: asyncio.Queue[str] = asyncio.Queue()
        task = asyncio.create_task(
            sidecar.run(
                sensor,  # type: ignore[arg-type]
                ctx,  # type: ignore[arg-type]
                service=svc,
                clock=clock,
                poll_seconds=86_400,  # Only external turn events drive this scenario.
                error_reporter=SimpleNamespace(  # type: ignore[arg-type]
                    record=lambda *, phase, error: sensor.errors.append(error),
                    record_session_mismatch=lambda **_: None,
                    record_compaction=lambda msg: sensor.compaction_notes.append(msg),
                    record_prompt_skipped=lambda *, kind, reason, will_retry: (
                        sensor.prompt_skips.append((kind, reason, will_retry))
                    ),
                    record_stage_skipped=lambda *, stage, reason: sensor.stage_skips.append(
                        (stage, reason)
                    ),
                ),
                step_handled=progress.put_nowait,
            )
        )
        try:
            async with asyncio.timeout(15):  # hang guard
                for step in script:
                    if isinstance(step, IdleEvent):
                        sensor.events_in.put_nowait(step)
                        expected = "event"
                    else:
                        seconds, expected = step
                        clock.advance(seconds)
                    assert await progress.get() == expected
                # The last input may have scheduled another timer. Run it to
                # observe an unintended extra send before teardown cancels it.
                await asyncio.sleep(0)
                while (deadline := clock.next_deadline()) is not None and deadline < 86_400:
                    clock.advance(deadline - clock.monotonic())
                    assert await progress.get() in {"stage", "ping", "compaction"}
        finally:
            task.cancel()
            with suppress(asyncio.CancelledError):
                await task

    asyncio.run(drive())
    return sender


_COMPACT_REPLY = _turn(replies=("compact-now",), compact_offered=True)


@pytest.mark.parametrize(
    ("outcome", "busy", "notice"),
    [
        pytest.param(
            CompactionOutcome(notice_offset=42),
            False,
            "Idle compaction finished.",
            id="offered",
        ),
        pytest.param(
            CompactionOutcome("the box changed", 42, "The draft was restored."),
            False,
            "Compaction was skipped: the box changed. The draft was restored.",
            id="sensor-skips",
        ),
        pytest.param(
            CompactionOutcome(),
            True,
            "Compaction was skipped: another turn is running.",
            id="busy",
        ),
    ],
)
def test_compaction_reports_its_outcome(
    outcome: CompactionOutcome, busy: bool, notice: str
) -> None:
    sensor = Sensor(outcome)
    sensor.busy_after_send = busy
    _run(sensor, [TYPED, WARN, _COMPACT_REPLY, COMPACT, TURN], reminder=True)

    assert sensor.sent == [("reminder", True)]
    assert sensor.compactions == (0 if busy else 1)
    assert sensor.notices == [(1, notice)]
    assert sensor.notice_offsets == [outcome.notice_offset]


@pytest.mark.parametrize(
    ("during_compaction", "notices"),
    [
        pytest.param(TURN, [(1, "Compaction was skipped: another turn ended.")], id="wake"),
        pytest.param(_turn(typed="2"), [], id="return"),
    ],
)
def test_cancelled_compaction_notifies_only_if_the_user_did_not_return(
    during_compaction: IdleEvent, notices: list[tuple[int, str]]
) -> None:
    class Interrupted(Sensor):
        async def compact(self, *, expires_at: int | None) -> CompactionOutcome:
            self.compactions += 1
            self.events_in.put_nowait(during_compaction)
            await asyncio.Future[None]()
            raise AssertionError("compaction not cancelled")

    sensor = Interrupted()
    _run(sensor, [TYPED, WARN, _COMPACT_REPLY, (10, "event")], reminder=True)
    assert sensor.compactions == 1
    assert sensor.notices == notices


class PromptOptions(TypedDict, total=False):
    reminder: bool
    keepwarm_on: bool
    warn_minutes: int
    busy: bool
    refuse_first: bool


_PING = ("ping", True)
_REMINDER = ("reminder", True)
_STOP_REPLY = _turn(replies=("Nothing to do.\n`stop-waiting`", "Watcher restarted."))
_WAIT_REPLY = _turn(replies=("Still waiting.",))


@pytest.mark.parametrize(
    ("script", "sent", "notice", "options"),
    [
        pytest.param(
            [TYPED, WARN, _STOP_REPLY, TURN, TURN],
            [_PING],
            "You chose stop-waiting.",
            {},
            id="stop-waiting",
        ),
        pytest.param(
            [TYPED, WARN, _turn(replies=("compact-now",)), PING, TURN, PING],
            [_PING, _PING, _PING],
            None,
            {},
            id="ping-cannot-offer-compaction",
        ),
        pytest.param(
            [TYPED, WARN, TURN, PING, TURN, PING, TURN],
            [_REMINDER, _PING, _PING],
            None,
            {"reminder": True},
            id="reminder-first-slot",
        ),
        pytest.param(
            [TYPED, WARN, _WAIT_REPLY, TURN],
            [("reminder", False)],
            EXHAUSTED,
            {"reminder": True, "keepwarm_on": False},
            id="reminder-only",
        ),
        pytest.param(
            [TYPED, WARN, TURN],
            [],
            EXHAUSTED,
            {"keepwarm_on": False},
            id="no-idle-prompts",
        ),
        pytest.param(
            [TYPED, WARN, TURN, PING, TURN, PING, TURN, PING, TURN],
            [_REMINDER, _REMINDER, _PING, _PING],
            None,
            {"reminder": True, "refuse_first": True},
            id="refused-reminder-owed",
        ),
        pytest.param(
            [TYPED, WARN, TURN, PING, TURN, PING],
            [_PING],
            None,
            {"busy": True},
            id="busy-at-timer",
        ),
        pytest.param(
            [TYPED, (540, "stage"), TURN],
            [],
            "It is too late to send an idle prompt before the cache goes cold.",
            {"reminder": True, "warn_minutes": 1},
            id="too-late",
        ),
    ],
)
def test_idle_prompt_order_and_budget(
    script: list[Step], sent: list[tuple[str, bool]], notice: str | None, options: PromptOptions
) -> None:
    sensor = Sensor()
    sensor.busy_after_send = options.get("busy", False)
    sensor.refuse_first = options.get("refuse_first", False)
    _run(
        sensor,
        script,
        reminder=options.get("reminder", False),
        keepwarm_on=options.get("keepwarm_on", True),
        warn_minutes=options.get("warn_minutes", 3),
    )

    assert sensor.sent == sent
    assert sensor.compactions == 0
    assert sensor.notices == ([(len(sent), notice)] if notice else [])


@pytest.mark.parametrize(
    ("reply", "expected"),
    [
        ("stop-waiting", "stop-waiting"),
        ("compact-now", "compact-now"),
        ("  stop-waiting\n", "stop-waiting"),
        ('"compact-now"', "compact-now"),
        ("ok\n\n`compact-now`", "compact-now"),
        ("“stop-waiting”", "stop-waiting"),
        ("stop-waiting.", None),
        ("I will compact-now", None),
        ('""stop-waiting""', None),
        ("", None),
        ("compact-now\nok", None),
    ],
)
def test_reply_choices_match_the_claude_mod(reply: str, expected: str | None) -> None:
    assert keepwarm.reply_choice(reply) == expected


def test_a_send_cancelled_by_a_turn_end_stays_spent() -> None:
    class Interrupted(Sensor):
        async def send(
            self,
            kind: Literal["reminder", "ping"],
            *,
            stop_offered: bool,
            expires_at: int,
            compact_min_tokens: int,
        ) -> SendOutcome:
            self.sent.append((kind, stop_offered))
            if len(self.sent) == 2:
                # The new turn interrupts this ping's in-flight inbox write.
                self.events_in.put_nowait(TURN)
                await asyncio.Future[None]()
            return SendOutcome(sent=True)

    sensor = Interrupted()
    _run(sensor, [TYPED, WARN, TURN, (420, "event"), TURN, TURN], pings=2)

    assert len(sensor.sent) == 2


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
    _run(
        sensor,
        [TYPED, WARN, child_turn, PING, _turn(replies=("Still waiting.",)), PING, child_turn],
    )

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
    _run(sensor, [TYPED, WARN, ping_turn], pings=1)

    assert sensor.notices == [(1, "Meridian has no more idle prompts for this stretch.")]


def test_a_failed_end_notice_does_not_drop_the_turns_notification_schedule() -> None:
    class CannotNotify(Sensor):
        async def end_waiting(
            self, reason: str, *, last_turn_id: str | None, notice_offset: int | None = None
        ) -> None:
            raise OSError("inbox unavailable")

    sensor = CannotNotify()
    sender = _run(sensor, [_turn(replies=("stop-waiting",)), WARN])

    assert [str(error) for error in sensor.errors] == ["inbox unavailable"]
    assert sender.notices  # the cache warning still fired


def test_refused_reminder_retries_within_cache_deadline_and_logs_reason() -> None:
    sensor = Sensor()
    sensor.refuse_first = True
    _run(sensor, [TYPED, WARN], keepwarm_on=False, reminder=True)

    assert sensor.sent == [("reminder", False), ("reminder", False)]
    assert sensor.prompt_skips == [("reminder", "no watcher is running", True)]


def test_permanently_unwakeable_reminder_stops_without_polling_and_logs_reason() -> None:
    sensor = Sensor()
    sensor.refuse_all = True
    _run(sensor, [TYPED, WARN], keepwarm_on=False, reminder=True)

    # Initial attempt + retries at +15s, +30s, +60s before cold_at (+120s); stops cleanly.
    assert len(sensor.sent) == 4
    assert sensor.prompt_skips == [
        ("reminder", "no watcher is running", True),
        ("reminder", "no watcher is running", False),
    ]


def test_busy_at_warn_rechecks_within_tolerance_and_records_skip_if_still_busy() -> None:
    sensor = Sensor()
    sensor.running = True
    config = MeridianConfig.model_validate(
        {
            "harness": {
                "agy": {
                    "idle": {
                        "ttl_seconds": 600,
                        "warn_minutes": 3,
                        "keepwarm": False,
                        "state_reminder": True,
                    }
                }
            }
        }
    )
    svc, clock, _, sender = service(config=config, clock=IdleClock(start=1_000))
    ctx = SimpleNamespace(
        harness_id="agy",
        harness_session_id=SESSION,
        tui_alive=lambda: True,
        env={},
        launch=None,
    )

    async def drive() -> None:
        progress: asyncio.Queue[str] = asyncio.Queue()
        task = asyncio.create_task(
            sidecar.run(
                sensor,  # type: ignore[arg-type]
                ctx,  # type: ignore[arg-type]
                service=svc,
                clock=clock,
                poll_seconds=86_400,
                error_reporter=SimpleNamespace(  # type: ignore[arg-type]
                    record=lambda *, phase, error: sensor.errors.append(error),
                    record_session_mismatch=lambda **_: None,
                    record_compaction=lambda msg: sensor.compaction_notes.append(msg),
                    record_prompt_skipped=lambda *, kind, reason, will_retry: (
                        sensor.prompt_skips.append((kind, reason, will_retry))
                    ),
                    record_stage_skipped=lambda *, stage, reason: sensor.stage_skips.append(
                        (stage, reason)
                    ),
                ),
                step_handled=progress.put_nowait,
            )
        )
        try:
            async with asyncio.timeout(5):

                async def next_recheck() -> float:
                    while (deadline := clock.next_deadline()) is None or deadline >= 86_400:
                        await asyncio.sleep(0.001)
                    return deadline

                sensor.events_in.put_nowait(TYPED)
                assert await progress.get() == "event"
                clock.advance(420)  # warn_at arrives while busy=True
                deadline = await next_recheck()
                clock.advance(deadline - clock.monotonic())  # first re-check still busy
                deadline = await next_recheck()
                assert not sender.notices
                sensor.running = False
                # second re-check sees idle -> fires warn
                clock.advance(deadline - clock.monotonic())
                assert await progress.get() == "stage"
        finally:
            task.cancel()
            with suppress(asyncio.CancelledError):
                await task

    asyncio.run(drive())
    assert sender.notices
    assert sensor.sent == [("reminder", False)]
    assert sensor.stage_skips == []

    stuck = Sensor()
    stuck.running = True
    sender_stuck = _run(stuck, [TYPED, (540, "stage")], keepwarm_on=False, reminder=True)
    assert not sender_stuck.notices
    assert stuck.stage_skips == [("warn", "busy")]


def test_compaction_not_offered_and_draft_restore_error_reach_debug_log() -> None:
    sensor = Sensor(
        CompactionOutcome(
            skip_reason="agy did not confirm compaction",
            draft_error="terminal vanished",
        )
    )
    sensor.compact_skip_reason = "context 1200 tokens below compact_min_tokens 100000"
    _run(sensor, [TYPED, WARN, _COMPACT_REPLY, COMPACT], keepwarm_on=False, reminder=True)

    assert sensor.compaction_notes == [
        "compaction not offered: context 1200 tokens below compact_min_tokens 100000",
        "compaction skipped: agy did not confirm compaction",
        "draft not restored: terminal vanished",
    ]
