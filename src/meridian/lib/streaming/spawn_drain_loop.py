from __future__ import annotations

import asyncio
import logging
import time
from collections.abc import Awaitable, Callable
from typing import TYPE_CHECKING, Any

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.types import SpawnId
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.streaming.completion_contracts import CompletionCleanupRequest
from meridian.lib.streaming.drain_coordinator import (
    DrainCoordinator,
    DrainExitDecision,
    DrainLoopDecision,
    DrainPlan,
    DrainTerminalDecision,
)
from meridian.lib.streaming.drain_policy import DrainAction
from meridian.lib.streaming.drain_wait import (
    DrainAuxWake,
    DrainClosedWake,
    DrainInputWaiter,
    DrainTimeoutWake,
)
from meridian.lib.streaming.spawn_session import DrainOutcome, SpawnSession

if TYPE_CHECKING:
    from meridian.lib.harness.connections.base import HarnessConnection
    from meridian.lib.harness.semantics import NormalizedHarnessEvent, TerminalEventOutcome
    from meridian.lib.observability.debug_tracer import DebugTracer

logger = logging.getLogger(__name__)

PublishTerminal = Callable[
    [SpawnId, SpawnSession, DrainOutcome, CompletionCleanupRequest | None], DrainOutcome
]
FanOutEvent = Callable[[SpawnId, "NormalizedHarnessEvent"], None]
FanOutTurnBoundary = Callable[[SpawnId, "TerminalEventOutcome"], Awaitable[None]]
RunEventHooks = Callable[[SpawnId, RawHarnessEvent], None]
UpdateReportCandidate = Callable[[SpawnId], None]


def _ignore_report_candidate(spawn_id: SpawnId) -> None:
    del spawn_id


class SpawnDrainLoop:
    """Run the per-spawn event drain and completion finalization."""

    def __init__(
        self,
        *,
        sessions: dict[SpawnId, SpawnSession],
        run_event_hooks: RunEventHooks,
        capture_report_candidate: UpdateReportCandidate | None = None,
        clear_report_candidate: UpdateReportCandidate | None = None,
        publish_terminal: PublishTerminal,
        fan_out_event: FanOutEvent,
        fan_out_turn_boundary: FanOutTurnBoundary,
    ) -> None:
        self._sessions = sessions
        self._run_event_hooks = run_event_hooks
        self._capture_report_candidate = capture_report_candidate or _ignore_report_candidate
        self._clear_report_candidate = clear_report_candidate or _ignore_report_candidate
        self._publish_terminal = publish_terminal
        self._fan_out_event = fan_out_event
        self._fan_out_turn_boundary = fan_out_turn_boundary

    async def run(
        self,
        *,
        spawn_id: SpawnId,
        receiver: HarnessConnection[Any],
        drain_plan: DrainPlan,
        tracer: DebugTracer | None,
    ) -> None:
        """Run inline hooks for each harness event and fan out to the active subscriber."""

        # Import at runtime to avoid circular import during module initialization.
        from meridian.lib.harness.semantics import normalize_event

        drain_cancelled = False
        drain_error: Exception | None = None
        recorded_terminal_outcome: TerminalEventOutcome | None = None

        coordinator = drain_plan.coordinator
        policy = drain_plan.selected_policy()
        if drain_plan.on_policy_selected is not None:
            drain_plan.on_policy_selected(policy)
        if coordinator is not None:
            await coordinator.start()

        events_iter = receiver.events().__aiter__()
        drain_waiter = DrainInputWaiter(
            events_iter,
            drain_plan.aux_wake or _NoAuxWake(),
            task_context=f"spawn {spawn_id}",
            clock=drain_plan.clock,
        )
        try:
            while True:
                if drain_waiter.events_closed and not (
                    coordinator is not None and coordinator.should_defer_close()
                ):
                    session = self._sessions.get(spawn_id)
                    close_outcome = (
                        coordinator.handle_close(
                            intentional_stop=bool(session.cancel_sent)
                            if session is not None
                            else False,
                        )
                        if coordinator is not None
                        else None
                    )
                    if close_outcome is not None:
                        recorded_terminal_outcome = close_outcome
                    break
                wake = await drain_waiter.wait(_next_timeout(coordinator))
                if isinstance(wake, DrainClosedWake):
                    if drain_plan.on_step is not None:
                        drain_plan.on_step("eof")
                    if coordinator is not None and coordinator.should_defer_close():
                        continue
                    session = self._sessions.get(spawn_id)
                    close_outcome = (
                        coordinator.handle_close(
                            intentional_stop=bool(session.cancel_sent)
                            if session is not None
                            else False,
                        )
                        if coordinator is not None
                        else None
                    )
                    if close_outcome is not None:
                        recorded_terminal_outcome = close_outcome
                    break
                if isinstance(wake, DrainAuxWake):
                    aux_wake_outcome = await _handle_aux_wake(drain_plan)
                    if drain_plan.on_step is not None:
                        drain_plan.on_step("aux")
                    if aux_wake_outcome.recorded_outcome is not None:
                        recorded_terminal_outcome = aux_wake_outcome.recorded_outcome
                        break
                    continue
                if isinstance(wake, DrainTimeoutWake):
                    timeout_outcome = await _handle_timeout(coordinator)
                    if drain_plan.on_step is not None:
                        drain_plan.on_step("timeout")
                    if timeout_outcome.recorded_outcome is not None:
                        recorded_terminal_outcome = timeout_outcome.recorded_outcome
                        break
                    continue

                event = wake.event
                disk_change_ready_after_event = wake.disk_change_ready_after_event

                normalized_event = normalize_event(
                    event,
                    primary_event_scope=receiver.primary_event_scope,
                )
                normalized_event = await _observe_event(coordinator, normalized_event)
                if normalized_event is None:
                    if drain_plan.on_step is not None:
                        drain_plan.on_step(event)
                    continue
                receiver.observe_event_semantics(normalized_event.semantics)

                if tracer is not None:
                    tracer.emit(
                        "drain",
                        "event_received",
                        direction="inbound",
                        data={"event_type": event.event_type, "harness_id": event.harness_id},
                    )
                self._run_event_hooks(spawn_id, event)

                event_outcome = normalized_event.semantics.terminal
                self._fan_out_event(spawn_id, normalized_event)
                delivered_event_decision = _note_event_delivered(coordinator, event)
                if delivered_event_decision.recorded_outcome is not None:
                    recorded_terminal_outcome = delivered_event_decision.recorded_outcome
                    break
                if disk_change_ready_after_event:
                    # Disk change arrived concurrently with this event; reevaluate now
                    # that hooks have run and observers were notified.
                    aux_wake_outcome = await _handle_aux_wake(drain_plan)
                    if drain_plan.on_step is not None:
                        drain_plan.on_step("aux")
                    if aux_wake_outcome.recorded_outcome is not None:
                        recorded_terminal_outcome = aux_wake_outcome.recorded_outcome
                        break

                if event_outcome is not None:
                    action = policy.classify(event_outcome)
                    had_candidate = bool(
                        coordinator is not None and coordinator.pending_outcome is not None
                    )
                    terminal_decision = await _handle_terminal_event(
                        coordinator,
                        event,
                        event_outcome,
                        action,
                    )
                    if coordinator is not None:
                        # After the decision: no event folds until this returns to the loop.
                        step = coordinator.report_step(
                            had_candidate=had_candidate,
                            turn_ended=action.terminate and event_outcome.status == "succeeded",
                            published=terminal_decision.recorded_outcome is not None,
                        )
                        if step == "capture":
                            self._capture_report_candidate(spawn_id)
                        elif step == "clear":
                            self._clear_report_candidate(spawn_id)
                    if terminal_decision.recorded_outcome is not None:
                        recorded_terminal_outcome = terminal_decision.recorded_outcome
                        break
                    if terminal_decision.emit_turn_boundary:
                        await self._fan_out_turn_boundary(spawn_id, event_outcome)

                after_event_outcome = await _after_event(coordinator)
                if drain_plan.on_step is not None:
                    drain_plan.on_step(event)
                if after_event_outcome.recorded_outcome is not None:
                    recorded_terminal_outcome = after_event_outcome.recorded_outcome
                    break
        except asyncio.CancelledError:
            drain_cancelled = True
            raise
        except Exception as exc:
            drain_error = exc
            raise
        finally:
            await drain_waiter.close()
            try:
                exit_decision = await _handle_stream_exit(coordinator, recorded_terminal_outcome)
            finally:
                if coordinator is not None:
                    await coordinator.stop()
            recorded_terminal_outcome = exit_decision.recorded_outcome
            session = self._sessions.get(spawn_id)
            if session is not None:
                fallback_error = exit_decision.fallback_error
                if (
                    recorded_terminal_outcome is not None
                    and recorded_terminal_outcome.status == "succeeded"
                ):
                    outcome = DrainOutcome(
                        status=SpawnStatus.SUCCEEDED,
                        exit_code=recorded_terminal_outcome.exit_code,
                        error=recorded_terminal_outcome.error,
                        duration_secs=max(
                            0.0,
                            time.monotonic() - session.started_monotonic,
                        ),
                        authoritative=(not drain_plan.raw_terminal_frames_authoritative),
                    )
                elif drain_cancelled:
                    outcome = DrainOutcome(
                        status=SpawnStatus.CANCELLED,
                        exit_code=1,
                        duration_secs=max(0.0, time.monotonic() - session.started_monotonic),
                    )
                elif drain_error is not None:
                    outcome = DrainOutcome(
                        status=SpawnStatus.FAILED,
                        exit_code=1,
                        error=str(drain_error),
                        duration_secs=max(0.0, time.monotonic() - session.started_monotonic),
                    )
                elif session.cancel_sent:
                    outcome = DrainOutcome(
                        status=SpawnStatus.CANCELLED,
                        exit_code=143,
                        error="cancelled",
                        duration_secs=max(0.0, time.monotonic() - session.started_monotonic),
                    )
                elif fallback_error is not None and recorded_terminal_outcome is None:
                    outcome = DrainOutcome(
                        status=SpawnStatus.FAILED,
                        exit_code=1,
                        error=fallback_error,
                        duration_secs=max(0.0, time.monotonic() - session.started_monotonic),
                    )
                elif recorded_terminal_outcome is not None:
                    outcome = DrainOutcome(
                        status=recorded_terminal_outcome.status,
                        exit_code=recorded_terminal_outcome.exit_code,
                        error=recorded_terminal_outcome.error,
                        duration_secs=max(0.0, time.monotonic() - session.started_monotonic),
                        authoritative=(not drain_plan.raw_terminal_frames_authoritative),
                    )
                else:
                    outcome = DrainOutcome(
                        status=SpawnStatus.FAILED,
                        exit_code=1,
                        error="connection_closed_without_terminal_event",
                        duration_secs=max(0.0, time.monotonic() - session.started_monotonic),
                    )
                self._publish_terminal(
                    spawn_id,
                    session,
                    outcome,
                    exit_decision.post_publication_cleanup,
                )


def resolve_terminal_outcome(
    drain_outcome: DrainOutcome,
    authoritative_stop_outcome: DrainOutcome | None,
) -> DrainOutcome:
    """Resolve competing terminal sources in their explicit priority order."""

    if drain_outcome.status == "succeeded":
        return drain_outcome
    if authoritative_stop_outcome is not None:
        return authoritative_stop_outcome
    return drain_outcome


class _NoAuxWake:
    """Waiter adapter for the plain single-turn baseline."""

    def wants_aux_wake(self) -> bool:
        return False

    async def wait_for_aux_wake(self) -> None:
        return


def _next_timeout(coordinator: DrainCoordinator | None) -> float | None:
    if coordinator is None:
        return None
    return coordinator.next_timeout()


async def _observe_event(
    coordinator: DrainCoordinator | None,
    event: NormalizedHarnessEvent,
) -> NormalizedHarnessEvent | None:
    if coordinator is None:
        return event
    return await coordinator.observe_event(event)


def _note_event_delivered(
    coordinator: DrainCoordinator | None,
    event: RawHarnessEvent,
) -> DrainLoopDecision:
    if coordinator is None:
        return DrainLoopDecision()
    return coordinator.note_event_delivered(event)


async def _handle_terminal_event(
    coordinator: DrainCoordinator | None,
    event: RawHarnessEvent,
    outcome: TerminalEventOutcome,
    action: DrainAction,
) -> DrainTerminalDecision:
    if coordinator is None:
        return DrainTerminalDecision(
            recorded_outcome=outcome if action.terminate else None,
            emit_turn_boundary=action.emit_turn_boundary,
        )
    return await coordinator.handle_terminal_event(event, outcome, action)


async def _handle_aux_wake(drain_plan: DrainPlan) -> DrainLoopDecision:
    if drain_plan.handle_aux_wake is None:
        return DrainLoopDecision()
    return await drain_plan.handle_aux_wake()


async def _handle_timeout(coordinator: DrainCoordinator | None) -> DrainLoopDecision:
    if coordinator is None:
        return DrainLoopDecision()
    return await coordinator.handle_timeout()


async def _after_event(coordinator: DrainCoordinator | None) -> DrainLoopDecision:
    if coordinator is None:
        return DrainLoopDecision()
    return await coordinator.after_event()


async def _handle_stream_exit(
    coordinator: DrainCoordinator | None,
    recorded_outcome: TerminalEventOutcome | None,
) -> DrainExitDecision:
    if coordinator is None:
        return DrainExitDecision(recorded_outcome=recorded_outcome)
    return await coordinator.handle_stream_exit(recorded_outcome)
