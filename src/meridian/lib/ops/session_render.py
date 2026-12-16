"""Choosing which turns or items a ``session log`` page holds, within a byte budget."""

from __future__ import annotations

from bisect import bisect_left
from collections.abc import Callable, Sequence
from typing import Generic, NamedTuple, TypeVar

DEFAULT_PAGE_ENTRIES = 8
PAGE_BUDGET = 8000

_T = TypeVar("_T")
_K = TypeVar("_K", int, tuple[int, int])


class WindowRequest(NamedTuple, Generic[_K]):
    """Session-wide positions; at most one of the windows the CLI validated."""

    full: bool = False
    tail: int | None = None
    from_key: _K | None = None
    before_key: _K | None = None
    around_key: _K | None = None
    limit: int | None = None

    @property
    def positioned(self) -> bool:
        return any(key is not None for key in (self.from_key, self.before_key, self.around_key))

    @property
    def size(self) -> int:
        """Maximum turns/items the page holds: what ``Earlier:`` and ``Later:`` page by."""
        if self.tail is not None:
            return self.tail
        if self.limit is not None:
            return self.limit
        return DEFAULT_PAGE_ENTRIES


class PageWindow(NamedTuple, Generic[_T]):
    elements: tuple[_T, ...]
    # The turn/item the reader asked for; None on a full or empty page.
    focus: _T | None
    # Exact first dropped unit on each side, or None when at the edge.
    previous: _T | None
    next: _T | None
    # True when a bounded from_key + before_key request stopped early before reaching before_key.
    stopped_before_bound: bool = False


def select_page_window(
    elements: Sequence[_T],
    request: WindowRequest[_K],
    *,
    key: Callable[[_T], _K],
    byte_size: Callable[[_T], int] | None = None,
    budget: int | None = None,
    default_count: int | None = DEFAULT_PAGE_ENTRIES,
    newest_floor: _K | None = None,
) -> PageWindow[_T]:
    """Select a contiguous window of ``elements`` in key order.

    When ``budget`` and ``byte_size`` are given, stops adding elements once the next one
    would push the page over ``budget``, always taking at least one element even if it alone
    exceeds ``budget``. One pager serves turns on default/``--user`` pages, items across turns
    on ``--tools``/``--raw``, and items inside ``--expand N``. The newest page (no position)
    doesn't grow below ``newest_floor`` unless nothing else is left; ``Earlier:`` still
    reaches what lies below it.
    """
    if not elements:
        return PageWindow((), None, None, None)
    if request.full:
        return PageWindow(tuple(elements), None, None, None)

    keys = [key(el) for el in elements]
    use_budget = budget is not None and byte_size is not None

    def prev_el(lo_idx: int) -> _T | None:
        return elements[lo_idx - 1] if lo_idx > 0 else None

    def next_el(hi_idx: int) -> _T | None:
        return elements[hi_idx] if hi_idx < len(elements) else None

    def size_of(idx: int) -> int:
        if not use_budget:
            return 0
        assert byte_size is not None
        return byte_size(elements[idx])

    def fits(used: int, size: int) -> bool:
        return not use_budget or used + size <= (budget or 0)

    if request.tail is not None:
        max_count: int | None = request.tail
    elif request.limit is not None:
        max_count = request.limit
    elif request.around_key is not None:
        max_count = DEFAULT_PAGE_ENTRIES
    else:
        max_count = default_count

    bound_end: int | None = None
    if request.around_key is not None:
        focus = min(bisect_left(keys, request.around_key), len(elements) - 1)
        min_lo, max_hi, limit = 0, len(elements), max_count
    elif request.from_key is not None:
        start = bisect_left(keys, request.from_key)
        hard_end = (
            bisect_left(keys, request.before_key)
            if request.before_key is not None
            else len(elements)
        )
        if start >= hard_end:
            return PageWindow((), None, prev_el(start), next_el(hard_end))
        focus = start
        min_lo, max_hi = start, hard_end
        limit = None if request.before_key is not None else max_count
        if request.before_key is not None:
            bound_end = hard_end
    else:
        # --before K, or newest elements (before the end of the sequence).
        end = (
            bisect_left(keys, request.before_key)
            if request.before_key is not None
            else len(elements)
        )
        if end <= 0:
            return PageWindow((), None, None, next_el(end))
        focus = end - 1
        min_lo = 0
        if request.before_key is None and newest_floor is not None:
            min_lo = min(bisect_left(keys, newest_floor), focus)
        max_hi, limit = end, max_count

    lo = focus
    hi = focus + 1
    used = size_of(focus)
    left_blocked = False
    right_blocked = False
    while limit is None or (hi - lo) < limit:
        progressed = False
        if lo > min_lo and not left_blocked:
            size = size_of(lo - 1)
            if fits(used, size):
                lo -= 1
                used += size
                progressed = True
            else:
                left_blocked = True
        if (limit is None or (hi - lo) < limit) and hi < max_hi and not right_blocked:
            size = size_of(hi)
            if fits(used, size):
                hi += 1
                used += size
                progressed = True
            else:
                right_blocked = True
        if not progressed:
            break

    return PageWindow(
        elements=tuple(elements[lo:hi]),
        focus=elements[focus],
        previous=prev_el(lo),
        next=next_el(hi),
        stopped_before_bound=bound_end is not None and hi < bound_end,
    )


def showing_range(first: int | str, last: int | str, *, prefix: str = "") -> str:
    return f"{prefix}{first}-{prefix}{last}"


__all__ = [
    "DEFAULT_PAGE_ENTRIES",
    "PAGE_BUDGET",
    "PageWindow",
    "WindowRequest",
    "select_page_window",
    "showing_range",
]
