from __future__ import annotations

import asyncio
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass
from typing import Literal

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.harness.idle_types import (
    DetectIdleTtl,
    FormatIdlePrompt,
    IdleEvent,
    IdleSensor,
    PromptSink,
    SidecarContext,
)
from meridian.lib.idle.keepwarm import EndPromptsResult
from meridian.lib.idle.service import ArmResult, IdleService
from meridian.lib.idle.sidecar_keepwarm import Keepwarm
from meridian.lib.idle.timeline import epoch_ms, sleep_until_epoch_ms
from meridian.lib.observability.debug_tracer import DebugTracer
from meridian.lib.state.idle_store import IdleState, Stage

type StepHandled = Callable[[Literal["event", "stage", "ping", "compaction"]], None]


def _ignore_step(step: str) -> None:
    pass


class SensorErrorReporter:
    """Task-scoped, repeat-limited sensor diagnostics."""

    def __init__(self, ctx: SidecarContext) -> None:
        self._tracer = DebugTracer(
            spawn_id=str(ctx.launch.spawn_id),
            debug_path=ctx.launch.debug,
            report_failures=False,
        )
        self._counts: dict[tuple[str, str, str], int] = {}
        self._closed = False

    def record(self, *, phase: str, error: BaseException) -> None:
        """Emit the first matching failure and count later repeats."""

        if self._closed:
            return
        key = (phase, type(error).__name__, str(error))
        count = self._counts.get(key, 0) + 1
        self._counts[key] = count
        if count > 1:
            return
        with suppress(BaseException):
            self._tracer.emit(
                "idle",
                "idle.sensor_error",
                data={
                    "phase": phase,
                    "error_type": key[1],
                    "error": key[2],
                },
            )

    def record_compaction(self, message: str) -> None:
        if self._closed:
            return
        with suppress(BaseException):
            self._tracer.emit("idle", "idle.compaction", data={"message": message})

    def record_prompt_skipped(self, *, kind: str, reason: str, will_retry: bool) -> None:
        if self._closed:
            return
        with suppress(BaseException):
            self._tracer.emit(
                "idle",
                "idle.prompt_skipped",
                data={"kind": kind, "reason": reason, "will_retry": will_retry},
            )

    def record_stage_skipped(self, *, stage: Stage, reason: str) -> None:
        if self._closed:
            return
        with suppress(BaseException):
            self._tracer.emit(
                "idle",
                "idle.stage_skipped",
                data={"stage": stage, "reason": reason},
            )

    def record_session_mismatch(self, *, expected: str, received: str) -> None:

        if self._closed:
            return
        with suppress(BaseException):
            self._tracer.emit(
                "idle",
                "idle.session_mismatch",
                data={"expected": expected, "received": received},
            )

    def close(self) -> None:
        """Emit repeat summaries and close the tracer. Idempotent."""

        if self._closed:
            return
        self._closed = True
        for (phase, error_type, error), count in self._counts.items():
            if count < 2:
                continue
            with suppress(BaseException):
                self._tracer.emit(
                    "idle",
                    "idle.sensor_error_repeats",
                    data={
                        "phase": phase,
                        "error_type": error_type,
                        "error": error,
                        "repeat_count": count - 1,
                    },
                )
        with suppress(BaseException):
            self._tracer.close()


@dataclass
class _Coordinator:
    sensor: IdleSensor
    ctx: SidecarContext
    service: IdleService
    clock: Clock
    harness: str
    error_reporter: SensorErrorReporter
    step_handled: StepHandled
    schedule_task: asyncio.Task[None] | None = None
    schedule_key: tuple[int, int] | None = None
    session_mismatch_recorded: bool = False
    external_events: bool = False
    keepwarm: Keepwarm | None = None

    async def busy(self) -> bool:
        """Whether a timed prompt must wait: only a sensor with ``external_events`` can say."""

        return self.external_events and await self.sensor.busy()

    async def cancel_schedule(self) -> None:
        task = self.schedule_task
        self.schedule_task = None
        self.schedule_key = None
        if task is None:
            return
        task.cancel()
        with suppress(asyncio.CancelledError, Exception):
            await task

    async def apply_arm(self, result: ArmResult) -> None:
        if result.stretch is None or result.anchor is None:
            await self.cancel_schedule()
            return
        key = (result.stretch, result.anchor)
        if key == self.schedule_key:
            return
        await self.cancel_schedule()
        self.schedule_key = key
        self.schedule_task = asyncio.create_task(self._drive_safely(result))

    async def apply_state(self, state: IdleState | None) -> None:
        if state is None:
            await self.cancel_schedule()
            return
        await self.apply_arm(
            ArmResult(
                stretch=state.stretch,
                anchor=state.anchor,
                push_at=None if "push" in state.done else state.schedule.push_at,
                warn_at=None if "warn" in state.done else state.schedule.warn_at,
            )
        )

    async def _drive(self, arm: ArmResult) -> None:
        assert arm.stretch is not None
        assert arm.anchor is not None
        candidates: tuple[tuple[int | None, Stage], ...] = (
            (arm.push_at, "push"),
            (arm.warn_at, "warn"),
        )
        stages: list[tuple[int, Stage]] = [
            (deadline, stage) for deadline, stage in candidates if deadline is not None
        ]
        stages.sort()
        for deadline, stage in stages:
            await sleep_until_epoch_ms(self.clock, deadline)
            if not self.ctx.tui_alive():
                return
            if await self.busy():
                # That turn's end arms the stretch again, which places this stage anew.
                self.error_reporter.record_stage_skipped(stage=stage, reason="busy")
            else:
                fired = await asyncio.to_thread(
                    self.service.fire,
                    stage,
                    harness=self.harness,
                    session=self.ctx.harness_session_id,
                    stretch=arm.stretch,
                    anchor=arm.anchor,
                )
                if stage == "warn" and fired.decision == "act" and self.keepwarm is not None:
                    await self.keepwarm.on_warn(arm, fired)
            self.step_handled("stage")

    async def _drive_safely(self, arm: ArmResult) -> None:
        try:
            await self._drive(arm)
        except asyncio.CancelledError:
            raise
        except BaseException as exc:
            self.error_reporter.record(phase="timer", error=exc)

    async def handle(self, event: IdleEvent) -> None:
        if event.harness_session_id != self.ctx.harness_session_id:
            if not self.session_mismatch_recorded:
                self.session_mismatch_recorded = True
                self.error_reporter.record_session_mismatch(
                    expected=self.ctx.harness_session_id,
                    received=event.harness_session_id,
                )
            return
        result = await asyncio.to_thread(
            self.service.event,
            event,
            harness=self.harness,
        )
        if event.kind == "user_prompt":
            await self.cancel_schedule()
            if self.keepwarm is not None:
                await self.keepwarm.close(reason="the user returned")
            return
        if isinstance(result, EndPromptsResult):
            if self.keepwarm is not None:
                await self.keepwarm.on_compaction(result)
            return
        if isinstance(result, ArmResult):
            # The record first: the arm may start the stage timer that reads it.
            if self.keepwarm is not None:
                await self.keepwarm.on_turn_end(event, result)
            await self.apply_arm(result)


async def _consume_events(sensor: IdleSensor, coordinator: _Coordinator) -> None:
    try:
        async for event in sensor.events():
            if not coordinator.ctx.tui_alive():
                return
            try:
                await coordinator.handle(event)
            except asyncio.CancelledError:
                raise
            except BaseException as exc:
                coordinator.error_reporter.record(phase="event", error=exc)
            coordinator.step_handled("event")
    except asyncio.CancelledError:
        raise
    except BaseException as exc:
        coordinator.error_reporter.record(phase="events", error=exc)


async def _poll_store(coordinator: _Coordinator, poll_seconds: float) -> None:
    while coordinator.ctx.tui_alive():
        await coordinator.clock.sleep(poll_seconds)
        try:
            states = await asyncio.to_thread(
                coordinator.service.status,
                harness=coordinator.harness,
                session=coordinator.ctx.harness_session_id,
            )
            await coordinator.apply_state(states[0] if states else None)
        except asyncio.CancelledError:
            raise
        except BaseException as exc:
            coordinator.error_reporter.record(phase="store_poll", error=exc)


async def run(
    sensor: IdleSensor,
    ctx: SidecarContext,
    *,
    service: IdleService | None = None,
    clock: Clock | None = None,
    poll_seconds: float = 5.0,
    error_reporter: SensorErrorReporter | None = None,
    detect_ttl: DetectIdleTtl | None = None,
    format_idle_prompt: FormatIdlePrompt | None = None,
    step_handled: StepHandled = _ignore_step,
    reattach: bool = False,
) -> None:
    """Drive idle policy until launcher teardown; contain every sensor failure.

    Report completed steps on the event loop, after their observable effects.
    """

    resolved_clock = clock if clock is not None else RealClock()
    resolved_service = service or IdleService(
        env=ctx.env,
        now_ms=lambda: epoch_ms(resolved_clock),
        detect_ttl=detect_ttl,
        format_idle_prompt=format_idle_prompt,
    )
    resolved_error_reporter = error_reporter or SensorErrorReporter(ctx)
    coordinator = _Coordinator(
        sensor=sensor,
        ctx=ctx,
        service=resolved_service,
        clock=resolved_clock,
        harness=str(ctx.harness_id),
        error_reporter=resolved_error_reporter,
        step_handled=step_handled,
    )
    external_events = bool(getattr(sensor, "external_events", False))
    coordinator.external_events = external_events
    if isinstance(sensor, PromptSink):
        coordinator.keepwarm = Keepwarm(
            sensor,
            ctx=ctx,
            service=resolved_service,
            clock=resolved_clock,
            harness=coordinator.harness,
            busy=coordinator.busy,
            report=lambda exc: resolved_error_reporter.record(phase="keepwarm", error=exc),
            report_compaction=lambda message: resolved_error_reporter.record_compaction(message),
            report_prompt_skipped=lambda kind, reason, will_retry: (
                resolved_error_reporter.record_prompt_skipped(
                    kind=kind, reason=reason, will_retry=will_retry
                )
            ),
            step_handled=step_handled,
        )
    tasks: set[asyncio.Task[None]] = set()
    if external_events:
        reattached = False
        if reattach:
            try:
                states = await asyncio.to_thread(
                    resolved_service.status,
                    harness=str(ctx.harness_id),
                    session=ctx.harness_session_id,
                )
                if states:
                    await coordinator.apply_state(states[0])
                    if coordinator.keepwarm is not None:
                        await coordinator.keepwarm.recover()
                    reattached = True
            except asyncio.CancelledError:
                raise
            except BaseException as exc:
                resolved_error_reporter.record(phase="external_start", error=exc)
        if not reattached:
            try:
                initial = await asyncio.to_thread(
                    resolved_service.arm,
                    harness=str(ctx.harness_id),
                    session=ctx.harness_session_id,
                )
                # This first state is an identity pin, not an observed idle turn.
                # Remember its version so polling ignores it until an external
                # event advances the anchor or stretch.
                if initial.stretch is not None and initial.anchor is not None:
                    coordinator.schedule_key = (initial.stretch, initial.anchor)
            except asyncio.CancelledError:
                raise
            except BaseException as exc:
                resolved_error_reporter.record(phase="external_start", error=exc)
        tasks.add(asyncio.create_task(_poll_store(coordinator, poll_seconds)))
    tasks.add(asyncio.create_task(_consume_events(sensor, coordinator)))
    try:
        await asyncio.gather(*tasks)
    except asyncio.CancelledError:
        raise
    except BaseException as exc:
        resolved_error_reporter.record(phase="run", error=exc)
    finally:
        for task in tasks:
            task.cancel()
        for task in tasks:
            with suppress(BaseException):
                await task
        try:
            await coordinator.cancel_schedule()
            if coordinator.keepwarm is not None:
                await coordinator.keepwarm.close()
        finally:
            if error_reporter is None:
                resolved_error_reporter.close()


__all__ = ["SensorErrorReporter", "run"]
