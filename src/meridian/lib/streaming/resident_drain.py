from __future__ import annotations

from dataclasses import replace
from datetime import UTC, datetime
from typing import TYPE_CHECKING

import structlog

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.core.delivery import Deliver, DeliveryRefused, TransportDead
from meridian.lib.core.types import SpawnId
from meridian.lib.harness.semantics import EventSemantics, TerminalEventOutcome
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn_signals import (
    HoldStatus,
    RearmRequest,
    SpawnSignalKind,
    consume_resident_signals,
    record_rearm,
    write_hold_status,
)
from meridian.lib.streaming.completion_contracts import (
    AssessmentTrigger,
    CleanupReport,
    CompletionDirectives,
    CompletionEvaluation,
    CompletionState,
    EvidenceEventDecision,
    EvidenceFailure,
    FinishedChild,
    NativeTaskSource,
    ProfileDecision,
    ProfileExitDecision,
    WorkAssessment,
)
from meridian.lib.streaming.completion_coordinator import CompletionCoordinator
from meridian.lib.streaming.descendant_evidence import (
    DescendantRefreshOwner,
    ReconciledDescendantEvidence,
)
from meridian.lib.streaming.hold_state import (
    BACKEND_DEAD_OUTCOME,
    NATIVE_WAKE_SETTLE_SECONDS,
    HoldFacts,
    HoldState,
    Reply,
    SendResult,
    TurnEnd,
    after_event,
    after_send,
    after_signals,
    blocker_labels,
    decide,
    defers_close,
    message_ended,
    message_started,
    next_deadline,
    next_wake,
    nudge_text,
    outcome_at_close,
)
from meridian.lib.streaming.rearm_window import RearmWindow

if TYPE_CHECKING:
    from collections.abc import Awaitable, Callable

    from meridian.lib.harness.attempt_facts import ReportStep
    from meridian.lib.harness.connections.base import RawHarnessEvent
    from meridian.lib.harness.connections.resident_backend import ResidentBackendControl

logger = structlog.get_logger()


class HoldEvidence:
    """Merge persisted-descendant evidence with an optional native task source.

    Unreadable descendants dominate and carry their failure; otherwise the hold
    is blocked while either source has blockers. Native facts update with the
    stream, so success validation waits only on a fresh descendant read.
    Descendant refresh starts only after the first completion candidate.
    """

    def __init__(
        self,
        *,
        descendants: DescendantRefreshOwner,
        native: NativeTaskSource | None,
    ) -> None:
        self._descendants = descendants
        self._native = native

    async def start(self) -> None:
        return None

    async def stop(self) -> None:
        await self._descendants.stop()

    async def observe_event(
        self, event: RawHarnessEvent, transition: str | None
    ) -> EvidenceEventDecision:
        del transition
        if self._native is not None:
            self._native.observe_event(event)
        return EvidenceEventDecision()

    def note_event_delivered(
        self, event: RawHarnessEvent, state: CompletionState
    ) -> EvidenceEventDecision:
        del event, state
        return EvidenceEventDecision()

    async def assess(self, trigger: AssessmentTrigger, state: CompletionState) -> WorkAssessment:
        del trigger, state
        native_blockers = () if self._native is None else self._native.blockers
        generation = 0 if self._native is None else self._native.generation
        self._descendants.ensure_due()
        descendants = self._descendants.assessment
        generation += descendants.generation
        if descendants.disposition == "unknown":
            # A rearm read now leases what it sees, so the stream's facts stay visible.
            return replace(descendants, blockers=native_blockers, generation=generation)
        descendant_blockers = descendants.blockers
        blockers = descendant_blockers + native_blockers
        return WorkAssessment(
            disposition="blocked" if blockers else "ready",
            blockers=blockers,
            generation=generation,
        )

    def unread(self) -> tuple[FinishedChild, ...]:
        return self._descendants.unread

    def native_cleared(self) -> bool:
        return self._native is not None and self._native.cleared_in_turn

    def next_due_at(self) -> float | None:
        return self._descendants.next_due_at

    async def handle_due(self) -> EvidenceEventDecision:
        self._descendants.ensure_due()
        return EvidenceEventDecision()

    def wants_aux_wake(self) -> bool:
        return self._descendants.wants_wake

    async def wait_for_change(self) -> None:
        await self._descendants.wait()

    def request_validation(self) -> int:
        return self._descendants.request()

    def validation_complete(self, request: int) -> bool:
        return self._descendants.validated(request)


# How long a sent ask waits for a turn to start before a ready tree publishes. OpenCode marks
# a turn active only at its first output, so a slow model needs more than the poll interval.
ASK_GRACE_SECONDS = 30.0


_ACCEPTED_SIGNALS: frozenset[SpawnSignalKind] = frozenset({"done", "rearm"})


class _HoldProfile:
    """Gather facts for `decide`, apply its step, and own the send and the signals."""

    def __init__(
        self,
        *,
        launch: LaunchPaths,
        backend: ResidentBackendControl | None,
        backend_dead: Callable[[], bool],
        send_nudge: Deliver,
        unread: Callable[[], tuple[FinishedChild, ...]],
        native_cleared: Callable[[], bool],
        skips_ask: bool,
        deadline_seconds: float,
        grace_seconds: float,
        rearm_budget: int | None,
        clock: Callable[[], float],
    ) -> None:
        self._launch = launch
        self._runtime_root = launch.runtime_root
        self._spawn_id = launch.spawn_id
        self._window = RearmWindow(
            runtime_root=launch.runtime_root,
            spawn_id=launch.spawn_id,
            deadline_seconds=deadline_seconds,
            rearm_budget=rearm_budget,
        )
        self._backend = backend
        self._backend_dead = backend_dead
        self._send_nudge = send_nudge
        self._unread = unread
        self._native_cleared = native_cleared
        self.skips_ask = skips_ask
        self._clock = clock
        self._ask_grace_seconds = grace_seconds
        self._awaiting_done = False
        self._state = HoldState()
        self._wake: tuple[FinishedChild, ...] = ()
        self._turn_report: ReportStep = "keep"
        self._rearm_request = RearmRequest()
        self._last_work_at: str | None = None
        self._hold_status: HoldStatus | None = None

    def allows_evaluation_without_candidate(self) -> bool:
        return self._state.rearmed

    def observe_event(self, state: CompletionState, semantics: EventSemantics) -> bool:
        # Only the child's own work inside a turn renews the idle limit and answers
        # an expiry nudge. A nudge starts a turn but is not work, and output from a
        # background process after the turn ended is not the child working.
        turn_started = semantics.activity == "turn_active"
        work_in_turn = semantics.work and state.active_turn
        if turn_started:
            self.set_awaiting_done(False)
        self._state = after_event(self._state, turn_started=turn_started, work_in_turn=work_in_turn)
        if work_in_turn:
            self._last_work_at = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        return work_in_turn and state.deadline_at is not None

    def message_started(self) -> None:
        self._state = message_started(self._state, now=self._clock())

    def message_ended(self, *, delivered: bool = True) -> None:
        self._state = message_ended(self._state, now=self._clock(), delivered=delivered)

    def consume_directives(
        self,
        state: CompletionState,
        trigger: AssessmentTrigger,
    ) -> CompletionDirectives:
        del state, trigger
        signals = consume_resident_signals(self._launch)
        self._state, rearm = after_signals(
            self._state,
            done=signals.done,
            rearm=signals.rearm and self._window.can_rearm(),
        )
        self._rearm_request = signals.rearm_request or RearmRequest()
        return CompletionDirectives(rearm=rearm, rearm_long=self._rearm_request.long)

    def evaluate(self, context: CompletionEvaluation) -> ProfileDecision:
        end = None
        if context.terminal_action is not None and context.terminal_outcome is not None:
            end = TurnEnd(context.terminal_outcome, context.terminal_action)
        deadline_at = context.state.deadline_at
        if end is not None:
            # Read before `decide`: a publish resets the state, and the report follows the
            # decision. A rearm makes the turn work, whether it is read now or was mid-turn.
            only_checked = (
                self._state.reply is Reply.CHECK
                and not self._state.sending
                and not context.directives.rearm
            )
            if only_checked:
                self._turn_report = "skip_reply"
            else:
                self._turn_report = "add" if self._state.report_kept else "capture"
        step = decide(
            self._state,
            HoldFacts(
                now=context.now,
                end=end,
                active_turn=context.state.active_turn,
                # The live deadline: the coordinator's latch outlives an event-driven renewal.
                expired=deadline_at is not None and context.now >= deadline_at,
                candidate=context.candidate,
                assessment=context.assessment,
                rearm=context.directives.rearm,
                rearm_long=context.directives.rearm_long,
                dead=self._backend_dead(),
                skips_ask=self.skips_ask,
                unread=self._unread(),
                wake_coming=self._native_cleared()
                and not context.stabilization_elapsed
                and context.state.phase != "validating",
                grace_seconds=self._ask_grace_seconds,
                timeout=self._window.timeout_decision(),
            ),
        )
        self._state = step.state
        self._wake = step.wake
        if step.decision.action == "abandon_candidate":
            self._window.charge_rearm()
            record_rearm(self._launch, self._rearm_request)
        if step.decision.action in {"clear", "fail", "cleanup"}:
            self.set_awaiting_done(False)
        elif not step.leave_awaiting:
            self.set_awaiting_done(True)
        self._note_hold(context, step.decision)
        return step.decision

    def deadline_for(self, decision: ProfileDecision, now: float) -> float | None:
        return next_deadline(
            self._state, decision.action, now=now, window_ends=self._window.deadline_for(now)
        )

    def stabilization_seconds(self) -> float:
        return NATIVE_WAKE_SETTLE_SECONDS

    def close_outcome(
        self, state: CompletionState, intentional_stop: bool
    ) -> TerminalEventOutcome | None:
        return outcome_at_close(state, intentional_stop=intentional_stop, dead=self._backend_dead())

    def should_defer_close(self, state: CompletionState) -> bool:
        # Asked only once the stream has closed.
        return defers_close(self._state, state, dead=self._backend_dead())

    def next_nudge_at(self, state: CompletionState, assessment: WorkAssessment) -> float | None:
        del assessment
        return next_wake(
            self._state,
            self._ask_grace_seconds,
            active_turn=state.active_turn,
        )

    async def send_nudge(self, state: CompletionState) -> None:
        result = SendResult.SENT
        failure: Exception | None = None
        if self._backend_dead():
            result = SendResult.DEAD
            failure = RuntimeError("completion handshake backend is unavailable")
        else:
            try:
                await self._send_nudge(self._nudge_message(state))
            except DeliveryRefused as exc:
                result = SendResult.REFUSED
                failure = exc
            except TransportDead as exc:
                result = SendResult.DEAD
                failure = exc
            except Exception:
                # It may have arrived, so the ask stands and is never resent.
                logger.warning(
                    "Completion nudge outcome unknown.",
                    spawn_id=str(self._spawn_id),
                    exc_info=True,
                )
        self._state = after_send(
            self._state, result, now=self._clock(), active_turn=state.active_turn, wake=self._wake
        )
        if failure is not None:
            # The coordinator re-evaluates: a ready tree publishes, a dead one cleans up.
            raise failure

    def stream_exit_decision(
        self,
        state: CompletionState,
        recorded_outcome: TerminalEventOutcome | None,
    ) -> ProfileExitDecision:
        del state
        # The hold ends without the deadline cleanup; a dead backend's descendants go too.
        return ProfileExitDecision(
            recorded_outcome=recorded_outcome,
            cleanup_reason=(
                BACKEND_DEAD_OUTCOME.error if recorded_outcome is BACKEND_DEAD_OUTCOME else None
            ),
        )

    def clear(self) -> None:
        self.set_awaiting_done(False)
        self._state = HoldState()

    def after_terminal_accepted(self, outcome: TerminalEventOutcome) -> None:
        del outcome
        self.clear()

    @property
    def accepted_signals(self) -> frozenset[SpawnSignalKind]:
        return _ACCEPTED_SIGNALS

    @property
    def turn_report(self) -> ReportStep:
        """What the last turn's reply does to the report."""
        return self._turn_report

    def _nudge_message(self, state: CompletionState) -> str:
        assert state.assessment is not None
        return nudge_text(
            self._state,
            state.assessment.blockers,
            self._wake,
            has_candidate=state.candidate is not None,
            skips_ask=self.skips_ask,
            active_turn=state.active_turn,
        )

    def _note_hold(self, context: CompletionEvaluation, decision: ProfileDecision) -> None:
        """Keep `hold.json` true for `spawn wait`, writing only when what it says changes."""
        held = decision.action in {"wait", "stabilize", "abandon_candidate"}
        status = None
        if held and not context.state.active_turn:
            status = HoldStatus(blocker_labels(context.assessment.blockers), self._last_work_at)
        if status == self._hold_status:
            return
        self._hold_status = status
        try:
            write_hold_status(self._launch, status)
        except OSError:
            logger.warning("Could not write hold status.", spawn_id=str(self._spawn_id))

    def set_awaiting_done(self, awaiting_done: bool) -> None:
        if awaiting_done == self._awaiting_done:
            return
        if self._backend is not None:
            self._backend.set_awaiting_done(awaiting_done)
        self._awaiting_done = awaiting_done


class _ResidentCompletionCleanup:
    """Cancel resident descendants through the canonical application service."""

    def __init__(
        self,
        *,
        spawn_id: SpawnId,
        cancel_descendants: Callable[[SpawnId], Awaitable[set[str]]],
    ) -> None:
        self._spawn_id = spawn_id
        self._cancel_descendants = cancel_descendants

    async def cleanup(self, assessment: WorkAssessment, reason: str) -> CleanupReport:
        del assessment
        try:
            cancelled = await self._cancel_descendants(self._spawn_id)
        except Exception as exc:
            logger.exception(
                "Failed to terminate resident descendant spawns.",
                spawn_id=str(self._spawn_id),
            )
            return CleanupReport(
                attempted_categories=("persisted_descendants",),
                failures=(EvidenceFailure(code=reason, detail=str(exc)),),
            )
        return CleanupReport(
            attempted_categories=("persisted_descendants",),
            converged_cancel_ids=frozenset(cancelled),
        )


class ResidentDrainCoordinator(CompletionCoordinator):
    """The completion coordinator wired with the hold's evidence, profile and cleanup."""

    def __init__(
        self,
        *,
        evidence: HoldEvidence,
        profile: _HoldProfile,
        cleanup: _ResidentCompletionCleanup,
        clock: Callable[[], float],
    ) -> None:
        super().__init__(evidence=evidence, profile=profile, cleanup=cleanup, clock=clock)
        self._hold = profile

    @classmethod
    def build(
        cls,
        *,
        launch: LaunchPaths,
        send_nudge: Deliver,
        backend: ResidentBackendControl | None,
        backend_dead: Callable[[], bool],
        native: NativeTaskSource | None,
        deadline_seconds: float,
        poll_seconds: float | None,
        rearm_budget: int | None,
        cancel_descendants: Callable[[SpawnId], Awaitable[set[str]]],
        clock: Clock | None = None,
    ) -> ResidentDrainCoordinator:
        if deadline_seconds <= 0:
            raise ValueError("resident completion deadline must be positive")
        runtime_root = launch.runtime_root
        spawn_id = launch.spawn_id
        resolved_poll = poll_seconds if poll_seconds and poll_seconds > 0 else 5.0
        monotonic = (clock or RealClock()).monotonic
        if native is None and backend is None:
            raise ValueError("a hold needs a native task source or resident backend control")
        evidence = HoldEvidence(
            descendants=DescendantRefreshOwner(
                ReconciledDescendantEvidence(
                    runtime_root=runtime_root,
                    root_spawn_id=spawn_id,
                    reads_unread=True,
                ),
                poll_seconds=resolved_poll,
                clock=monotonic,
            ),
            native=native,
        )
        profile = _HoldProfile(
            launch=launch,
            backend=backend,
            backend_dead=backend_dead,
            send_nudge=send_nudge,
            unread=evidence.unread,
            native_cleared=evidence.native_cleared,
            skips_ask=native is not None,
            deadline_seconds=deadline_seconds,
            grace_seconds=ASK_GRACE_SECONDS,
            rearm_budget=rearm_budget,
            clock=monotonic,
        )
        return cls(
            evidence=evidence,
            profile=profile,
            cleanup=_ResidentCompletionCleanup(
                spawn_id=spawn_id,
                cancel_descendants=cancel_descendants,
            ),
            clock=monotonic,
        )

    @property
    def accepted_signals(self) -> frozenset[SpawnSignalKind]:
        return self._hold.accepted_signals

    def report_step(self, *, had_candidate: bool, turn_ended: bool, published: bool) -> ReportStep:
        # A candidate may go at a rearm, but its report stays until a later turn replaces it.
        # The answer to Meridian's own check is not reported; what follows a check adds to it.
        del had_candidate, published
        return self._hold.turn_report if turn_ended else "keep"

    def message_started(self) -> bool:
        accepted = super().message_started()
        if accepted:
            self._hold.message_started()
        return accepted

    def message_ended(self, *, delivered: bool = True) -> None:
        self._hold.message_ended(delivered=delivered)

    async def stop(self) -> None:
        self._hold.clear()
        await super().stop()


__all__ = ["ResidentDrainCoordinator"]
