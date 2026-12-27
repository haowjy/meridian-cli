"""The words and labels every spawn table shares: agent, duration, a live primary's state."""

from __future__ import annotations

from datetime import datetime
from typing import TYPE_CHECKING, Literal

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import is_active_spawn_status

if TYPE_CHECKING:
    from meridian.lib.ops.spawn.models import SpawnListEntry
    from meridian.lib.state.spawn_store import SpawnRecord


def agent_label(entry: SpawnListEntry) -> str:
    if entry.agent and entry.model:
        return f"{entry.agent} ({entry.model})"
    return entry.agent or entry.model or "-"


def _age(since: str, now: datetime) -> str:
    start = datetime.fromisoformat(since.replace("Z", "+00:00"))
    seconds = max(0, int((now - start).total_seconds()))
    if seconds < 60:
        return f"{seconds}s"
    if seconds < 3600:
        return f"{seconds // 60}m"
    if seconds < 86400:
        return f"{seconds // 3600}h"
    return f"{seconds // 86400}d"


_ACTIVITY = {
    "unknown": "running",
    "turn_active": "working",
    "waiting": "waiting on you",
    "starting": "starting",
    "finalizing": "stopping",
}


PrimaryState = Literal["waiting", "working", "idle"]


class PrimaryStatus(BaseModel):
    """What a live primary is doing, decided once for `meridian live`, `spawn list` and the
    dashboard."""

    model_config = ConfigDict(frozen=True)

    state: PrimaryState
    """Its own turn: ``working`` is mid-turn (or a harness that reports no turn edges);
    spawns running under an idle primary leave it ``idle``."""
    warm: bool
    """Idle, and a message still reaches its prompt cache."""
    reachable: bool
    """Whether `meridian message` can reach the session's control socket."""
    words: str


def primary_status(entry: SpawnListEntry, now: datetime) -> PrimaryStatus:
    primary = entry.primary
    assert primary is not None
    state: PrimaryState
    warm = False
    if entry.idle is not None:
        state, words = "idle", f"idle {_age(entry.idle.since, now)}"
        if entry.idle.warm_until is not None:
            warm = now < datetime.fromisoformat(entry.idle.warm_until.replace("Z", "+00:00"))
            words += " (warm)" if warm else " (COLD)"
    else:
        # A harness's `waiting` (a question, a permission prompt) is the only activity that
        # needs the person; `spawn_idle` reports no idle stretch for it.
        if entry.activity == "waiting":
            state = "waiting"
        elif entry.activity == "idle":
            state = "idle"
        else:
            state = "working"
        words = _ACTIVITY.get(entry.activity or "", entry.activity or "running")
    if primary.is_caller:
        words += " (you)"
    if not primary.reachable:
        words += ", no route"
    return PrimaryStatus(state=state, warm=warm, reachable=primary.reachable, words=words)


def duration_text(seconds: float | None) -> str:
    if seconds is None:
        return "-"
    total = int(seconds)
    hours, rest = divmod(total, 3600)
    minutes, secs = divmod(rest, 60)
    if hours:
        return f"{hours}h{minutes:02d}m"
    if minutes:
        return f"{minutes}m{secs:02d}s"
    return f"{secs}s"


def elapsed_secs(row: SpawnRecord, now: datetime) -> float | None:
    """How long a spawn ran, or has run so far."""

    finished = row.total_usage.duration_secs
    if finished is not None or not is_active_spawn_status(row.status):
        return finished
    try:
        started = datetime.fromisoformat(row.started_at or "")
    except ValueError:
        return None
    return max((now - started).total_seconds(), 0.0)
