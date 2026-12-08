"""Width-aware prompt_toolkit formatted text for each browse view (pure functions)."""

from __future__ import annotations

import os
from datetime import datetime
from typing import TYPE_CHECKING, NamedTuple

from prompt_toolkit.utils import get_cwidth

from meridian.cli.browse.model import (
    SORTS,
    STATUSES,
    DetailState,
    LineageNode,
    LineageState,
    ListState,
)
from meridian.cli.browse.text import cell
from meridian.lib.core.formatting import clip, relative_time
from meridian.lib.ops.session_list import SessionListRow
from meridian.lib.platform.mux import attach_command

if TYPE_CHECKING:
    from prompt_toolkit.formatted_text import StyleAndTextTuples

_AGE_WIDTH = 4
_GAP = "  "
LIST_HEADER_HEIGHT = 3


def _age(row: SessionListRow) -> str:
    return relative_time(row.last_turn_at or row.activity_at).removesuffix(" ago")


def _status_glyph(row: SessionListRow) -> tuple[str, str]:
    if row.stale:
        return "⚠", "class:stale"
    return " ", ""


def _enter_hint(row: SessionListRow | None) -> str:
    if row is None or row.reentry.kind == "blocked":
        return ""
    return f"enter {row.reentry.kind}  "


def _start_hint(row: SessionListRow | None, key: str) -> str:
    if row is None or row.start_from.kind == "blocked":
        return ""
    return f"{key} start from  "


def start_prompt_footer(chat_id: str, text: str, width: int) -> StyleAndTextTuples:
    """One-line prompt for a fresh session reading ``chat_id``; the typed tail stays visible."""
    label = f"start from {chat_id}: "
    tail = "  enter start  esc cancel"
    room = max(1, width - get_cwidth(label) - get_cwidth(tail) - 1)
    kept: list[str] = []
    for character in reversed(text):
        room -= get_cwidth(character)
        if room < 0:
            break
        kept.append(character)
    shown = "".join(reversed(kept))
    return [("class:label", label), ("", shown + "█"), ("class:hint", tail)]


def _lines(lines: list[StyleAndTextTuples]) -> StyleAndTextTuples:
    out: StyleAndTextTuples = []
    for index, line in enumerate(lines):
        if index:
            out.append(("", "\n"))
        out.extend(line)
    return out


def _title(value: str) -> str:
    return value.capitalize()


def _choice(options: tuple[str, ...], current: str, focused: bool) -> StyleAndTextTuples:
    out: StyleAndTextTuples = []
    for option in options:
        selected = option == current
        style = "class:choice-focus" if selected and focused else "bold" if selected else ""
        out += [(style, f"[{_title(option)}]" if selected else _title(option)), ("", " ")]
    return out


class _Layout(NamedTuple):
    term: int
    agent: int  # 0 when the AGENT column is dropped
    with_model: bool
    work: int  # WORK is last and takes whatever width remains


_WORK_MIN = 6


def _fit(rows: tuple[SessionListRow, ...], budget: int) -> _Layout:
    """Lay out TERM, AGENT, IDLE and WORK in ``budget`` columns.

    Narrow terminals shrink WORK first, then drop the ``(model)`` part, then AGENT.
    """

    def natural(values: list[str], low: int, high: int) -> int:
        return max(low, min(high, max([0, *map(len, values)])))

    term = natural([r.term_label for r in rows], 4, 20)
    full = natural([r.agent_label() for r in rows], 5, 34)
    short = natural([r.agent_label(with_model=False) for r in rows], 5, 20)

    def used(term: int, agent: int) -> int:
        return term + len(_GAP) + (agent + len(_GAP) if agent else 0) + _AGE_WIDTH + len(_GAP)

    for agent, with_model in ((full, True), (short, False)):
        if budget - used(term, agent) >= _WORK_MIN:
            return _Layout(term, agent, with_model, budget - used(term, agent))
    term = max(4, term - max(0, _WORK_MIN - (budget - used(term, 0))))
    return _Layout(term, 0, False, max(0, budget - used(term, 0)))


def _cells(row: SessionListRow, layout: _Layout) -> str:

    parts = [cell(row.term_label, layout.term)]
    if layout.agent:
        parts.append(cell(row.agent_label(with_model=layout.with_model), layout.agent))
    parts.append(cell(_age(row), _AGE_WIDTH, right=True))
    parts.append(clip(row.work_label, layout.work))
    return _GAP.join(parts)


def _cell_headers(layout: _Layout) -> str:
    parts = [cell("TERM", layout.term)]
    if layout.agent:
        parts.append(cell("AGENT", layout.agent))
    parts.append(cell("IDLE", _AGE_WIDTH, right=True))
    parts.append(clip("WORK", layout.work))
    return _GAP.join(parts)


def list_header(state: ListState, width: int) -> StyleAndTextTuples:
    count = "" if state.pending else f"{len(state.visible_rows)} of {state.listing.total_count}"
    narrow = width < 56  # drop padding so both controls still fit at 50 columns
    left: StyleAndTextTuples = [("", "Status: " if narrow else " Status: ")]
    left += _choice(STATUSES, state.status, state.focus == "status")
    left += [("", "Sort: " if narrow else " Sort: ")]
    left += _choice(SORTS, state.sort, state.focus == "sort")
    used = sum(len(fragment[1]) for fragment in left)
    status_line: StyleAndTextTuples = list(left)
    if count and width - used >= len(count) + 2:
        status_line.append(("", " " * (width - used - len(count) - 1)))
        status_line.append(("class:hint", count))

    if state.search_mode == "off":
        if state.filter_text:
            search: StyleAndTextTuples = [("bold", f"> {clip(state.filter_text, width - 2)}")]
        else:
            search = [("class:hint", "> type to search")]
    else:
        label = f"/ {state.search_query}"
        if state.search_mode == "running":
            label += f"   scanned {state.search_scanned}/{state.search_total}"
        elif state.search_mode == "results":
            label += f"   {len(state.search_matches)} of {state.search_total} match"
            if state.search_unavailable:
                label += f", {state.search_unavailable} unavailable"
        search = [("bold", clip(label, width))]

    column_line = "    " + _cell_headers(_fit(state.visible_rows, width - 4))
    return _lines([status_line, search, [("class:columns", clip(column_line, width))]])


def list_body(state: ListState, width: int) -> StyleAndTextTuples:
    rows = state.visible_rows
    if state.loading:
        return [("class:hint", "  loading…")]
    if not rows:
        filtered = state.filter_text or state.search_mode == "results"
        empty = "no archived sessions" if state.status == "archived" else "no primary sessions"
        return [("class:hint", "  no matches" if filtered else f"  {empty}")]
    layout = _fit(rows, width - 4)
    out: StyleAndTextTuples = []
    for index, row in enumerate(rows):
        selected = index == state.highlight
        base = "class:selected" if selected else ""
        if selected:
            out.append(("[SetCursorPosition]", ""))
        glyph, glyph_style = _status_glyph(row)
        text = _cells(row, layout)
        out.append((base, "▸ " if selected else "  "))
        out.append((f"{base} {glyph_style}".strip(), glyph))
        out.append((base, f" {text}".ljust(max(0, width - 3))))
        if index < len(rows) - 1:
            out.append(("", "\n"))
    return out


def list_footer(state: ListState, width: int) -> StyleAndTextTuples:
    if state.message:
        return [("class:error", clip(state.message, width))]
    if state.search_mode == "input":
        hint = "enter search transcripts  esc cancel"
    elif state.search_mode != "off":
        hint = f"{_enter_hint(state.highlighted)}space view  esc back"
    elif state.focus is not None:
        hint = "←/→ change  tab next  esc done"
    else:
        lineage = "ctrl-l" if state.filter_text else "l"  # `l` is text once a filter has begun
        enter = _enter_hint(state.highlighted)
        start = _start_hint(state.highlighted, "ctrl-n" if state.filter_text else "n")
        hint = f"{enter}{start}space view  {lineage} lineage  tab filters  / transcripts  esc quit"
    return [("class:hint", clip(hint, width))]


def _stamp(iso: str) -> str:
    try:
        local = datetime.fromisoformat(iso.replace("Z", "+00:00")).astimezone()
    except ValueError:
        return iso or "-"
    return f"{local:%Y-%m-%d %H:%M} ({relative_time(iso)})"


_ATTACH_LABEL = " attach "


def _attach_lines(state: DetailState, width: int) -> list[StyleAndTextTuples]:
    """The attach command whole, wrapped rather than clipped so it can be copied."""

    term = state.row.mux_terminal if state.row is not None else None
    command = (attach_command(term, os.environ) if term is not None else None) or "-"
    # Continuation rows start at column 0: an indent would put spaces inside the
    # copied command.
    first = max(1, width - len(_ATTACH_LABEL))
    rest = command[first:]
    lines: list[StyleAndTextTuples] = [[("class:label", _ATTACH_LABEL), ("", command[:first])]]
    step = max(1, width)
    for at in range(0, len(rest), step):
        lines.append([("", rest[at : at + step])])
    return lines


def detail_header_height(state: DetailState, width: int) -> int:
    return 5 + len(_attach_lines(state, width))


def detail_header(state: DetailState, width: int) -> StyleAndTextTuples:
    row = state.row
    harness = row.harness if row is not None else ""
    work = (row.work_label if row else None) or "-"
    agent = (row.agent if row else "") or "-"
    model = state.model or (row.model if row else "") or "-"
    created = _stamp(row.created_at) if row is not None and row.created_at else "-"
    last = relative_time(row.last_turn_at or row.activity_at) if row is not None else "-"
    window = state.window
    shown = (
        f" entries {window.lo + 1}-{window.hi} of {window.total}"
        if window is not None and window.entries
        else ""
    )

    def pair(*items: tuple[str, str]) -> StyleAndTextTuples:
        out: StyleAndTextTuples = []
        for label, value in items:
            out += [("class:label", f" {label} "), ("", value + " ")]
        return out

    lines: list[StyleAndTextTuples] = [
        [("bold", f" {state.chat_id}"), ("", f"  {harness}")],
        pair(("term", (row.term_label if row else "") or "-"), ("work", work)),
        *_attach_lines(state, width),
        pair(("agent", agent), ("model", model)),
        pair(("created", created), ("last turn", last)),
        [("class:hint", clip(f"──{shown} ".ljust(width, "─"), width))],
    ]
    return _lines(lines)


def detail_body(state: DetailState, width: int, height: int) -> StyleAndTextTuples:
    if state.error:
        return [("class:error", f" {clip(state.error, width - 2)}")]
    if state.window is None:
        return [("class:hint", " loading transcript…")]
    lines = state.lines(width)
    if not lines:
        return [("class:hint", " no transcript entries")]
    first = state.first_line(width, height)
    visible = lines[first : first + height]
    blank: StyleAndTextTuples = [("", "")]
    padded: list[StyleAndTextTuples] = [blank] * (height - len(visible))
    for style, text in visible:
        padded.append([(style, text)])
    return _lines(padded)


def detail_footer(state: DetailState, width: int) -> StyleAndTextTuples:
    if state.message:
        return [("class:error", clip(state.message, width))]
    enter, start = _enter_hint(state.row), _start_hint(state.row, "n")
    hint = f"↑/↓ pgup/pgdn home/end scroll  {enter}{start}l lineage  esc back"
    return [("class:hint", clip(hint, width))]


_EDGE_WIDTH = 4


def _lineage_layout(nodes: tuple[LineageNode, ...], width: int) -> tuple[int, _Layout]:

    rows = tuple(n.row for n in nodes if n.row is not None)
    tree = max([len("CHAT"), *(len(n.prefix) + len(n.chat_id) for n in nodes)])
    # leading column, gutter, then CHAT and EDGE with their gaps
    prefix = 4 + tree + len(_GAP) + _EDGE_WIDTH + len(_GAP)
    return tree, _fit(rows, width - prefix)


def lineage_header(state: LineageState, width: int) -> StyleAndTextTuples:
    columns: StyleAndTextTuples = []
    if state.nodes:
        tree, layout = _lineage_layout(state.nodes, width)
        text = _GAP.join(
            ["    " + cell("CHAT", tree), cell("EDGE", _EDGE_WIDTH), _cell_headers(layout)]
        )
        columns = [("class:columns", clip(text, width))]
    return _lines(
        [
            [("bold", clip(f" Lineage of {state.origin}", width))],
            [("class:hint", clip(" forks and --from sources, ancestors first", width))],
            columns,
        ]
    )


def lineage_body(state: LineageState, width: int) -> StyleAndTextTuples:
    if state.error:
        return [("class:error", f" {clip(state.error, width - 2)}")]
    if state.nodes is None:
        return [("class:hint", " loading lineage…")]
    tree, layout = _lineage_layout(state.nodes, width)
    out: StyleAndTextTuples = []
    for index, node in enumerate(state.nodes):
        selected = index == state.cursor
        base = "class:selected" if selected else ""
        if selected:
            out.append(("[SetCursorPosition]", ""))
        row = node.row
        glyph, glyph_style = _status_glyph(row) if row is not None else (" ", "")
        label = cell(node.prefix + node.chat_id, tree)
        edge = cell(node.kind, _EDGE_WIDTH)
        rest = "(not in this project's index)" if row is None else _cells(row, layout)
        weight = "bold" if node.chat_id == state.origin else ""
        out.append((base, "▸ " if selected else "  "))
        out.append((f"{base} {glyph_style}".strip(), glyph))
        text = f" {label}{_GAP}{edge}{_GAP}{rest}"
        out.append((f"{base} {weight}".strip(), clip(text, width - 3).ljust(width - 3)))
        if index < len(state.nodes) - 1:
            out.append(("", "\n"))
    return out


def lineage_footer(state: LineageState, width: int) -> StyleAndTextTuples:
    return [("class:hint", clip("↑/↓ move  enter open detail  esc back", width))]
