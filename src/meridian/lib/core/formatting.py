"""Shared text formatting primitives.

Centralizes column alignment and key-value rendering so that all
format_text() implementations produce consistent output.

This module lives in lib/core so it can be used by lib-layer result
models without reaching up into the CLI layer.
"""

import shutil
import sys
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


def tabular(
    rows: list[list[str]], sep: str = "  ", *, free_text: tuple[int, ...] = (), indent: str = ""
) -> str:
    """Align columns, fitting only free-text columns to stdout when it is a terminal.

    IDs, paths and fixed fields must not be listed in ``free_text``. Indentation
    counts toward the terminal width; redirected output keeps full text.

    >>> tabular([["r1", "done", "5.0s"], ["r20", "failed", "21.6s"]])
    'r1   done    5.0s\\nr20  failed  21.6s'
    """
    if not rows:
        return ""
    terminal = sys.stdout.isatty()
    measure = len
    if terminal:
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
    if terminal and free_text:
        available = (
            shutil.get_terminal_size().columns
            - measure(indent)
            - measure(sep) * (col_count - 1)
            - sum(width for col, width in enumerate(col_widths) if col not in free_text)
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
