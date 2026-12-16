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
    skip_first_at_tail: bool = False,
    hide_first_nav: bool = False,
    default_count: int | None = DEFAULT_PAGE_ENTRIES,
) -> PageWindow[_T]:
    """Select a contiguous window of ``elements`` in key order.

    When ``budget`` and ``byte_size`` are given, stops adding elements once the next one
    would push the page over ``budget``, always taking at least one element even if it alone
    exceeds ``budget``. One pager serves turns on default/``--user`` pages, items across turns
    on ``--tools``/``--raw``, and items inside ``--expand N``.
    """
    if not elements:
        return PageWindow((), None, None, None)
    if request.full:
        return PageWindow(tuple(elements), None, None, None)

    keys = [key(el) for el in elements]
    use_budget = budget is not None and byte_size is not None
    first_nav = 1 if hide_first_nav else 0

    def prev_el(lo_idx: int) -> _T | None:
        return elements[lo_idx - 1] if lo_idx > first_nav else None

    def next_el(hi_idx: int) -> _T | None:
        return elements[hi_idx] if hi_idx < len(elements) else None

    def measure(idx: int) -> int:
        assert byte_size is not None
        return byte_size(elements[idx])

    if request.tail is not None:
        max_count: int | None = request.tail
    elif request.limit is not None:
        max_count = request.limit
    elif request.around_key is not None:
        max_count = DEFAULT_PAGE_ENTRIES
    else:
        max_count = default_count

    if request.around_key is not None:
        center = min(bisect_left(keys, request.around_key), len(elements) - 1)
        lo = center
        hi = center + 1
        used = measure(center) if use_budget else 0
        left_blocked = False
        right_blocked = False
        while max_count is None or (hi - lo) < max_count:
            progressed = False
            if lo > 0 and not left_blocked:
                size = measure(lo - 1) if use_budget else 0
                if not use_budget or used + size <= (budget or 0):
                    lo -= 1
                    used += size
                    progressed = True
                else:
                    left_blocked = True
            if (
                (max_count is None or (hi - lo) < max_count)
                and hi < len(elements)
                and not right_blocked
            ):
                size = measure(hi) if use_budget else 0
                if not use_budget or used + size <= (budget or 0):
                    hi += 1
                    used += size
                    progressed = True
                else:
                    right_blocked = True
            if not progressed:
                break
        return PageWindow(
            elements=tuple(elements[lo:hi]),
            focus=elements[center],
            previous=prev_el(lo),
            next=next_el(hi),
        )

    if request.from_key is not None:
        start = bisect_left(keys, request.from_key)
        hard_end = (
            bisect_left(keys, request.before_key)
            if request.before_key is not None
            else len(elements)
        )
        if start >= hard_end:
            return PageWindow((), None, prev_el(start), next_el(hard_end))
        effective_max = None if request.before_key is not None else max_count
        end = start
        used = 0
        while end < hard_end:
            size = measure(end) if use_budget else 0
            if end > start:
                if effective_max is not None and (end - start) >= effective_max:
                    break
                if use_budget and used + size > (budget or 0):
                    break
            used += size
            end += 1
        return PageWindow(
            elements=tuple(elements[start:end]),
            focus=elements[start],
            previous=prev_el(start),
            next=next_el(end),
            stopped_before_bound=request.before_key is not None and end < hard_end,
        )

    if request.before_key is not None:
        end = bisect_left(keys, request.before_key)
        if end <= 0:
            return PageWindow((), None, None, elements[0])
        start = end
        used = 0
        while start > 0:
            size = measure(start - 1) if use_budget else 0
            if start < end:
                if max_count is not None and (end - start) >= max_count:
                    break
                if use_budget and used + size > (budget or 0):
                    break
            used += size
            start -= 1
        return PageWindow(
            elements=tuple(elements[start:end]),
            focus=elements[end - 1],
            previous=prev_el(start),
            next=next_el(end),
        )

    # Default / --tail: newest elements back to max_count while fitting budget.
    top = 1 if (skip_first_at_tail and len(elements) > 1) else 0
    end = len(elements)
    if top >= end:
        return PageWindow((), None, None, None)
    start = end
    used = 0
    while start > top:
        size = measure(start - 1) if use_budget else 0
        if start < end:
            if max_count is not None and (end - start) >= max_count:
                break
            if use_budget and used + size > (budget or 0):
                break
        used += size
        start -= 1
    return PageWindow(
        elements=tuple(elements[start:end]),
        focus=elements[end - 1],
        previous=prev_el(start),
        next=None,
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
