from __future__ import annotations

import logging
import os
import time
from collections.abc import Callable
from contextlib import suppress
from functools import lru_cache
from pathlib import Path
from typing import Literal, Protocol, TypeVar, cast

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator

from meridian.lib.platform.locking import lock_file
from meridian.lib.state.json_doc import mutate_model, write_model
from meridian.lib.state.user_paths import get_user_home
from meridian.lib.utils.json_shapes import loads_json_object

Stage = Literal["push", "warn"]
PromptKind = Literal["reminder", "ping"]
_RETENTION_MS = 7 * 24 * 60 * 60 * 1000
_GC_INTERVAL_MS = 60 * 60 * 1000
T = TypeVar("T")
M = TypeVar("M", bound=BaseModel)
logger = logging.getLogger(__name__)


# Read, mutation and lazy GC may inspect the same skewed file in one process.
@lru_cache(maxsize=256)
def _warn_idle_version_skew(path: Path, version: str) -> None:
    logger.warning(
        "Ignoring idle state %s because a different Meridian build wrote "
        "format version %s (this build supports version 2).",
        path,
        version,
    )


class IdleSchedule(BaseModel):
    """Persisted absolute stage deadlines."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    push_at: int | None = None
    warn_at: int | None = None


def _empty_done() -> dict[Stage, str]:
    return {}


class IdleState(BaseModel):
    """Versioned state for one harness-native session."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    v: Literal[2] = 2
    harness: str
    session: str
    stretch: int = Field(ge=1)
    stretch_open: bool
    last_turn_id: str | None = None
    last_input_count: int | None = Field(default=None, ge=0)
    last_user_text: str | None = None
    last_assistant_text: str | None = None
    anchor: int = Field(ge=1)
    idle_since_ms: int | None
    # When the user started waiting for a response that no push has answered yet.
    push_owed_since_ms: int | None = None
    ttl_seconds: int | None = Field(default=None, gt=0)
    ttl_estimated: bool = True
    schedule: IdleSchedule
    done: dict[Stage, str] = Field(default_factory=_empty_done)
    updated_at_ms: int

    @field_validator("done")
    @classmethod
    def _validate_done(cls, value: dict[Stage, str]) -> dict[Stage, str]:
        for stage, outcome in value.items():
            if outcome not in {"sent", "failed"} and not outcome.startswith("skipped:"):
                raise ValueError(f"Invalid {stage} outcome: {outcome!r}")
        return value


class PendingPrompt(BaseModel):
    """One claimed idle prompt whose turn has not yet ended."""

    model_config = ConfigDict(frozen=True, extra="ignore")

    nonce: str
    kind: PromptKind
    compact_offered: bool = False
    # Keepwarm slot taken (1..limit), or 0 for a reminder sent with keepwarm off.
    slot: int = Field(ge=0)
    claimed_at_ms: int


class KeepwarmState(BaseModel):
    """Versioned prompt-cycle state for one harness-native session.

    Stored under ``~/.meridian/idle/keepwarm/`` so older Meridian builds never open it.
    Active cycle fields apply only while ``IdleState.stretch_open`` is true and ``stretch``
    matches ``IdleState.stretch``; ``keepwarm_override`` carries across stretches.
    """

    model_config = ConfigDict(frozen=True, extra="ignore")

    v: Literal[1] = 1
    harness: str
    session: str
    # Session-level /keepwarm on|off override; None follows config.
    keepwarm_override: bool | None = None
    # Active prompt cycle, valid only while IdleState.stretch_open and stretch matches.
    stretch: int | None = Field(default=None, ge=1)
    on: bool = False
    limit: int = Field(default=3, ge=1)
    lead_ms: int | None = Field(default=None, gt=0)
    sent: int = Field(default=0, ge=0)
    warned: bool = False
    ended: bool = False
    reminder_owed: bool = False
    # Deadlines for reload recovery when a chained prompt is already due.
    next_prompt_at_ms: int | None = None
    cold_at_ms: int | None = None
    pending_prompt: PendingPrompt | None = None
    updated_at_ms: int


class KeepwarmStoreReader(Protocol):
    """Read/mutate seam for per-session keepwarm state."""

    def read(self, harness: str, session: str) -> KeepwarmState | None: ...

    def mutate(
        self,
        harness: str,
        session: str,
        mutation: Callable[[KeepwarmState | None], tuple[KeepwarmState | None, T]],
    ) -> T: ...


class IdleStoreReader(Protocol):
    """Read/mutate seam used by idle policy and in-memory tests."""

    def read(self, harness: str, session: str) -> IdleState | None: ...

    def mutate(
        self,
        harness: str,
        session: str,
        mutation: Callable[[IdleState | None], tuple[IdleState | None, T]],
    ) -> T: ...

    def list_states(self) -> tuple[IdleState, ...]: ...


def _default_now_ms() -> int:
    return int(time.time() * 1000)


def _validate_component(value: str, *, label: str) -> str:
    normalized = value.strip()
    if not normalized or normalized in {".", ".."} or any(c in normalized for c in "/\\\0"):
        raise ValueError(f"Invalid idle {label}: {value!r}")
    return normalized


def _upgrade_v1(payload: dict[str, object]) -> dict[str, object]:
    """Read a v1 document as v2: keep the turn clock and TTL, drop compaction machinery."""

    schedule = (
        cast("dict[str, object]", payload["schedule"])
        if isinstance(payload.get("schedule"), dict)
        else None
    )
    done = (
        cast("dict[str, object]", payload["done"])
        if isinstance(payload.get("done"), dict)
        else None
    )
    upgraded = {
        key: value
        for key, value in payload.items()
        if key in IdleState.model_fields and key not in {"schedule", "done"}
    }
    upgraded["v"] = 2
    upgraded["schedule"] = (
        {stage: schedule.get(stage) for stage in ("push_at", "warn_at")}
        if schedule is not None
        else {}
    )
    upgraded["done"] = (
        {
            stage: outcome
            for stage, outcome in done.items()
            if stage in ("push", "warn") and outcome != "ok"
        }
        if done is not None
        else {}
    )
    return upgraded


def _session_filename(harness: str, session: str) -> str:
    safe_harness = _validate_component(harness, label="harness")
    safe_session = _validate_component(session, label="session")
    return f"{safe_harness}-{safe_session}.json"


def _stamped_mutate(
    path: Path,
    model_cls: type[M],
    lock_path: Path,
    read_fn: Callable[[], M | None],
    now_ms: Callable[[], int],
    mutation: Callable[[M | None], tuple[M | None, T]],
) -> tuple[M | None, T]:
    def stamp(current: M | None) -> tuple[M | None, T]:
        next_state, result = mutation(current)
        if next_state is not None:
            next_state = next_state.model_copy(update={"updated_at_ms": now_ms()})
        return next_state, result

    return mutate_model(
        path,
        model_cls,
        stamp,
        lock=lock_file(lock_path),
        read_current=read_fn,
        indent=2,
    )


def _override_only(state: KeepwarmState) -> KeepwarmState:
    return KeepwarmState(
        harness=state.harness,
        session=state.session,
        keepwarm_override=state.keepwarm_override,
        on=bool(state.keepwarm_override),
        updated_at_ms=state.updated_at_ms,
    )


def _gc_dir(
    directory: Path,
    lock_for: Callable[[Path], Path],
    read_fn: Callable[[Path], IdleState | None],
    cutoff: int,
) -> None:
    if not directory.is_dir():
        return
    for path in directory.glob("*.json"):
        with lock_file(lock_for(path)):
            state = read_fn(path)
            if state is not None:
                stale = state.updated_at_ms < cutoff
            else:
                try:
                    stale = int(path.stat().st_mtime * 1000) < cutoff
                except OSError:
                    stale = False
            if stale:
                with suppress(FileNotFoundError):
                    path.unlink()


def _gc_keepwarm_dir(
    directory: Path,
    lock_for: Callable[[Path], Path],
    cutoff: int,
) -> None:
    """Sweep stale keepwarm files, keeping ``keepwarm_override`` and dropping old stretch state."""

    if not directory.is_dir():
        return
    for path in directory.glob("*.json"):
        with lock_file(lock_for(path)):
            state = _read_keepwarm_path(path)
            if state is not None:
                if state.updated_at_ms >= cutoff:
                    continue
                if state.keepwarm_override is not None:
                    pruned = _override_only(state)
                    if pruned != state:
                        write_model(path, pruned, indent=2)
                    continue
                stale = True
            else:
                try:
                    stale = int(path.stat().st_mtime * 1000) < cutoff
                except OSError:
                    stale = False
            if stale:
                with suppress(FileNotFoundError):
                    path.unlink()


class IdleStore:
    """One atomically replaced JSON file per harness-native session."""

    def __init__(
        self,
        root: Path | None = None,
        *,
        now_ms: Callable[[], int] = _default_now_ms,
    ) -> None:
        self.root = root if root is not None else get_user_home() / "idle"
        self._now_ms = now_ms

    def path_for(self, harness: str, session: str) -> Path:
        return self.root / _session_filename(harness, session)

    def _lock_path(self, path: Path) -> Path:
        return self.root / ".locks" / f"{path.name}.lock"

    @property
    def _gc_marker(self) -> Path:
        return self.root / ".gc"

    def read(self, harness: str, session: str) -> IdleState | None:
        return self._read_path(self.path_for(harness, session), warn=False)

    @staticmethod
    def _read_path(path: Path, *, warn: bool = True) -> IdleState | None:
        """Read one file; skewed files are warned about only where a write would replace them."""

        try:
            payload = loads_json_object(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError):
            return None
        if payload is None:
            return None
        version = payload.get("v", 2)
        if type(version) is int and version == 1:
            payload = _upgrade_v1(payload)
        elif type(version) is not int or version != 2:
            if warn:
                _warn_idle_version_skew(path, repr(version))
            return None
        try:
            return IdleState.model_validate(payload)
        except ValidationError:
            return None

    def mutate(
        self,
        harness: str,
        session: str,
        mutation: Callable[[IdleState | None], tuple[IdleState | None, T]],
    ) -> T:
        path = self.path_for(harness, session)
        next_state, result = _stamped_mutate(
            path,
            IdleState,
            self._lock_path(path),
            lambda: self._read_path(path),
            self._now_ms,
            mutation,
        )
        if next_state is not None:
            self.gc()
        return result

    def write(self, state: IdleState) -> IdleState:

        def replace(_current: IdleState | None) -> tuple[IdleState, None]:
            return state, None

        self.mutate(state.harness, state.session, replace)
        written = self.read(state.harness, state.session)
        if written is None:  # pragma: no cover - atomic replacement made this unreachable
            raise OSError("Idle state disappeared after atomic write")
        return written

    def list_states(self) -> tuple[IdleState, ...]:
        if not self.root.is_dir():
            return ()
        states = [self._read_path(path, warn=False) for path in self.root.glob("*.json")]
        return tuple(state for state in states if state is not None)

    def gc(self) -> None:
        """Delete state older than seven days, rechecking under its stable lock."""

        if not self.root.is_dir():
            return
        now_ms = self._now_ms()
        with lock_file(self._lock_path(self._gc_marker)):
            try:
                last_gc_ms = int(self._gc_marker.stat().st_mtime * 1000)
            except OSError:
                last_gc_ms = None
            if last_gc_ms is not None and now_ms - last_gc_ms < _GC_INTERVAL_MS:
                return
            self._gc_marker.touch()
            marker_ns = now_ms * 1_000_000
            self._gc_marker.chmod(0o600)
            os.utime(self._gc_marker, ns=(marker_ns, marker_ns))

        cutoff = now_ms - _RETENTION_MS
        _gc_dir(self.root, self._lock_path, self._read_path, cutoff)
        _gc_keepwarm_dir(
            self.root / "keepwarm",
            lambda p: self.root / ".locks" / f"keepwarm-{p.name}.lock",
            cutoff,
        )


def _read_keepwarm_path(path: Path) -> KeepwarmState | None:
    try:
        payload = loads_json_object(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError):
        return None
    if payload is None or type(payload.get("v", 1)) is not int or payload.get("v", 1) != 1:
        return None
    try:
        return KeepwarmState.model_validate(payload)
    except ValidationError:
        return None


class KeepwarmStore:
    """One atomically replaced keepwarm JSON file per harness-native session."""

    def __init__(
        self,
        root: Path | None = None,
        *,
        now_ms: Callable[[], int] = _default_now_ms,
    ) -> None:
        self.root = root if root is not None else get_user_home() / "idle"
        self._now_ms = now_ms

    def path_for(self, harness: str, session: str) -> Path:
        return self.root / "keepwarm" / _session_filename(harness, session)

    def _lock_path(self, path: Path) -> Path:
        return self.root / ".locks" / f"keepwarm-{path.name}.lock"

    def read(self, harness: str, session: str) -> KeepwarmState | None:
        return _read_keepwarm_path(self.path_for(harness, session))

    def mutate(
        self,
        harness: str,
        session: str,
        mutation: Callable[[KeepwarmState | None], tuple[KeepwarmState | None, T]],
    ) -> T:
        path = self.path_for(harness, session)
        _, result = _stamped_mutate(
            path,
            KeepwarmState,
            self._lock_path(path),
            lambda: _read_keepwarm_path(path),
            self._now_ms,
            mutation,
        )
        return result


__all__ = [
    "IdleSchedule",
    "IdleState",
    "IdleStore",
    "IdleStoreReader",
    "KeepwarmState",
    "KeepwarmStore",
    "KeepwarmStoreReader",
    "PendingPrompt",
    "PromptKind",
    "Stage",
]
