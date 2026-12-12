from __future__ import annotations

from collections.abc import AsyncIterator, Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Annotated, Any, Literal, Protocol, runtime_checkable

from pydantic import BeforeValidator

from meridian.lib.core.types import HarnessId
from meridian.lib.harness.connections.base import HarnessConnection, RawHarnessEvent
from meridian.lib.state.paths import LaunchPaths

_BACKGROUND_TASK_KINDS = frozenset({"agent", "shell", "watcher", "other"})


def _background_task_kind(value: object) -> object:
    if isinstance(value, str) and value not in _BACKGROUND_TASK_KINDS:
        return "other"
    return value


BackgroundTaskKind = Annotated[
    Literal["agent", "shell", "watcher", "other"],
    BeforeValidator(_background_task_kind),
]


@dataclass(frozen=True)
class BackgroundTask:
    """One piece of work still running when a main-loop turn ended, as the host listed it."""

    # agent: a harness subagent or workflow. shell: a background shell (command set).
    # watcher: a standing monitor that wakes the session only on events.
    kind: BackgroundTaskKind
    command: str | None = None


@dataclass(frozen=True)
class IdleEvent:
    """One harness observation relevant to an idle stretch."""

    kind: Literal["turn_end", "user_prompt"]
    harness_session_id: str
    turn_id: str | None
    implies_return: bool = False
    # When the user returned, for a report that learns of it only at the turn's end.
    returned_at_ms: int | None = None
    input_count: int | None = None
    ttl_seconds: int | None = None
    last_user_text: str | None = None
    last_assistant_text: str | None = None
    provider: str | None = None
    background_tasks: tuple[BackgroundTask, ...] = ()
    # The turn received a prompt from PromptSink, even if there was no text reply.
    prompt_delivered: bool = False
    # Every reply without a tool call from a turn that answered a prompt Meridian sent through
    # ``PromptSink`` (a keepwarm ping or the state reminder); core reads its choice from them.
    # All of them, since a ``Stop`` continuation (restarting the watcher) answers last.
    prompt_replies: tuple[str, ...] = ()
    # These replies answered a reminder that offered compaction, never an ordinary ping.
    compact_offered: bool = False


@dataclass(frozen=True)
class PinnedIdleSession:
    """Minimum persisted state exposed to a harness-native event parser."""

    last_input_count: int | None


@dataclass(frozen=True)
class NativeIdleHook:
    """One intercepted native callback's observation and downstream delegation."""

    observe: Callable[
        [str, Callable[[str], PinnedIdleSession | None], Mapping[str, str]],
        IdleEvent | None,
    ]
    delegate: Callable[[str, Mapping[str, str]], None]


@dataclass(frozen=True)
class SidecarContext:
    """What the idle sidecar reads about the session it serves."""

    harness_id: HarnessId
    harness_session_id: str
    env: Mapping[str, str]
    tui_alive: Callable[[], bool]
    launch: LaunchPaths


@dataclass(frozen=True)
class IdleSensorContext(SidecarContext):
    """Managed-primary resources available for one sensor's lifetime."""

    connection: HarnessConnection[Any]


class IdleSensor(Protocol):
    """Harness-provided idle observations."""

    def on_raw_event(self, event: RawHarnessEvent) -> None: ...

    def events(self) -> AsyncIterator[IdleEvent]: ...

    async def busy(self) -> bool: ...


@dataclass(frozen=True)
class SendOutcome:
    """Result of attempting to queue an idle prompt."""

    sent: bool
    refused_reason: str | None = None
    retryable: bool = True
    compact_skip_reason: str | None = None


@runtime_checkable
class PromptSink(Protocol):
    """A sensor whose harness takes a prompt from Meridian at the cache warning: the state
    reminder, and keepwarm pings. Sensors without it get neither.

    ``stop_offered`` says the prompt may end with ``stop-waiting`` (keepwarm is on). Returns
    a ``SendOutcome``: a prompt the harness could not deliver (no way to wake the session)
    spends no keepwarm slot and reports why. ``expires_at`` is the epoch millisecond the cache
    goes cold: a prompt still undelivered then is worth nothing and the harness drops it.
    A reminder can offer compaction only with at least ``compact_min_tokens`` of known context.
    """

    async def send(
        self,
        kind: Literal["reminder", "ping"],
        *,
        stop_offered: bool,
        expires_at: int,
        compact_min_tokens: int,
    ) -> SendOutcome: ...

    async def end_waiting(
        self, reason: str, *, last_turn_id: str | None, notice_offset: int | None = None
    ) -> None:
        """Tell the idle conversation why Meridian stopped keeping its cache warm.

        The open stretch last saw ``last_turn_id``; a newer user turn must not get this notice.
        """
        ...


@dataclass(frozen=True)
class CompactionOutcome:
    skip_reason: str | None = None
    # A submitted /compact is not a user return. Start the notice's return check after it.
    notice_offset: int | None = None
    draft_note: str = ""
    draft_error: str | None = None


@runtime_checkable
class CompactSink(Protocol):
    """A prompt sink that can compact its own main conversation while idle."""

    async def compact(self, *, expires_at: int | None) -> CompactionOutcome:
        """Compact before the deadline (epoch ms); None as a deadline means it is unknown."""
        ...


@dataclass(frozen=True)
class CacheTtl:
    """A cache lifetime and whether it is a heuristic rather than a known TTL."""

    seconds: int
    estimated: bool


class DetectIdleTtl(Protocol):
    """Resolve one harness session's prompt-cache lifetime and confidence."""

    def __call__(
        self,
        *,
        session_id: str,
        native_store: Path | None,
        provider: str | None,
        env: Mapping[str, str],
    ) -> CacheTtl | None: ...


__all__ = [
    "BackgroundTask",
    "CacheTtl",
    "CompactSink",
    "CompactionOutcome",
    "DetectIdleTtl",
    "IdleEvent",
    "IdleSensor",
    "IdleSensorContext",
    "NativeIdleHook",
    "PinnedIdleSession",
    "PromptSink",
    "SendOutcome",
    "SidecarContext",
]
