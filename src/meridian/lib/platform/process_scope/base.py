from __future__ import annotations

import asyncio
import math
from contextlib import suppress
from dataclasses import dataclass, replace
from enum import Enum
from hashlib import sha256
from typing import Any

import psutil
import structlog

from meridian.lib.platform import IS_WINDOWS
from meridian.lib.platform.launch_gate import LaunchGate, ProcessIdentity

logger = structlog.get_logger(__name__)

PROCESS_BIRTH_UNKNOWN_EPOCH = 0.0

# How long a terminate waits for SIGKILLed processes to be reaped, on top of its SIGTERM grace.
# A caller bounding the whole terminate subtracts this from its budget.
POST_KILL_WAIT_SECS = 1.0


def birth_time_unverified(created_at_epoch: float) -> bool:
    """Return True when process birth time was not observed, or can't be compared.

    A recorded ``NaN`` survives ``json`` and passes every "differs by more than" check.
    The sentinel means "unknown", not "process born at epoch zero".
    Adapters must skip PID-reuse numeric comparisons in this state; callers
    decide whether an unknown birth time is safe for their policy layer.
    """

    return created_at_epoch == PROCESS_BIRTH_UNKNOWN_EPOCH or not math.isfinite(created_at_epoch)


class RootIdentity(Enum):
    """Whether a PID is still the process Meridian recorded."""

    VERIFIED = "verified"
    """Live, and its birth time matches the recorded one."""

    MISSING = "missing"
    """No process holds the PID."""

    REUSED = "reused"
    """A different process holds the PID."""

    UNKNOWN = "unknown"
    """No recorded birth, or the live birth time can't be read. Never signal."""


def check_root_identity(pid: int, created_at_epoch: float) -> RootIdentity:
    """Classify ``pid`` against its recorded birth time.

    Every termination path gates its signals on this: only ``VERIFIED`` (or
    ``MISSING`` where the caller then touches only group members) authorizes one.
    The Windows job path is the exception: it skips only ``REUSED`` and lets
    ``UNKNOWN`` through, because the job handle, not the PID, is its authority.
    """

    if birth_time_unverified(created_at_epoch):
        return RootIdentity.UNKNOWN
    try:
        actual = psutil.Process(pid).create_time()
    except psutil.NoSuchProcess:
        return RootIdentity.MISSING
    except (psutil.AccessDenied, OSError):
        return RootIdentity.UNKNOWN
    if abs(actual - created_at_epoch) > 1.0:
        return RootIdentity.REUSED
    return RootIdentity.VERIFIED


def process_birth_epoch(pid: int) -> float:
    """Read the birth time of a live child its caller holds and has not reaped.

    An unreaped child's PID cannot have been reused, so reading it now is a
    verified identity. Returns the unknown sentinel if it can't be read.
    """

    try:
        return psutil.Process(pid).create_time()
    except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
        return PROCESS_BIRTH_UNKNOWN_EPOCH


@dataclass(frozen=True)
class ProcessScopeSnapshot:
    """Mechanism facts for a single process scope (no policy)."""

    scope_id: str
    """Human-readable label, e.g. 'backend', 'tui', 'worker'."""

    owner_policy: str
    """'spawn_owned' | 'session_owned'."""

    owner_id: str
    """spawn_id or session_id that owns this scope."""

    role: str
    """'harness_backend' | 'tool_worker' | etc."""

    containment: str
    """'posix_pgid' | 'windows_job' | 'pid_tree_fallback'."""

    root_pid: int
    """PID of the scope root process."""

    root_created_at_epoch: float
    """Birth time in epoch seconds — PID reuse guard (PROC-006)."""

    pgid: int | None
    """POSIX process group ID; None on Windows or when containment != 'posix_pgid'."""

    job_name: str | None
    """Windows Job Object name; None on POSIX or when containment != 'windows_job'."""

    degraded_reason: str | None
    """Set when containment fell back from the preferred mechanism."""

    release_id: str = ""
    """Stable identity for this concrete scope release."""

    def __post_init__(self) -> None:
        if not self.release_id:
            object.__setattr__(
                self,
                "release_id",
                process_scope_release_id(
                    scope_id=self.scope_id,
                    root_pid=self.root_pid,
                    root_created_at_epoch=self.root_created_at_epoch,
                ),
            )


def scope_from_identity(
    identity: ProcessIdentity, *, scope_id: str, role: str, owner_policy: str, owner_id: str
) -> ProcessScopeSnapshot:
    return ProcessScopeSnapshot(
        scope_id=scope_id,
        role=role,
        owner_policy=owner_policy,
        owner_id=owner_id,
        containment="windows_job"
        if IS_WINDOWS
        else "posix_pgid"
        if identity.pgid is not None
        else "pid_tree_fallback",
        root_pid=identity.pid,
        root_created_at_epoch=identity.birth_epoch,
        pgid=identity.pgid,
        job_name=None,
        degraded_reason=None,
    )


async def release_after_reap(process: asyncio.subprocess.Process, gate: LaunchGate) -> None:
    try:
        await process.wait()
    finally:
        gate.release_after_reap(process.returncode)


def process_scope_release_id(
    *,
    scope_id: str,
    root_pid: int,
    root_created_at_epoch: float,
) -> str:
    """Build a stable release identity for one concrete process scope."""

    seed = f"{scope_id}:{root_pid}:{root_created_at_epoch:.6f}"
    return f"{scope_id}:{sha256(seed.encode('utf-8')).hexdigest()[:16]}"


_UNRESOLVED_SKIPS = frozenset({"birth_unknown", "termination_exception"})


@dataclass(frozen=True)
class CleanupResult:
    """Outcome record from a process-scope termination attempt."""

    scope_id: str
    root_pid: int
    descendant_count: int | None
    reason: str
    """'stop_called' | 'reaper' | 'cancel' | etc."""

    grace_seconds: float
    kill_escalated: bool
    degraded_fallback: bool
    skip_reason: str | None
    """Set when cleanup was intentionally skipped: 'pid_reuse_detected' or 'birth_unknown'."""

    @property
    def resolved(self) -> bool:
        """False when the scope may still hold live processes Meridian couldn't act on.

        An unresolved scope stays tracked (unreleased, claim kept) so a later pass retries it.
        New skip kinds that mean "could not verify" belong in ``_UNRESOLVED_SKIPS``.
        """

        return self.skip_reason not in _UNRESOLVED_SKIPS

    @classmethod
    def skipped(
        cls,
        *,
        scope_id: str,
        root_pid: int,
        reason: str,
        grace_seconds: float,
        degraded_fallback: bool,
        identity: RootIdentity,
    ) -> CleanupResult:
        return cls(
            scope_id=scope_id,
            root_pid=root_pid,
            descendant_count=None,
            reason=reason,
            grace_seconds=grace_seconds,
            kill_escalated=False,
            degraded_fallback=degraded_fallback,
            skip_reason="pid_reuse_detected"
            if identity is RootIdentity.REUSED
            else "birth_unknown",
        )


class ScopedProcessHandle:
    """Wrap an asyncio subprocess and its ProcessScopeSnapshot.

    Delegates termination to the appropriate platform backend based on
    ``snapshot.containment``.
    """

    def __init__(
        self,
        process: asyncio.subprocess.Process,
        snapshot: ProcessScopeSnapshot,
        gate: LaunchGate | None = None,
    ) -> None:
        self._process = process
        self._snapshot = snapshot
        self._exit_task = (
            asyncio.create_task(
                release_after_reap(process, gate), name=f"launch-gate-{process.pid}"
            )
            if gate is not None
            else None
        )
        self._job_handle: Any = None
        if IS_WINDOWS:
            from meridian.lib.platform.process_scope.windows_job import assign_to_new_job

            job = assign_to_new_job(process.pid)
            if job is not None:
                job_name, self._job_handle = job
                self._snapshot = replace(snapshot, job_name=job_name)

    @property
    def process(self) -> asyncio.subprocess.Process:
        return self._process

    @property
    def snapshot(self) -> ProcessScopeSnapshot:
        return self._snapshot

    @property
    def pid(self) -> int:
        return self._process.pid

    async def terminate(
        self,
        grace_seconds: float = 5.0,
        reason: str = "stop_called",
    ) -> CleanupResult:
        snap = self._snapshot
        result: CleanupResult

        try:
            if snap.containment == "posix_pgid":
                from meridian.lib.platform.process_scope.posix import terminate_pgid

                if snap.pgid is None:
                    result = await _fallback_terminate(self._process, snap, grace_seconds, reason)
                else:
                    result = await asyncio.to_thread(
                        terminate_pgid,
                        pgid=snap.pgid,
                        root_pid=snap.root_pid,
                        created_at_epoch=snap.root_created_at_epoch,
                        grace_seconds=grace_seconds,
                        reason=reason,
                        scope_id=snap.scope_id,
                    )

            elif snap.containment == "windows_job":
                from meridian.lib.platform.process_scope.windows_job import terminate_job

                result = terminate_job(
                    self._job_handle,
                    snap.root_pid,
                    snap.root_created_at_epoch,
                    grace_seconds,
                    reason,
                    snap.scope_id,
                )

            else:
                result = await _fallback_terminate(self._process, snap, grace_seconds, reason)
        except Exception:
            logger.warning(
                "process_scope.terminate_failed",
                spawn_id=snap.owner_id,
                scope_id=snap.scope_id,
                root_pid=snap.root_pid,
                reason=reason,
                exc_info=True,
            )
            result = CleanupResult(
                scope_id=snap.scope_id,
                root_pid=snap.root_pid,
                descendant_count=None,
                reason=reason,
                grace_seconds=grace_seconds,
                kill_escalated=False,
                degraded_fallback=True,
                skip_reason="termination_exception",
            )

        if self._exit_task is not None:
            self._exit_task.cancel()
            with suppress(asyncio.CancelledError):
                await self._exit_task
            self._exit_task = None
        if self._job_handle is not None:
            from meridian.lib.platform.process_scope.windows_job import close_job_handle

            close_job_handle(self._job_handle)
            self._job_handle = None
        _emit_termination_event(snap, result)
        return result


async def _fallback_terminate(
    process: asyncio.subprocess.Process,
    snap: ProcessScopeSnapshot,
    grace_seconds: float,
    reason: str,
) -> CleanupResult:
    from meridian.lib.platform.process_scope.fallback import terminate_tree

    return await terminate_tree(
        process,
        grace_secs=grace_seconds,
        reason=reason,
        scope_id=snap.scope_id,
        root_created_at_epoch=snap.root_created_at_epoch,
        degraded_fallback=snap.containment != "pid_tree_fallback",
    )


def _emit_termination_event(
    snap: ProcessScopeSnapshot,
    result: CleanupResult,
) -> None:
    logger.info(
        "process_scope.terminated",
        spawn_id=snap.owner_id,
        scope_id=result.scope_id,
        root_pid=result.root_pid,
        descendant_count=result.descendant_count,
        reason=result.reason,
        grace_seconds=result.grace_seconds,
        kill_escalated=result.kill_escalated,
        degraded_fallback=result.degraded_fallback,
        skip_reason=result.skip_reason,
    )


__all__ = [
    "POST_KILL_WAIT_SECS",
    "PROCESS_BIRTH_UNKNOWN_EPOCH",
    "CleanupResult",
    "ProcessScopeSnapshot",
    "RootIdentity",
    "ScopedProcessHandle",
    "birth_time_unverified",
    "check_root_identity",
    "process_birth_epoch",
    "process_scope_release_id",
    "scope_from_identity",
]
