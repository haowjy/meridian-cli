"""Canonical timestamp helpers shared by history indexing."""

from __future__ import annotations

from datetime import UTC, datetime


def canonical_time(value: str) -> str:
    return (
        datetime.fromisoformat(value).astimezone(UTC).isoformat(timespec="microseconds")
        if value
        else ""
    )
