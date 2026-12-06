"""Choosing which entries a ``session log`` page holds, and which one it is about."""

from __future__ import annotations

from bisect import bisect_left
from collections.abc import Sequence
from typing import TYPE_CHECKING, NamedTuple

if TYPE_CHECKING:
    # The CLI reads the defaults below for -h without loading the transcript readers.
    from meridian.lib.ops.session_transcript import AbsoluteTranscriptEntry

DEFAULT_PAGE_ENTRIES = 8
DEFAULT_AROUND_ENTRIES = 5


class WindowRequest(NamedTuple):
    """Session-wide positions; at most one of the windows the CLI validated."""

    full: bool = False
    tail: int | None = None
    from_ordinal: int | None = None
    before_ordinal: int | None = None
    around_ordinal: int | None = None
    limit: int | None = None

    @property
    def positioned(self) -> bool:
        return any(
            ordinal is not None
            for ordinal in (self.from_ordinal, self.before_ordinal, self.around_ordinal)
        )

    @property
    def size(self) -> int:
        """How many entries the page holds: what ``Earlier:`` and ``Later:`` page by."""
        if self.tail is not None:
            return self.tail
        if self.limit is not None:
            return self.limit
        if self.around_ordinal is not None and self.from_ordinal is None:
            return DEFAULT_AROUND_ENTRIES
        return DEFAULT_PAGE_ENTRIES


class SessionWindow(NamedTuple):
    entries: tuple[AbsoluteTranscriptEntry, ...]
    # The entry the reader asked for, which gets most of the page; None on a full page.
    focus: int | None
    has_previous: bool
    has_next: bool


def select_window(
    shown: Sequence[AbsoluteTranscriptEntry], request: WindowRequest
) -> SessionWindow:
    """A page of ``shown``, the entries this view shows, in ordinal order.

    A position on an entry the view hides lands on the first shown entry after it.
    """
    if request.full or not shown:
        return SessionWindow(tuple(shown), None, False, False)
    ordinals = [entry.ordinal for entry in shown]
    size = request.size
    if request.around_ordinal is not None:
        center = min(bisect_left(ordinals, request.around_ordinal), len(shown) - 1)
        start = max(center - (size - 1) // 2, 0)
        return _window(shown, start, start + size, focus=center)
    if request.from_ordinal is not None:
        start = bisect_left(ordinals, request.from_ordinal)
        end = (
            bisect_left(ordinals, request.before_ordinal)
            if request.before_ordinal is not None
            else start + size
        )
        return _window(shown, start, end, focus=start)
    if request.before_ordinal is not None:
        end = bisect_left(ordinals, request.before_ordinal)
        return _window(shown, max(end - size, 0), end, focus=end - 1)
    # The system prompt slot is never part of the conversation's end; a compaction is.
    conversation_start = 1 if ordinals[:1] == [0] else 0
    start = max(len(shown) - size, conversation_start)
    return _window(shown, start, len(shown), focus=len(shown) - 1, top=conversation_start)


def _window(
    shown: Sequence[AbsoluteTranscriptEntry], start: int, end: int, *, focus: int, top: int = 0
) -> SessionWindow:
    end = min(end, len(shown))
    if start >= end:
        return SessionWindow((), None, False, False)
    return SessionWindow(
        entries=tuple(shown[start:end]),
        focus=shown[focus].ordinal if start <= focus < end else None,
        has_previous=start > top,
        has_next=end < len(shown),
    )


def showing_window(entries: Sequence[AbsoluteTranscriptEntry]) -> str:
    return f"{entries[0].ordinal}-{entries[-1].ordinal}" if entries else "0-0"


__all__ = [
    "DEFAULT_AROUND_ENTRIES",
    "DEFAULT_PAGE_ENTRIES",
    "SessionWindow",
    "WindowRequest",
    "select_window",
    "showing_window",
]
