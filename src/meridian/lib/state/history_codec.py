"""Canonical timestamp helpers shared by history indexing."""

from __future__ import annotations

from datetime import UTC, datetime
from typing import TYPE_CHECKING

from meridian.lib.state.spawn.model import SpawnRecord

if TYPE_CHECKING:
    from meridian.lib.state.session_store import SessionRecord


def canonical_time(value: str) -> str:
    return (
        datetime.fromisoformat(value).astimezone(UTC).isoformat(timespec="microseconds")
        if value
        else ""
    )


def last_activity(state: SpawnRecord, session: SessionRecord | None, transcript_stamp: str) -> str:
    values = [
        state.started_at or "",
        state.terminal.finished_at if state.terminal else "",
        transcript_stamp,
    ]
    if session is not None:
        values.extend((session.started_at, session.stopped_at or ""))
    return max(canonical_time(value) for value in values)
