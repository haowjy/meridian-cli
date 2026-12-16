"""Choosing which turns or items a ``session log`` page holds, within a byte budget."""

from __future__ import annotations

from bisect import bisect_left
from collections.abc import Callable, Sequence
from typing import Generic, NamedTuple, TypeVar

DEFAULT_PAGE_ENTRIES = 8
DEFAULT_AROUND_ENTRIES = 5
PAGE_BUDGET = 8000

_T = TypeVar("_T")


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
        """Maximum turns/items the page holds: what ``Earlier:`` and ``Later:`` page by."""
        if self.tail is not None:
            return self.tail
        if self.limit is not None:
            return self.limit
        if self.around_ordinal is not None and self.from_ordinal is None:
            return DEFAULT_AROUND_ENTRIES
        return DEFAULT_PAGE_ENTRIES


class PageWindow(NamedTuple, Generic[_T]):
    elements: tuple[_T, ...]
    # The turn/item the reader asked for; None on a full page.
    focus: int | None
    has_previous: bool
    has_next: bool


def select_page_window(
    elements: Sequence[_T],
    request: WindowRequest,
    *,
    ordinal: Callable[[_T], int],
    byte_size: Callable[[_T], int] | None = None,
    budget: int | None = None,
    skip_zero_at_tail: bool = False,
    unbounded_count: bool = False,
) -> PageWindow[_T]:
    """Select a contiguous window of ``elements`` in ordinal order.

    When ``budget`` and ``byte_size`` are given, stops adding elements once the next one
    would push the page over ``budget``, always taking at least one element even if it alone
    exceeds ``budget``. One pager serves both turns on the default page and items inside
    ``--expand N``.
    """
    if not elements:
        return PageWindow((), None, False, False)
    if request.full:
        return PageWindow(tuple(elements), None, False, False)

    ordinals = [ordinal(el) for el in elements]
    use_budget = budget is not None and byte_size is not None

    def measure(idx: int) -> int:
        assert byte_size is not None
        return byte_size(elements[idx])

    explicit_count = (
        request.tail is not None or request.limit is not None or request.around_ordinal is not None
    )
    max_count: int | None = None if (unbounded_count and not explicit_count) else request.size

    if request.around_ordinal is not None:
        center = min(bisect_left(ordinals, request.around_ordinal), len(elements) - 1)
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
            focus=ordinals[center],
            has_previous=lo > 0,
            has_next=hi < len(elements),
        )

    if request.from_ordinal is not None:
        start = bisect_left(ordinals, request.from_ordinal)
        hard_end = (
            bisect_left(ordinals, request.before_ordinal)
            if request.before_ordinal is not None
            else len(elements)
        )
        if start >= hard_end:
            return PageWindow((), None, False, False)
        effective_max = None if request.before_ordinal is not None else max_count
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
            focus=ordinals[start],
            has_previous=start > 0,
            has_next=end < len(elements),
        )

    if request.before_ordinal is not None:
        end = bisect_left(ordinals, request.before_ordinal)
        if end <= 0:
            return PageWindow((), None, False, False)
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
            focus=ordinals[end - 1],
            has_previous=start > 0,
            has_next=end < len(elements),
        )

    # Default / --tail: newest elements back to max_count while fitting budget.
    top = 1 if (skip_zero_at_tail and ordinals[:1] == [0]) else 0
    end = len(elements)
    if top >= end:
        return PageWindow((), None, False, False)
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
        focus=ordinals[end - 1],
        has_previous=start > top,
        has_next=False,
    )


def showing_range(first: int, last: int, *, prefix: str = "") -> str:
    return f"{prefix}{first}-{prefix}{last}"


__all__ = [
    "DEFAULT_AROUND_ENTRIES",
    "DEFAULT_PAGE_ENTRIES",
    "PAGE_BUDGET",
    "PageWindow",
    "WindowRequest",
    "select_page_window",
    "showing_range",
]
