from __future__ import annotations

from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Literal, Protocol

from meridian.lib.harness.semantics import TerminalEventOutcome

if TYPE_CHECKING:
    from pathlib import Path

    from meridian.lib.harness.connections.base import RawHarnessEvent
    from meridian.lib.harness.semantics import EventSemantics
    from meridian.lib.streaming.drain_policy import DrainAction

# Minimum gap between completion nudges that a rearm loop may cause.
COMPLETION_NUDGE_INTERVAL_SECONDS = 270.0

CompletionPhase = Literal[
    "running",
    "assessing",
    "waiting",
    "stabilizing",
    "validating",
    "finalized",
]
AssessmentTrigger = Literal[
    "terminal_candidate",
    "event",
    "timeout",
    "aux_wake",
    "evidence_due",
]
# The cleanup reason when the child closes itself (`meridian spawn done`, or a
# reply to the expiry ask): whatever it still runs goes with it.
CLOSED_BY_CHILD = "closed_by_child"

ProfileAction = Literal[
    "clear",
    "complete",
    "wait",
    "stabilize",
    "hold_stabilization",
    "abandon_candidate",
    "cleanup",
    "fail",
]


@dataclass(frozen=True)
class DiagnosticBlocker:
    """One opaque reason completion evidence is not ready."""

    source: Literal["persisted_descendant", "profile", "native_task"]
    code: str
    identity: str | None = None


@dataclass(frozen=True)
class EvidenceFailure:
    """Typed evidence read/observation failure for profile interpretation."""

    code: str
    detail: str | None = None


@dataclass(frozen=True)
class WorkAssessment:
    """One fresh, generation-tagged completion evidence assessment."""

    disposition: Literal["ready", "blocked", "unknown"]
    blockers: tuple[DiagnosticBlocker, ...]
    generation: int
    failure: EvidenceFailure | None = None

    def __post_init__(self) -> None:
        if self.generation < 0:
            raise ValueError("assessment generation must be non-negative")
        if self.disposition == "ready":
            valid = not self.blockers and self.failure is None
        elif self.disposition == "blocked":
            valid = bool(self.blockers) and self.failure is None
        else:
            # One source can be unreadable while another still reports what it sees.
            valid = self.failure is not None
        if not valid:
            raise ValueError(f"invalid {self.disposition!r} work assessment")


@dataclass(frozen=True)
class FinishedChild:
    """One finished background launch whose result its parent has not consumed."""

    key: str  # the launch's ledger key
    spawn_id: str
    status: str
    report: Path


@dataclass(frozen=True)
class CompletionDirectives:
    """External completion directives consumed as one fact set."""

    done: bool = False
    rearm: bool = False
    rearm_long: bool = False


@dataclass(frozen=True)
class EvidenceActivity:
    """Opaque completion-relevant activity reported by an evidence source."""

    code: str


@dataclass(frozen=True)
class EvidenceEventDecision:
    """Evidence-source response to an event or source-specific due wake."""

    duplicate_canonical_event: bool = False
    activity: EvidenceActivity | None = None
    failure: EvidenceFailure | None = None


@dataclass(frozen=True)
class CompletionState:
    """Immutable coordinator state presented to profile policy."""

    phase: CompletionPhase
    candidate: TerminalEventOutcome | None
    assessment: WorkAssessment | None
    deadline_at: float | None
    stabilization_at: float | None
    stabilization_generation: int | None
    active_turn: bool = False


@dataclass(frozen=True)
class CompletionEvaluation:
    """All coincident facts available to one profile decision."""

    state: CompletionState
    trigger: AssessmentTrigger
    now: float
    directives: CompletionDirectives
    assessment: WorkAssessment
    # The resident hold ignores this latch (it outlives an event-driven renewal) and
    # reads ``state.deadline_at``; only profiles that never renew rely on it.
    deadline_expired: bool = False
    stabilization_elapsed: bool = False
    profile_timer_due: bool = False
    candidate: TerminalEventOutcome | None = None
    terminal_outcome: TerminalEventOutcome | None = None
    terminal_action: DrainAction | None = None
    evidence_activity: EvidenceActivity | None = None
    evidence_failure: EvidenceFailure | None = None


@dataclass(frozen=True)
class ProfileDecision:
    """A profile-owned transition selected from a complete fact set."""

    action: ProfileAction
    outcome: TerminalEventOutcome | None = None
    emit_turn_boundary: bool = False
    cleanup_reason: str | None = None
    nudge: bool = False
    reset_deadline: bool = False
    restart_stabilization: bool = False
    candidate: TerminalEventOutcome | None = None

    def __post_init__(self) -> None:
        needs_outcome = self.action in {"complete", "cleanup", "fail"}
        if needs_outcome != (self.outcome is not None):
            raise ValueError(f"profile action {self.action!r} has an invalid outcome")
        if self.action == "cleanup" and not self.cleanup_reason:
            raise ValueError("cleanup decisions require a reason")
        # ``cleanup`` publishes at once; ``complete`` with a reason publishes
        # through the success validation fence first, then cleans up.
        if self.action not in {"cleanup", "complete"} and self.cleanup_reason is not None:
            raise ValueError("only cleanup and complete decisions may carry a cleanup reason")
        if self.nudge and self.action != "wait":
            raise ValueError("only wait decisions may request a nudge")
        if self.restart_stabilization and self.action != "stabilize":
            raise ValueError("only stabilize decisions may restart stabilization")
        if self.candidate is not None and self.action != "stabilize":
            raise ValueError("only stabilize decisions may adopt a candidate")


@dataclass(frozen=True)
class ProfileExitDecision:
    """Profile-owned stream-exit outcome and optional cleanup request."""

    recorded_outcome: TerminalEventOutcome | None
    fallback_error: str | None = None
    cleanup_reason: str | None = None


@dataclass(frozen=True)
class CompletionCleanupRequest:
    """One cleanup attempt latched with the assessment that selected it."""

    assessment: WorkAssessment
    reason: str


@dataclass(frozen=True)
class CleanupReport:
    """Diagnostic record of one idempotent cleanup attempt."""

    attempted_categories: tuple[str, ...] = ()
    converged_cancel_ids: frozenset[str] = field(default_factory=lambda: frozenset[str]())
    handles_attempted: tuple[str, ...] = ()
    failures: tuple[EvidenceFailure, ...] = ()


class CompletionEvidence(Protocol):
    async def start(self) -> None: ...

    async def stop(self) -> None: ...

    async def observe_event(
        self, event: RawHarnessEvent, transition: str | None
    ) -> EvidenceEventDecision: ...

    def note_event_delivered(
        self, event: RawHarnessEvent, state: CompletionState
    ) -> EvidenceEventDecision: ...

    async def assess(
        self, trigger: AssessmentTrigger, state: CompletionState
    ) -> WorkAssessment: ...

    def request_validation(self) -> int: ...

    def validation_complete(self, request: int) -> bool: ...

    def next_due_at(self) -> float | None: ...

    async def handle_due(self) -> EvidenceEventDecision: ...

    def wants_aux_wake(self) -> bool: ...

    async def wait_for_change(self) -> None: ...


class NativeTaskSource(Protocol):
    """Harness-native background-task facts read from the connection's own events."""

    def observe_event(self, event: RawHarnessEvent) -> None: ...

    @property
    def blockers(self) -> tuple[DiagnosticBlocker, ...]: ...

    @property
    def cleared_in_turn(self) -> bool:
        """The last turn end released a hold, so the harness may start a turn on its own."""
        ...

    @property
    def generation(self) -> int:
        """Monotonic count of observed snapshot changes."""
        ...


class CompletionProfile(Protocol):
    def allows_evaluation_without_candidate(self) -> bool:
        """Whether a wait may evaluate with no candidate. It can change between calls."""
        ...

    def observe_event(self, state: CompletionState, semantics: EventSemantics) -> bool:
        """Take one harness event; return whether it renews the deadline."""
        ...

    def consume_directives(
        self,
        state: CompletionState,
        trigger: AssessmentTrigger,
    ) -> CompletionDirectives: ...

    def evaluate(self, context: CompletionEvaluation) -> ProfileDecision: ...

    def deadline_for(self, decision: ProfileDecision, now: float) -> float | None: ...

    def stabilization_seconds(self) -> float: ...

    def close_outcome(
        self, state: CompletionState, intentional_stop: bool
    ) -> TerminalEventOutcome | None: ...

    def should_defer_close(self, state: CompletionState) -> bool: ...

    def next_nudge_at(self, state: CompletionState, assessment: WorkAssessment) -> float | None: ...

    async def send_nudge(self, state: CompletionState) -> None: ...

    def after_terminal_accepted(self, outcome: TerminalEventOutcome) -> None: ...

    def stream_exit_decision(
        self,
        state: CompletionState,
        recorded_outcome: TerminalEventOutcome | None,
    ) -> ProfileExitDecision: ...


class CompletionCleanup(Protocol):
    async def cleanup(self, assessment: WorkAssessment, reason: str) -> CleanupReport: ...


__all__ = [
    "CLOSED_BY_CHILD",
    "COMPLETION_NUDGE_INTERVAL_SECONDS",
    "AssessmentTrigger",
    "CleanupReport",
    "CompletionCleanup",
    "CompletionCleanupRequest",
    "CompletionDirectives",
    "CompletionEvaluation",
    "CompletionEvidence",
    "CompletionPhase",
    "CompletionProfile",
    "CompletionState",
    "DiagnosticBlocker",
    "EvidenceActivity",
    "EvidenceEventDecision",
    "EvidenceFailure",
    "FinishedChild",
    "NativeTaskSource",
    "ProfileAction",
    "ProfileDecision",
    "ProfileExitDecision",
    "WorkAssessment",
]
