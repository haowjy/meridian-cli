from __future__ import annotations

from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import TYPE_CHECKING, Protocol

from meridian.lib.core.domain import SpawnStatus
from meridian.lib.harness.connections.pi_rpc import is_pi_subprocess_exit_error
from meridian.lib.harness.injected_marker import marked
from meridian.lib.harness.pi_quiescence import PiQuiescenceTracker
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn_signals import consume_spawn_signal
from meridian.lib.streaming.completion_contracts import (
    COMPLETION_NUDGE_INTERVAL_SECONDS,
    AssessmentTrigger,
    CompletionDirectives,
    CompletionEvaluation,
    CompletionState,
    EvidenceActivity,
    ProfileDecision,
    ProfileExitDecision,
    WorkAssessment,
)
from meridian.lib.streaming.drain_policy import (
    DrainAction,
    DrainPolicy,
)

if TYPE_CHECKING:
    from meridian.lib.harness.connections.base import RawHarnessEvent
    from meridian.lib.harness.semantics import EventSemantics, TerminalEventOutcome
    from meridian.lib.streaming.spawn_session import DrainOutcome

PI_MICRO_DRAIN_TIMEOUT_SECONDS: float = 0.05
PI_COMPLETION_NUDGE_MESSAGE = marked(
    "If you are finished, run `meridian spawn done`; your reply to this message is the "
    "report, so make it complete."
)
PI_EVIDENCE_UNREADABLE_TIMEOUT_SECONDS: float = 300.0
PI_DONE_NUDGE_IDLE_DELAY_SECONDS: float = 5.0

EmitPiPhase = Callable[..., None]
SendPiDoneNudge = Callable[[str], Awaitable[None]]


@dataclass(frozen=True)
class PiOutstandingWork:
    """Classify Pi work that remains after the parent goes idle."""

    spawn_children: bool
    non_spawn_processes: bool
    delivery_pending: bool = False


@dataclass(frozen=True)
class ChildTimeoutTelemetry:
    active_tracked_count: int
    elapsed_seconds: float
    timeout_seconds: float


class PiCompletionEvidenceView(Protocol):
    quiescence_tracker: PiQuiescenceTracker
    session_seen: bool
    session_phase_emitted: bool

    def has_pending_children(self) -> bool: ...

    def pending_child_count(self) -> int: ...

    def classify_outstanding_work(self) -> PiOutstandingWork: ...


class PiCompletionCleanupPort(Protocol):
    cancel_descendants: Callable[[str], Awaitable[None]] | None

    def prepare_child_timeout(self, telemetry: ChildTimeoutTelemetry) -> None: ...


class PiRpcQuiescenceDrainPolicy:
    """Pi spawned-session policy: wait for quiescence before terminating."""

    def __init__(self, *, quiescence_check: Callable[[], bool]) -> None:
        self._quiescence_check = quiescence_check

    def classify(self, outcome: TerminalEventOutcome) -> DrainAction:
        if outcome.status != "succeeded":
            return DrainAction(terminate=True, emit_turn_boundary=False)
        if self._quiescence_check():
            return DrainAction(terminate=True, emit_turn_boundary=False)
        return DrainAction(terminate=False, emit_turn_boundary=True)


class PiCompletionProfile:
    """Own Pi precedence, deadlines, nudges, and lifecycle phases."""

    def __init__(
        self,
        *,
        launch: LaunchPaths,
        session_role: str,
        child_wave_timeout_seconds: float | None,
        emit_phase: EmitPiPhase,
        send_done_nudge: SendPiDoneNudge | None,
        evidence: PiCompletionEvidenceView,
        stabilization_seconds: float,
        clock: Callable[[], float],
    ) -> None:
        self.launch = launch
        self.runtime_root = launch.runtime_root
        self.spawn_id = launch.spawn_id
        self.session_role = session_role
        self.child_wave_timeout_seconds = child_wave_timeout_seconds
        self.emit_phase = emit_phase
        self.send_done_nudge_callback = send_done_nudge
        self.evidence = evidence
        self._stabilization_seconds = stabilization_seconds
        self.quiescence_tracker = evidence.quiescence_tracker
        self._clock = clock
        self.quiescence_enabled = False
        self.last_successful_terminal: TerminalEventOutcome | None = None
        self.micro_drain_event_count = 0
        self.waiting_child_count: int | None = None
        self.child_wave_deadline_monotonic: float | None = None
        self.child_wave_started_monotonic: float | None = None
        self.done_nudge_idle_delay_seconds = PI_DONE_NUDGE_IDLE_DELAY_SECONDS
        self.done_nudge_interval_seconds = COMPLETION_NUDGE_INTERVAL_SECONDS
        self.next_done_nudge_monotonic: float | None = None
        self._done_nudge_eligible_since: float | None = None
        self._done_requested = False
        self._unknown_deadline_at: float | None = None
        self._delivery_deadline_at: float | None = None
        self._cleanup: PiCompletionCleanupPort | None = None

    def allows_evaluation_without_candidate(self) -> bool:
        return True

    def observe_event(self, state: CompletionState, semantics: EventSemantics) -> bool:
        del state, semantics
        return True

    def bind_cleanup(self, cleanup: PiCompletionCleanupPort) -> None:
        self._cleanup = cleanup

    def start(self) -> None:
        self._emit("drain_started")

    def stop(self) -> None:
        self._clear_done_nudge_timer()
        self._unknown_deadline_at = None
        self._delivery_deadline_at = None

    def emit(self, phase: str, **payload: object) -> None:
        self._emit(phase, **payload)

    def set_policy(self, policy: DrainPolicy) -> None:
        self.quiescence_enabled = isinstance(policy, PiRpcQuiescenceDrainPolicy)

    def consume_directives(
        self,
        state: CompletionState,
        trigger: AssessmentTrigger,
    ) -> CompletionDirectives:
        if (
            trigger in {"timeout", "evidence_due"}
            and state.phase not in {"stabilizing", "validating"}
            and self.last_successful_terminal is not None
            and not self._done_requested
        ):
            self._done_requested = consume_spawn_signal(self.launch, "done")
        return CompletionDirectives(done=self._done_requested)

    def evaluate(self, context: CompletionEvaluation) -> ProfileDecision:
        self._update_evidence_deadlines(context)
        if self._unknown_deadline_at is not None and context.now >= self._unknown_deadline_at:
            failure = context.assessment.failure
            detail = (
                f": {failure.code}" + (f": {failure.detail}" if failure.detail else "")
                if failure is not None
                else ""
            )
            return ProfileDecision(
                action="fail",
                outcome=_terminal_outcome(
                    status=SpawnStatus.FAILED,
                    exit_code=1,
                    error=f"pi_evidence_unreadable{detail}",
                ),
            )
        if (
            self.quiescence_tracker.parent_idle
            and self._delivery_deadline_at is not None
            and context.now >= self._delivery_deadline_at
        ):
            return ProfileDecision(
                action="fail",
                outcome=_terminal_outcome(
                    status=SpawnStatus.FAILED,
                    exit_code=1,
                    error="pi_delivery_unresolved",
                ),
            )
        lifecycle_failure = context.evidence_failure
        if lifecycle_failure is not None:
            return ProfileDecision(
                action="fail",
                outcome=_terminal_outcome(
                    status=SpawnStatus.FAILED,
                    exit_code=1,
                    error=lifecycle_failure.detail or lifecycle_failure.code,
                ),
            )
        if context.terminal_action is not None:
            return self._evaluate_terminal(context)
        if context.state.phase == "stabilizing":
            return self._evaluate_stabilizing(context)
        if context.state.phase == "validating":
            return self._evaluate_validating(context)
        if context.trigger == "timeout" or (
            context.trigger == "evidence_due"
            and (context.directives.done or context.deadline_expired or context.profile_timer_due)
        ):
            return self._evaluate_timeout(context)
        candidate = context.candidate or self.last_successful_terminal
        if context.directives.done and candidate is not None:
            return self._evaluate_done(context, candidate)
        if (
            self.quiescence_enabled
            and (context.candidate is not None or self.last_successful_terminal is not None)
            and context.assessment.disposition == "ready"
        ):
            self._start_micro_drain()
            return ProfileDecision(
                action="stabilize",
                restart_stabilization=context.evidence_activity is not None,
                candidate=(self.last_successful_terminal if context.candidate is None else None),
            )
        return ProfileDecision(action="wait", reset_deadline=True)

    def deadline_for(self, decision: ProfileDecision, now: float) -> float | None:
        if not self.quiescence_enabled or decision.action not in {
            "wait",
            "stabilize",
            "abandon_candidate",
        }:
            return None
        del now
        deadlines = [
            deadline
            for deadline in (
                self._unknown_deadline_at,
                self._delivery_deadline_at if self.quiescence_tracker.parent_idle else None,
                self._active_child_wave_deadline(),
            )
            if deadline is not None
        ]
        return min(deadlines) if deadlines else None

    def stabilization_seconds(self) -> float:
        return self._stabilization_seconds

    def close_outcome(
        self, state: CompletionState, intentional_stop: bool
    ) -> TerminalEventOutcome | None:
        del intentional_stop
        return state.candidate if state.phase in {"stabilizing", "validating"} else None

    def should_defer_close(self, state: CompletionState) -> bool:
        del state
        return False

    def next_nudge_at(self, state: CompletionState, assessment: WorkAssessment) -> float | None:
        del state, assessment
        self._refresh_done_nudge_state()
        return self.next_done_nudge_monotonic

    async def send_nudge(self, state: CompletionState) -> None:
        del state
        try:
            if self.send_done_nudge_callback is not None:
                await self.send_done_nudge_callback(PI_COMPLETION_NUDGE_MESSAGE)
        except Exception:
            return

    def stream_exit_decision(
        self,
        state: CompletionState,
        recorded_outcome: TerminalEventOutcome | None,
    ) -> ProfileExitDecision:
        del state
        pending_tracked_work = self.pending_children_at_exit()
        if pending_tracked_work and (
            recorded_outcome is None
            or (
                recorded_outcome.status == "failed"
                and recorded_outcome.exit_code == 1
                and is_pi_subprocess_exit_error(recorded_outcome.error)
            )
        ):
            recorded_outcome = _terminal_outcome(
                status=SpawnStatus.FAILED,
                exit_code=1,
                error="pi_process_exited_with_tracked_children",
            )
        return ProfileExitDecision(
            recorded_outcome=recorded_outcome,
            fallback_error=self.fallback_error_without_recorded_outcome(),
            cleanup_reason=(
                "pi_process_exit_with_tracked_children" if pending_tracked_work else None
            ),
        )

    def note_persisted_activity(
        self, event: RawHarnessEvent, state: CompletionState
    ) -> EvidenceActivity | None:
        if not self.quiescence_enabled or state.phase not in {"stabilizing", "validating"}:
            return None
        self.micro_drain_event_count += 1
        self._emit(
            "quiescence_micro_drain_extended",
            event_type=event.event_type,
            micro_drain_events=self.micro_drain_event_count,
        )
        return EvidenceActivity(code="pi_micro_drain_extended")

    def observe_terminal_event(
        self,
        event: RawHarnessEvent,
        outcome: TerminalEventOutcome,
    ) -> None:
        if outcome.status != "succeeded":
            return
        self.last_successful_terminal = outcome
        if self.quiescence_tracker.parent_idle and self._done_nudge_eligible_since is None:
            self._done_nudge_eligible_since = self._clock()
        self._refresh_done_nudge_state()
        self.emit_waiting_phases_if_needed()

    def after_observed_event(self, transition: str | None) -> None:
        if transition == "turn_active":
            self._clear_child_wave_timer()
            # A delivery window belongs only to the idle period that armed it.
            # Starting new native work invalidates that window; settlement will
            # arm a fresh one if the result is still owed.
            self._delivery_deadline_at = None
            self._done_nudge_eligible_since = None
        elif transition == "idle":
            if (
                self.last_successful_terminal is not None
                and self._done_nudge_eligible_since is None
            ):
                self._done_nudge_eligible_since = self._clock()
            self._update_idle_waiting_state()
        if not self.evidence.has_pending_children():
            self._clear_child_wave_timer()
        self._refresh_done_nudge_state()
        self.emit_waiting_phases_if_needed()

    def after_disk_change(self) -> None:
        if not self.quiescence_enabled or not self.quiescence_tracker.parent_idle:
            return
        self._update_idle_waiting_state()

    def after_descendant_assessment(self, assessment: WorkAssessment) -> None:
        """Apply a committed shared assessment without requiring another event."""
        del assessment
        if self.quiescence_enabled and self.quiescence_tracker.parent_idle:
            self._update_idle_waiting_state()

    def pending_children_at_exit(self) -> bool:
        if not self.quiescence_enabled:
            return False
        work = self.evidence.classify_outstanding_work()
        return work.spawn_children or work.non_spawn_processes or work.delivery_pending

    def fallback_error_without_recorded_outcome(self) -> str | None:
        return None

    def after_finalized(
        self,
        *,
        connection_session_id: str | None,
        outcome: DrainOutcome,
    ) -> None:
        session_id = connection_session_id if self.evidence.session_seen else None
        if not self.evidence.session_phase_emitted:
            self._emit(
                "session_event_seen" if self.evidence.session_seen else "session_event_absent",
                session_id=session_id,
            )
        self._emit(
            "finalized",
            status=outcome.status,
            exit_code=outcome.exit_code,
            error=outcome.error,
        )

    def classify_outstanding_work(self) -> PiOutstandingWork:
        return self.evidence.classify_outstanding_work()

    def emit_waiting_phases_if_needed(self) -> None:
        if not self.quiescence_enabled:
            return
        waiting_for_children = self.evidence.has_pending_children()
        child_count = self.evidence.pending_child_count()
        if waiting_for_children:
            if child_count != self.waiting_child_count:
                self._emit(
                    "waiting_for_tracked_children",
                    active_tracked_count=child_count,
                    persisted_descendant_count=child_count,
                )
            self.waiting_child_count = child_count
        else:
            self.waiting_child_count = None

    def _evaluate_terminal(self, context: CompletionEvaluation) -> ProfileDecision:
        action = context.terminal_action
        outcome = context.terminal_outcome
        assert action is not None
        assert outcome is not None
        if not action.terminate:
            return ProfileDecision(action="wait", emit_turn_boundary=action.emit_turn_boundary)
        if not self.quiescence_enabled or outcome.status != "succeeded":
            self._clear_done_nudge_timer()
            return ProfileDecision(
                action="complete" if outcome.status == "succeeded" else "fail",
                outcome=outcome,
            )
        if context.assessment.disposition == "ready":
            self._start_micro_drain()
            return ProfileDecision(action="stabilize")
        private_work = self.quiescence_tracker.private_work_snapshot()
        active_tracked_count = self.evidence.pending_child_count()
        self._emit(
            "quiescence_deferred",
            active_tracked_count=active_tracked_count,
            persisted_descendant_count=active_tracked_count,
            tracked_bash_count=int(private_work.tracked_bash_bg),
            disk_notification_count=int(private_work.pending_disk_notification),
        )
        return ProfileDecision(action="wait", reset_deadline=True)

    def _evaluate_stabilizing(self, context: CompletionEvaluation) -> ProfileDecision:
        candidate = context.candidate or self.last_successful_terminal
        assert candidate is not None
        if context.evidence_activity is not None:
            if context.assessment.disposition == "ready":
                self._start_micro_drain()
                return ProfileDecision(action="stabilize", restart_stabilization=True)
            self._update_idle_waiting_state()
            return ProfileDecision(action="wait", reset_deadline=True)
        if context.trigger == "aux_wake" and not context.stabilization_elapsed:
            if context.assessment.disposition != "ready":
                self._update_idle_waiting_state()
            return ProfileDecision(action="hold_stabilization")
        if context.trigger == "timeout" or (
            context.trigger in {"aux_wake", "evidence_due"} and context.stabilization_elapsed
        ):
            if context.assessment.disposition == "ready":
                self._clear_done_nudge_timer()
                return ProfileDecision(action="complete", outcome=candidate)
            self._emit("quiescence_micro_drain_cancelled", reason="disk_state_changed")
            self._update_idle_waiting_state()
            return ProfileDecision(action="abandon_candidate", reset_deadline=True)
        return ProfileDecision(action="stabilize")

    def _evaluate_validating(self, context: CompletionEvaluation) -> ProfileDecision:
        """Hold a successful candidate while the post-window read commits."""

        candidate = context.candidate or self.last_successful_terminal
        assert candidate is not None
        if context.directives.done:
            return self._evaluate_done(context, candidate)
        if context.deadline_expired or context.profile_timer_due:
            return self._evaluate_timeout(context)
        if context.evidence_activity is not None:
            if context.assessment.disposition == "ready":
                self._start_micro_drain()
                return ProfileDecision(action="stabilize", restart_stabilization=True)
            self._update_idle_waiting_state()
            return ProfileDecision(action="wait", reset_deadline=True)
        if context.assessment.disposition == "ready":
            # CompletionCoordinator gates this decision on the validation
            # request, so a refresh wake can safely propose publication while
            # its read is still in flight.
            return ProfileDecision(action="complete", outcome=candidate)
        if context.assessment.disposition == "unknown":
            return ProfileDecision(action="wait", reset_deadline=True)
        self._emit("quiescence_micro_drain_cancelled", reason="disk_state_changed")
        self._update_idle_waiting_state()
        return ProfileDecision(action="abandon_candidate", reset_deadline=True)

    def _evaluate_timeout(self, context: CompletionEvaluation) -> ProfileDecision:
        candidate = context.candidate or self.last_successful_terminal
        if context.directives.done and candidate is not None:
            return self._evaluate_done(context, candidate)

        if self._child_wave_timed_out(context.now):
            self._prepare_child_timeout(context.now)
            return ProfileDecision(
                action="cleanup",
                outcome=_terminal_outcome(
                    status=SpawnStatus.FAILED,
                    exit_code=1,
                    error=_pi_child_wave_timeout_error(),
                ),
                cleanup_reason="pi_child_wave_timeout",
            )

        if context.profile_timer_due and self._done_nudge_due(context.now):
            self.next_done_nudge_monotonic = context.now + self.done_nudge_interval_seconds
            return ProfileDecision(action="wait", nudge=True, reset_deadline=True)
        return ProfileDecision(action="wait", reset_deadline=True)

    def after_terminal_accepted(self, outcome: TerminalEventOutcome) -> None:
        del outcome

    def _evaluate_done(
        self,
        context: CompletionEvaluation,
        candidate: TerminalEventOutcome,
    ) -> ProfileDecision:
        self._clear_done_nudge_timer()
        if (
            context.assessment.disposition == "unknown"
            or not self.quiescence_tracker.parent_idle
            or self.classify_outstanding_work().delivery_pending
        ):
            return ProfileDecision(action="wait")
        return ProfileDecision(action="complete", outcome=candidate)

    def _update_evidence_deadlines(self, context: CompletionEvaluation) -> None:
        timeout = self.child_wave_timeout_seconds
        if timeout is None or timeout <= 0:
            timeout = PI_EVIDENCE_UNREADABLE_TIMEOUT_SECONDS
        if context.assessment.disposition == "unknown":
            if self._unknown_deadline_at is None:
                self._unknown_deadline_at = context.now + timeout
        else:
            self._unknown_deadline_at = None
        delivery_pending = any(
            b.code
            in {
                "pi_result_delivery_pending",
                "pi_result_publication_pending",
                "pi_delivery_event_pending",
            }
            for b in context.assessment.blockers
        )
        if not self.quiescence_tracker.parent_idle:
            self._delivery_deadline_at = None
        elif delivery_pending and self._delivery_deadline_at is None:
            self._delivery_deadline_at = context.now + timeout
        elif not delivery_pending:
            self._delivery_deadline_at = None

    def _start_micro_drain(self) -> None:
        self.micro_drain_event_count = 0
        self._clear_done_nudge_timer()
        self._emit("quiescence_micro_drain_started")

    def _update_idle_waiting_state(self) -> None:
        if (
            self.child_wave_timeout_seconds is not None
            and self.child_wave_timeout_seconds > 0
            and self.evidence.has_pending_children()
            and self.child_wave_deadline_monotonic is None
        ):
            wave_start = self._clock()
            self.child_wave_started_monotonic = wave_start
            self.child_wave_deadline_monotonic = wave_start + self.child_wave_timeout_seconds
        if not self.evidence.has_pending_children():
            self._clear_child_wave_timer()
        self._refresh_done_nudge_state()
        self.emit_waiting_phases_if_needed()

    def _refresh_done_nudge_state(self) -> None:
        if (
            not self.quiescence_enabled
            or self._done_requested
            or self.last_successful_terminal is None
            or not self.quiescence_tracker.parent_idle
        ):
            self._clear_done_nudge_timer()
            return
        outstanding = self.classify_outstanding_work()
        if outstanding.spawn_children or outstanding.delivery_pending:
            self._clear_done_nudge_timer()
            if outstanding.delivery_pending:
                self._done_nudge_eligible_since = None
            return
        if not outstanding.non_spawn_processes:
            self._clear_done_nudge_timer()
            self._done_nudge_eligible_since = None
            return
        if self.next_done_nudge_monotonic is None:
            eligible_since = self._done_nudge_eligible_since
            if eligible_since is None:
                eligible_since = self._clock()
                self._done_nudge_eligible_since = eligible_since
            self.next_done_nudge_monotonic = eligible_since + max(
                0.0, self.done_nudge_idle_delay_seconds
            )

    def _done_nudge_due(self, now: float) -> bool:
        return self.next_done_nudge_monotonic is not None and now >= self.next_done_nudge_monotonic

    def _prepare_child_timeout(self, now: float) -> None:
        cleanup = self._cleanup
        assert cleanup is not None
        elapsed_seconds = 0.0
        if self.child_wave_started_monotonic is not None:
            elapsed_seconds = max(0.0, now - self.child_wave_started_monotonic)
        timeout_seconds = 0.0
        if (
            self.child_wave_deadline_monotonic is not None
            and self.child_wave_started_monotonic is not None
        ):
            timeout_seconds = max(
                0.0,
                self.child_wave_deadline_monotonic - self.child_wave_started_monotonic,
            )
        cleanup.prepare_child_timeout(
            ChildTimeoutTelemetry(
                active_tracked_count=self.evidence.pending_child_count(),
                elapsed_seconds=elapsed_seconds,
                timeout_seconds=timeout_seconds,
            )
        )
        self._clear_child_wave_timer()

    def _active_child_wave_deadline(self) -> float | None:
        if (
            self.child_wave_deadline_monotonic is None
            or not self.quiescence_tracker.parent_idle
            or not self.evidence.has_pending_children()
        ):
            return None
        return self.child_wave_deadline_monotonic

    def _child_wave_timed_out(self, now: float) -> bool:
        deadline = self._active_child_wave_deadline()
        return deadline is not None and now >= deadline

    def _clear_child_wave_timer(self) -> None:
        self.child_wave_deadline_monotonic = None
        self.child_wave_started_monotonic = None

    def _clear_done_nudge_timer(self) -> None:
        self.next_done_nudge_monotonic = None

    def _emit(self, phase: str, **payload: object) -> None:
        self.emit_phase(phase=phase, session_role=self.session_role or None, **payload)


def _pi_child_wave_timeout_error() -> str:
    return "pi_child_wave_timeout"


def _terminal_outcome(
    *,
    status: SpawnStatus,
    exit_code: int,
    error: str | None,
) -> TerminalEventOutcome:
    from meridian.lib.harness.semantics import TerminalEventOutcome

    return TerminalEventOutcome(status=status, exit_code=exit_code, error=error)


__all__ = [
    "ChildTimeoutTelemetry",
    "PiCompletionProfile",
    "PiOutstandingWork",
    "PiRpcQuiescenceDrainPolicy",
]
