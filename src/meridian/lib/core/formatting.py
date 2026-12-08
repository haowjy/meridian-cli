"""Shared text formatting primitives.

Centralizes column alignment and key-value rendering so that all
format_text() implementations produce consistent output.

This module lives in lib/core so it can be used by lib-layer result
models without reaching up into the CLI layer.
"""

from collections.abc import Generator
from contextlib import contextmanager
from contextvars import ContextVar
from datetime import UTC, datetime


def clip(value: str, width: int) -> str:
    from prompt_toolkit.utils import get_cwidth

    if width <= 0:
        return ""
    if get_cwidth(value) <= width:
        return value
    if width == 1:
        return "…"
    target = width - 1
    clipped: list[str] = []
    used = 0
    for character in value:
        character_width = get_cwidth(character)
        if used + character_width > target:
            break
        clipped.append(character)
        used += character_width
    return "".join(clipped).rstrip() + "…"


# Clipping free text narrower than this hides what it says; a droppable column goes first.
_FREE_TEXT_FLOOR = 20

_FIT_WIDTH: ContextVar[int | None] = ContextVar("_FIT_WIDTH", default=None)


@contextmanager
def fit_tables_to(width: int | None) -> Generator[None]:
    """Fit every table rendered in this scope to ``width`` columns; ``None`` keeps full text.

    The CLI sets the terminal width (80 columns when there is none) for human-mode text
    output. Agent mode, JSON output and a library caller get every column whole.
    """

    token = _FIT_WIDTH.set(width)
    try:
        yield
    finally:
        _FIT_WIDTH.reset(token)


def fit_width() -> int | None:
    return _FIT_WIDTH.get()


def tabular(
    rows: list[list[str]],
    sep: str = "  ",
    *,
    free_text: tuple[int, ...] = (),
    drop: tuple[int, ...] = (),
    header: bool = False,
    indent: str = "",
) -> str:
    """Align columns; inside ``fit_tables_to(width)``, fit each row to that width.

    Fitting first drops the ``drop`` columns with nothing in them (every cell ``-`` or
    empty, the header row aside) until the row fits unclipped, then drops the others,
    least valuable first, until the rest fit with every free-text column at least
    ``_FREE_TEXT_FLOOR`` wide. The free-text columns then clip into the width that is left.
    IDs, paths and fixed fields must not be listed in ``free_text``. Indentation counts
    toward the width; outside a fit scope every column keeps its full text.

    >>> tabular([["r1", "done", "5.0s"], ["r20", "failed", "21.6s"]])
    'r1   done    5.0s\\nr20  failed  21.6s'
    """
    if not rows:
        return ""
    width = fit_width()
    measure = len
    if width is not None:
        from prompt_toolkit.utils import get_cwidth

        measure = get_cwidth
        rows = [
            [" ".join(cell.split()) if col in free_text else cell for col, cell in enumerate(row)]
            for row in rows
        ]
    col_count = max(len(row) for row in rows)
    col_widths = [
        max((measure(row[col]) if col < len(row) else 0) for row in rows)
        for col in range(col_count)
    ]
    if width is not None and drop:
        body = rows[1:] if header else rows

        def needed(cols: list[int], floor: int | None) -> int:
            return (
                measure(indent)
                + measure(sep) * (len(cols) - 1)
                + sum(
                    min(col_widths[col], floor)
                    if floor is not None and col in free_text
                    else col_widths[col]
                    for col in cols
                )
            )

        def empty(col: int) -> bool:
            return all(col >= len(row) or row[col].strip() in ("", "-") for row in body)

        kept = list(range(col_count))
        # An empty column goes before any free text clips; a column with content only
        # when free text would otherwise fall below the floor.
        for col in [col for col in drop if empty(col)]:
            if needed(kept, None) <= width:
                break
            kept.remove(col)
        for col in [col for col in drop if not empty(col)]:
            if needed(kept, _FREE_TEXT_FLOOR) <= width:
                break
            kept.remove(col)
        if len(kept) < col_count:
            rows = [[row[col] for col in kept if col < len(row)] for row in rows]
            free_text = tuple(index for index, col in enumerate(kept) if col in free_text)
            col_widths = [col_widths[col] for col in kept]
            col_count = len(kept)
    if width is not None and free_text:
        available = (
            width
            - measure(indent)
            - measure(sep) * (col_count - 1)
            - sum(w for col, w in enumerate(col_widths) if col not in free_text)
        )
        flexible = sorted(free_text, key=lambda col: col_widths[col])
        for index, col in enumerate(flexible):
            col_widths[col] = min(col_widths[col], max(1, available // (len(flexible) - index)))
            available -= col_widths[col]
        rows = [
            [
                clip(cell, col_widths[col]) if col in free_text else cell
                for col, cell in enumerate(row)
            ]
            for row in rows
        ]
    lines: list[str] = []
    for row in rows:
        cells: list[str] = []
        for col in range(col_count):
            cell = row[col] if col < len(row) else ""
            cells.append(cell + " " * (col_widths[col] - measure(cell)))
        lines.append(indent + sep.join(cells).rstrip())
    return "\n".join(lines)


def kv_block(pairs: list[tuple[str, str | None]]) -> str:
    """Render key: value pairs, skipping None values.

    >>> kv_block([("Spawn", "r1"), ("Status", "done"), ("Cost", None)])
    'Spawn: r1\\nStatus: done'
    """
    return "\n".join(f"{k}: {v}" for k, v in pairs if v is not None)


def relative_time(iso_str: str) -> str:

    try:
        normalized = iso_str.strip()
        if normalized.endswith("Z"):
            normalized = normalized[:-1] + "+00:00"
        parsed = datetime.fromisoformat(normalized)
        if parsed.tzinfo is None:
            parsed = parsed.replace(tzinfo=UTC)
        delta = max(0, int((datetime.now(UTC) - parsed).total_seconds()))
    except (AttributeError, TypeError, ValueError):
        return iso_str

    if delta < 60:
        return f"{delta}s ago"
    minutes = delta // 60
    if minutes < 60:
        return f"{minutes}m ago"
    hours = minutes // 60
    if hours < 24:
        return f"{hours}h ago"
    return f"{hours // 24}d ago"
