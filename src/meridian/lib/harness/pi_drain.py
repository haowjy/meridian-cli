from __future__ import annotations

import asyncio
import logging
from collections.abc import Awaitable, Callable
from contextlib import suppress
from dataclasses import replace
from pathlib import Path
from typing import TYPE_CHECKING, cast

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.core.delivery import DeliveryError
from meridian.lib.core.domain import SpawnStatus
from meridian.lib.core.types import SpawnId
from meridian.lib.harness import pi_lifecycle_events as pi_lifecycle
from meridian.lib.harness.pi_completion_profile import (
    PI_MICRO_DRAIN_TIMEOUT_SECONDS as PI_MICRO_DRAIN_TIMEOUT_SECONDS,
)
from meridian.lib.harness.pi_completion_profile import (
    ChildTimeoutTelemetry,
    EmitPiPhase,
    PiCompletionProfile,
    PiOutstandingWork,
    PiRpcQuiescenceDrainPolicy,
    SendPiDoneNudge,
)
from meridian.lib.harness.pi_drain_teardown import PiDrainSessionTeardown
from meridian.lib.harness.pi_lifecycle_tracker import PiLifecycleTracker
from meridian.lib.harness.pi_quiescence import PiQuiescenceTracker
from meridian.lib.harness.pi_work_ledger import (
    PiPrivateWorkLedger,
    PiPrivateWorkSnapshot,
)
from meridian.lib.harness.semantics import TerminalEventOutcome
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn_ownership import is_owed_child
from meridian.lib.streaming.completion_contracts import (
    AssessmentTrigger,
    CleanupReport,
    CompletionCleanupRequest,
    CompletionState,
    DiagnosticBlocker,
    EvidenceEventDecision,
    EvidenceFailure,
    WorkAssessment,
)
from meridian.lib.streaming.completion_coordinator import CompletionCoordinator
from meridian.lib.streaming.descendant_evidence import (
    DescendantRefreshOwner,
    ReconciledDescendantEvidence,
)
from meridian.lib.streaming.drain_coordinator import (
    DrainExitDecision,
    DrainLoopDecision,
    DrainPlan,
    DrainTerminalDecision,
)
from meridian.lib.streaming.drain_policy import (
    DrainAction,
    DrainPolicy,
)

if TYPE_CHECKING:
    from meridian.lib.harness.attempt_facts import ReportStep
    from meridian.lib.harness.connections.base import HarnessConnection, RawHarnessEvent
    from meridian.lib.harness.semantics import NormalizedHarnessEvent
    from meridian.lib.launch.launch_types import ResolvedLaunchSpec
    from meridian.lib.streaming.drain_plan_factory import DrainPlanContext
    from meridian.lib.streaming.spawn_session import DrainOutcome

_PI_PHASE_EVENT_TYPE = pi_lifecycle.PI_PHASE_EVENT_TYPE
logger = logging.getLogger(__name__)

CancelPiDescendants = Callable[[str], Awaitable[None]]
_PI_DESCENDANT_POLL_INTERVAL_SECONDS = 0.25


class PiCompletionEvidence:
    """Combine reconciled descendants with Pi-owned completion blockers."""

    def __init__(
        self,
        *,
        runtime_root: Path,
        spawn_id: SpawnId,
        lifecycle_tracker: PiLifecycleTracker,
        quiescence_tracker: PiQuiescenceTracker,
        clock: Callable[[], float],
    ) -> None:
        self.runtime_root = runtime_root
        self.spawn_id = spawn_id
        self.lifecycle_tracker = lifecycle_tracker
        self.quiescence_tracker = quiescence_tracker
        self._clock = clock
        self._descendant_evidence = ReconciledDescendantEvidence(
            runtime_root=runtime_root,
            root_spawn_id=spawn_id,
        )
        self._profile: PiCompletionProfile | None = None
        self._generation = 0
        self._last_signature: object = None
        self._refresh = DescendantRefreshOwner(
            self._descendant_evidence,
            poll_seconds=_PI_DESCENDANT_POLL_INTERVAL_SECONDS,
            clock=clock,
            on_commit=self._after_descendant_commit,
        )
        self.session_seen = False
        self.session_phase_emitted = False

    def bind_profile(self, profile: PiCompletionProfile) -> None:
        self._profile = profile

    async def start(self) -> None:
        await self.quiescence_tracker.start()
        self._refresh.start()

    async def stop(self) -> None:
        await self.quiescence_tracker.stop()
        await self._refresh.stop()

    async def observe_event(
        self, event: RawHarnessEvent, transition: str | None
    ) -> EvidenceEventDecision:
        duplicate = self.lifecycle_tracker.observe(event)
        if duplicate:
            return EvidenceEventDecision(duplicate_canonical_event=True)
        if event.event_type == "session":
            self.session_seen = True
        if event.event_type == _PI_PHASE_EVENT_TYPE:
            phase_value = event.payload.get("phase")
            if phase_value in {"session_event_seen", "session_event_absent"}:
                self.session_phase_emitted = True
                if phase_value == "session_event_seen":
                    self.session_seen = True
        if event.event_type == "compaction_start":
            await self.quiescence_tracker.set_compacting(True)
        elif event.event_type == "compaction_end":
            await self.quiescence_tracker.set_compacting(False)
        elif transition == "turn_active":
            self.quiescence_tracker.mark_turn_active()
        elif transition == "idle":
            await self.quiescence_tracker.mark_idle()
        if event.event_type == "message_start":
            raw_message = event.payload.get("message")
            message = (
                cast("dict[str, object]", raw_message) if isinstance(raw_message, dict) else {}
            )
            if (
                message
                and message.get("role") == "custom"
                and message.get("customType") == "meridian-spawn-watch"
            ):
                raw_details = message.get("details")
                details = (
                    cast("dict[str, object]", raw_details) if isinstance(raw_details, dict) else {}
                )
                delivery_id = details.get("delivery_id")
                work_ids = details.get("work_ids")
                if isinstance(delivery_id, str) and isinstance(work_ids, list):
                    members = cast("list[object]", work_ids)
                    if all(isinstance(item, str) for item in members):
                        self.quiescence_tracker.observe_delivery_message(
                            delivery_id, cast("list[str]", members)
                        )
        profile = self._profile
        if profile is not None:
            activity = transition
            if transition is not None:
                activity = "idle" if self.quiescence_tracker.parent_idle else "turn_active"
            profile.after_observed_event(activity)
        return EvidenceEventDecision()

    def note_event_delivered(
        self, event: RawHarnessEvent, state: CompletionState
    ) -> EvidenceEventDecision:
        profile = self._profile
        activity = profile.note_persisted_activity(event, state) if profile is not None else None
        lifecycle_error = self.lifecycle_tracker.lifecycle_tracking_invalidated_error
        failure = (
            EvidenceFailure(code="pi_lifecycle_tracking_invalidated", detail=lifecycle_error)
            if lifecycle_error is not None
            else None
        )
        return EvidenceEventDecision(activity=activity, failure=failure)

    async def assess(self, trigger: AssessmentTrigger, state: CompletionState) -> WorkAssessment:
        profile = self._profile
        if trigger == "aux_wake" or (trigger == "timeout" and state.phase == "stabilizing"):
            await self.quiescence_tracker.refresh_disk_state()
        if trigger == "aux_wake" and profile is not None:
            profile.after_disk_change()
        if trigger == "timeout" and state.phase == "stabilizing":
            # A micro-drain acceptance boundary needs a read begun after the
            # timeout request; coalesce behind any initial read in flight.
            self._refresh.request()
        else:
            self._refresh.ensure_due()
        return self._assessment(self._refresh.assessment)

    def next_due_at(self) -> float | None:
        return self._refresh.next_due_at

    async def handle_due(self) -> EvidenceEventDecision:
        self._refresh.ensure_due()
        return EvidenceEventDecision()

    def wants_aux_wake(self) -> bool:
        profile = self._profile
        return bool(profile is not None and profile.quiescence_enabled) or self._refresh.wants_wake

    async def wait_for_change(self) -> None:
        disk_wait = asyncio.create_task(self.quiescence_tracker.wait_for_disk_change())
        refresh_wait = asyncio.create_task(self._refresh.wait())
        waiters = (disk_wait, refresh_wait)
        try:
            await asyncio.wait(waiters, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for waiter in waiters:
                if not waiter.done():
                    waiter.cancel()
            await asyncio.gather(*waiters, return_exceptions=True)

    def request_validation(self) -> int:
        return self._refresh.request()

    def validation_complete(self, request: int) -> bool:
        return self._refresh.validated(request)

    def _after_descendant_commit(self, assessment: WorkAssessment) -> None:
        if self._profile is not None:
            self._profile.after_descendant_assessment(assessment)

    def is_quiescent(self) -> bool:
        return self._assessment(self._assess_reconciled_descendants()).disposition == "ready"

    def has_pending_children(self) -> bool:
        descendant_assessment = self._persisted_descendant_assessment(
            self._assess_reconciled_descendants()
        )
        return descendant_assessment.disposition != "ready"

    def pending_child_count(self) -> int:
        descendant_assessment = self._persisted_descendant_assessment(
            self._assess_reconciled_descendants()
        )
        persisted_count = (
            len(descendant_assessment.blockers)
            if descendant_assessment.disposition == "blocked"
            else int(descendant_assessment.disposition == "unknown")
        )
        return persisted_count

    def classify_outstanding_work(self) -> PiOutstandingWork:
        reconciled_descendants = self._assess_reconciled_descendants()
        private_work = self._private_work_snapshot()
        if reconciled_descendants.disposition == "unknown":
            return PiOutstandingWork(
                spawn_children=True,
                non_spawn_processes=private_work.tracked_bash_bg,
                delivery_pending=private_work.pending_disk_notification,
            )

        return PiOutstandingWork(
            spawn_children=bool(reconciled_descendants.blockers),
            non_spawn_processes=private_work.tracked_bash_bg,
            delivery_pending=private_work.pending_disk_notification
            or bool(self._pending_result_blockers(private_work)),
        )

    def _assess_reconciled_descendants(self) -> WorkAssessment:
        return self._refresh.assessment

    def _assessment(self, reconciled_descendants: WorkAssessment) -> WorkAssessment:
        descendants = self._persisted_descendant_assessment(reconciled_descendants)
        private_work = self._private_work_snapshot()
        private_failure = private_work.failure
        if descendants.disposition == "unknown" or private_failure is not None:
            failure = descendants.failure or private_failure
            assert failure is not None
            signature = ("unknown", failure.code, failure.detail)
            return WorkAssessment(
                disposition="unknown",
                blockers=(),
                generation=self._next_generation(signature),
                failure=failure,
            )

        blockers = (
            descendants.blockers
            + self._pi_owned_blockers(private_work)
            + self._pending_result_blockers(private_work)
        )
        signature = tuple((item.code, item.identity) for item in blockers)
        if blockers:
            return WorkAssessment(
                disposition="blocked",
                blockers=blockers,
                generation=self._next_generation(signature),
            )
        return WorkAssessment(
            disposition="ready",
            blockers=(),
            generation=self._next_generation(signature),
        )

    def _persisted_descendant_assessment(
        self, reconciled_descendants: WorkAssessment
    ) -> WorkAssessment:
        return reconciled_descendants

    def _private_work_snapshot(self) -> PiPrivateWorkSnapshot:
        # Only a background child takes over its launcher's obligation. A
        # foreground child's launcher still owes that Bash result, so its record
        # must not look covered here.
        origins = frozenset(
            row.originating_bash_id
            for row in self._refresh.records
            if row.parent_id == str(self.spawn_id)
            and row.originating_bash_id
            and is_owed_child(row)
        )
        return self.quiescence_tracker.private_work_snapshot(correlated_bash_ids=origins)

    def _pending_result_blockers(
        self, private: PiPrivateWorkSnapshot
    ) -> tuple[DiagnosticBlocker, ...]:
        active_ids = {item.identity for item in self._refresh.assessment.blockers}
        consumed = private.consumed_work_ids
        # The drain runs only for spawned sessions, which own just their own direct children
        # (``owned_parent_ids``); a primary drain would own every generation of its chat.
        current = {row.id: row for row in self._refresh.records}
        blockers: list[DiagnosticBlocker] = []
        for key in self._refresh.owed:
            if str(key) in consumed:
                continue
            row = current.get(key.spawn_id)
            if row is None or row.launch_number != key.n:
                # A launch a continue moved past: its archive is terminal.
                code = "pi_result_delivery_pending"
            elif row.id in active_ids:
                continue
            else:
                code = (
                    "pi_result_delivery_pending"
                    if row.terminal
                    else "pi_result_publication_pending"
                )
            blockers.append(DiagnosticBlocker(source="profile", code=code, identity=str(key)))
        return tuple(blockers)

    def _pi_owned_blockers(
        self,
        private_work: PiPrivateWorkSnapshot,
    ) -> tuple[DiagnosticBlocker, ...]:
        blockers: list[DiagnosticBlocker] = []
        if not self.quiescence_tracker.parent_idle:
            blockers.append(DiagnosticBlocker(source="profile", code="pi_parent_active"))
        blockers.extend(
            DiagnosticBlocker(
                source="profile",
                code=blocker.code,
                identity=blocker.identity,
            )
            for blocker in private_work.blockers
        )
        return tuple(blockers)

    def _next_generation(self, signature: object) -> int:
        if signature != self._last_signature:
            self._generation += 1
            self._last_signature = signature
        return self._generation


class PiCompletionCleanup:
    """Cancel persisted Pi descendants through the plan's injected callback."""

    def __init__(
        self,
        *,
        quiescence_tracker: PiQuiescenceTracker,
        cancel_descendants: CancelPiDescendants | None,
        emit_phase: Callable[..., None],
    ) -> None:
        self.quiescence_tracker = quiescence_tracker
        self.cancel_descendants = cancel_descendants
        self.emit_phase = emit_phase
        self.tracked_cleanup_reason: str | None = None
        self.tracked_cleanup_error: str | None = None
        self._child_timeout_telemetry: ChildTimeoutTelemetry | None = None

    def prepare_child_timeout(self, telemetry: ChildTimeoutTelemetry) -> None:
        if self.tracked_cleanup_reason is None:
            self.tracked_cleanup_reason = "pi_child_wave_timeout"
        self._child_timeout_telemetry = telemetry

    async def cleanup(self, assessment: WorkAssessment, reason: str) -> CleanupReport:
        del assessment
        if reason == "pi_process_exit_with_tracked_children":
            if self.tracked_cleanup_reason is not None:
                return CleanupReport()
            callback = self.cancel_descendants
            if callback is None:
                raise RuntimeError("Pi child process-exit cleanup is not configured")
            await callback(reason)
            self.tracked_cleanup_reason = reason
            return CleanupReport(
                attempted_categories=("pi_tracked_children",),
            )
        if reason != "pi_child_wave_timeout":
            return CleanupReport()
        callback = self.cancel_descendants
        if callback is None:
            raise RuntimeError("Pi child timeout cleanup is not configured")
        failures: tuple[EvidenceFailure, ...] = ()
        try:
            await callback(reason)
        except Exception as exc:
            self.tracked_cleanup_error = str(exc)
            failures = (EvidenceFailure(code="pi_child_cleanup_failed", detail=str(exc)),)
        finally:
            telemetry = self._child_timeout_telemetry or ChildTimeoutTelemetry(
                active_tracked_count=0,
                elapsed_seconds=0.0,
                timeout_seconds=0.0,
            )
            payload: dict[str, object] = {
                "active_tracked_count": telemetry.active_tracked_count,
                "elapsed_seconds": telemetry.elapsed_seconds,
                "timeout_seconds": telemetry.timeout_seconds,
            }
            if self.tracked_cleanup_error is not None:
                payload["cleanup_error"] = self.tracked_cleanup_error
            try:
                self.emit_phase("pi_child_wave_timeout", **payload)
            except Exception:
                logger.warning("Failed to emit Pi child-wave timeout phase", exc_info=True)
        return CleanupReport(
            attempted_categories=("pi_tracked_children",),
            failures=failures,
        )


class PiDrainCoordinator:
    """Construct and adapt Pi collaborators to the drain coordinator protocol."""

    def __init__(
        self,
        *,
        coordinator: CompletionCoordinator,
        evidence: PiCompletionEvidence,
        profile: PiCompletionProfile,
    ) -> None:
        self._coordinator = coordinator
        self._evidence = evidence
        self._profile = profile
        self._latest_agent_attempt: TerminalEventOutcome | None = None

    @classmethod
    def for_connection(
        cls,
        *,
        launch: LaunchPaths,
        session_role: str | None,
        child_wave_timeout_seconds: float | None,
        emit_phase: EmitPiPhase,
        cancel_descendants: CancelPiDescendants | None = None,
        send_done_nudge: SendPiDoneNudge | None = None,
        clock: Clock | None = None,
    ) -> PiDrainCoordinator:
        runtime_root = launch.runtime_root
        spawn_id = launch.spawn_id
        normalized_role = (session_role or "").strip().lower()
        monotonic = (clock or RealClock()).monotonic
        ledger = PiPrivateWorkLedger()
        lifecycle_tracker = PiLifecycleTracker.empty()
        quiescence_tracker = PiQuiescenceTracker.for_connection(
            runtime_root=runtime_root,
            spawn_id=spawn_id,
            is_pi_connection=True,
            session_role=normalized_role,
            ledger=ledger,
        )
        evidence = PiCompletionEvidence(
            runtime_root=runtime_root,
            spawn_id=spawn_id,
            lifecycle_tracker=lifecycle_tracker,
            quiescence_tracker=quiescence_tracker,
            clock=monotonic,
        )
        profile = PiCompletionProfile(
            launch=launch,
            session_role=normalized_role,
            child_wave_timeout_seconds=child_wave_timeout_seconds,
            emit_phase=emit_phase,
            send_done_nudge=send_done_nudge,
            evidence=evidence,
            stabilization_seconds=PI_MICRO_DRAIN_TIMEOUT_SECONDS,
            clock=monotonic,
        )
        cleanup = PiCompletionCleanup(
            quiescence_tracker=quiescence_tracker,
            cancel_descendants=cancel_descendants,
            emit_phase=profile.emit,
        )
        evidence.bind_profile(profile)
        profile.bind_cleanup(cleanup)
        coordinator = CompletionCoordinator(
            evidence=evidence,
            profile=profile,
            cleanup=cleanup,
            clock=monotonic,
        )
        return cls(
            coordinator=coordinator,
            evidence=evidence,
            profile=profile,
        )

    def report_step(self, *, had_candidate: bool, turn_ended: bool, published: bool) -> ReportStep:
        return self._coordinator.report_step(
            had_candidate=had_candidate, turn_ended=turn_ended, published=published
        )

    async def start(self) -> None:
        await self._coordinator.start()
        self._profile.start()

    async def stop(self) -> None:
        self._profile.stop()
        self._latest_agent_attempt = None
        await self._coordinator.stop()

    def message_started(self) -> bool:
        # Between an idle Pi and its close there is only a 50 ms drain and a read, too short to
        # see the message's turn start. Refused, the message is sent again or wakes the spawn.
        if self._coordinator.state.phase in {"stabilizing", "validating"}:
            return False
        return self._coordinator.message_started()

    def message_ended(self, *, delivered: bool = True) -> None:
        self._coordinator.message_ended(delivered=delivered)

    def set_policy(self, policy: DrainPolicy) -> None:
        self._profile.set_policy(policy)

    def next_timeout(self) -> float | None:
        return self._coordinator.next_timeout()

    @property
    def pending_outcome(self) -> TerminalEventOutcome | None:
        return self._coordinator.pending_outcome

    async def observe_event(self, event: NormalizedHarnessEvent) -> NormalizedHarnessEvent | None:
        if event.raw.event_type in {"agent_start", "turn_start"}:
            self._latest_agent_attempt = None
            self._coordinator.invalidate_candidate()
        refined = self._refine_native_event(event)
        return await self._coordinator.observe_event(refined)

    def _refine_native_event(self, event: NormalizedHarnessEvent) -> NormalizedHarnessEvent:
        if event.raw.event_type == "agent_end":
            self._latest_agent_attempt = event.semantics.terminal
            return _replace_terminal(event, None)
        if event.raw.event_type != "agent_settled":
            return event
        marker = event.semantics.terminal
        attempt = self._latest_agent_attempt
        self._latest_agent_attempt = None
        if marker is not None:
            return event
        if attempt is None:
            attempt = TerminalEventOutcome(
                status=SpawnStatus.FAILED,
                exit_code=1,
                error="pi_agent_settled_without_agent_end",
            )
        return _replace_terminal(event, attempt)

    def note_event_delivered(self, event: RawHarnessEvent) -> DrainLoopDecision:
        return self._coordinator.note_event_delivered(event)

    async def handle_terminal_event(
        self,
        event: RawHarnessEvent,
        outcome: TerminalEventOutcome,
        action: DrainAction,
    ) -> DrainTerminalDecision:
        self._profile.observe_terminal_event(event, outcome)
        if not self._profile.quiescence_enabled:
            # Explicit single-turn/persistent policies do not request disk
            # quiescence or its asynchronous success-validation fence.
            return DrainTerminalDecision(
                recorded_outcome=outcome if action.terminate else None,
                emit_turn_boundary=action.emit_turn_boundary,
            )
        return await self._coordinator.handle_terminal_event(event, outcome, action)

    async def handle_timeout(self) -> DrainLoopDecision:
        if not self._profile.quiescence_enabled:
            raise TimeoutError
        return await self._coordinator.handle_timeout()

    async def after_event(self) -> DrainLoopDecision:
        return await self._coordinator.after_event()

    def wants_aux_wake(self) -> bool:
        return self._coordinator.wants_aux_wake()

    async def wait_for_aux_wake(self) -> None:
        await self._coordinator.wait_for_aux_wake()

    async def handle_aux_wake(self) -> DrainLoopDecision:
        return await self._coordinator.handle_aux_wake()

    def handle_close(self, *, intentional_stop: bool) -> TerminalEventOutcome | None:
        return self._coordinator.handle_close(intentional_stop=intentional_stop)

    def should_defer_close(self) -> bool:
        return self._coordinator.should_defer_close()

    async def handle_stream_exit(
        self,
        recorded_outcome: TerminalEventOutcome | None,
    ) -> DrainExitDecision:
        return await self._coordinator.handle_stream_exit(recorded_outcome)

    async def execute_post_publication_cleanup(
        self,
        request: CompletionCleanupRequest,
    ) -> None:
        await self._coordinator.execute_post_publication_cleanup(request)

    def after_finalized(
        self,
        *,
        connection_session_id: str | None,
        outcome: DrainOutcome,
    ) -> None:
        self._profile.after_finalized(
            connection_session_id=connection_session_id,
            outcome=outcome,
        )

    def is_quiescent(self) -> bool:
        return self._evidence.is_quiescent()

    def classify_outstanding_work(self) -> PiOutstandingWork:
        return self._profile.classify_outstanding_work()


def build_pi_drain_plan(
    receiver: HarnessConnection[ResolvedLaunchSpec],
    context: DrainPlanContext,
) -> DrainPlan:
    spawn_id = context.launch.spawn_id

    def _emit_pi_phase(*, phase: str, session_role: str | None, **payload: object) -> None:
        context.emit_event(
            spawn_id,
            pi_lifecycle.build_pi_phase_event(
                spawn_id,
                receiver,
                phase,
                session_role=session_role,
                **payload,
            ),
        )

    async def _cancel_pi_descendants(reason: str) -> None:
        del reason
        await context.cancel_descendants(spawn_id)

    async def _send_pi_done_nudge(message: str) -> None:
        # The Pi drain proceeds whether or not the nudge arrives.
        with suppress(DeliveryError):
            await context.deliver(spawn_id, message, source="pi_done_nudge")

    coordinator = PiDrainCoordinator.for_connection(
        launch=context.launch,
        session_role=context.config.pi_session_role,
        child_wave_timeout_seconds=context.config.pi_child_wave_timeout_seconds,
        emit_phase=_emit_pi_phase,
        cancel_descendants=_cancel_pi_descendants,
        send_done_nudge=_send_pi_done_nudge,
        clock=context.clock,
    )
    return DrainPlan(
        coordinator=coordinator,
        clock=context.clock,
        policy=PiRpcQuiescenceDrainPolicy(
            quiescence_check=coordinator.is_quiescent,
        ),
        raw_terminal_frames_authoritative=False,
        on_policy_selected=coordinator.set_policy,
        aux_wake=coordinator,
        handle_aux_wake=coordinator.handle_aux_wake,
        finalizer=coordinator,
        teardown=PiDrainSessionTeardown(
            spawn_id=spawn_id,
            emit_event=context.emit_event,
        ),
        # Pi has no rearm window: quiescence, not a deadline, ends its wait.
        accepted_signals=frozenset({"done"}),
    )


__all__ = ["PiDrainCoordinator", "build_pi_drain_plan"]


def _replace_terminal(
    event: NormalizedHarnessEvent,
    terminal: TerminalEventOutcome | None,
) -> NormalizedHarnessEvent:
    return replace(event, semantics=replace(event.semantics, terminal=terminal))
