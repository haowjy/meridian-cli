from __future__ import annotations

from collections.abc import Callable, Sequence
from typing import Literal, NamedTuple, TypeVar

from pydantic import BaseModel, ConfigDict, PrivateAttr

from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.util import FormatContext
from meridian.lib.harness.transcript import INJECTED_ROLE, ToolCall
from meridian.lib.ops.session_log_render import (
    TOOL_LINE_MAX_CHARS,
    LogPage,
    readable_text,
    render_item_block,
    render_log_page,
    render_tool_line,
    render_turn_block,
)
from meridian.lib.ops.session_render import (
    DEFAULT_PAGE_ENTRIES,
    PAGE_BUDGET,
    PageWindow,
    WindowRequest,
    select_page_window,
    showing_range,
)
from meridian.lib.ops.session_transcript import (
    AbsoluteTranscriptEntry,
    AbsoluteTranscriptMessage,
    ParsedSessionTranscript,
    TranscriptItem,
    build_session_log_command,
    read_session_transcript,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn.model import SpawnRecord

_T = TypeVar("_T")
_K = TypeVar("_K", int, tuple[int, int])


class ToolCallSummary(NamedTuple):
    """Two-element wire shape for tool calls in JSON (never carries full ``ToolCall.input``)."""

    name: str
    body: str


class SessionLogInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str = ""
    # A segment to scope to (turn numbers stay session-wide).
    segment: str | None = None
    expand: str | None = None
    full: bool = False
    tools: bool = False
    user: bool = False
    raw: bool = False
    truncate: bool = True
    tail: int | None = None
    from_ordinal: int | str | None = None
    before_ordinal: int | str | None = None
    around_ordinal: int | str | None = None
    limit: int | None = None
    file_path: str | None = None
    project_root: str | None = None


class SessionLogEntryMessage(BaseModel):
    model_config = ConfigDict(frozen=True)

    segment_message: int
    role: str
    content: str
    tool_call: ToolCallSummary | None = None
    is_tool_result: bool = False


class SessionLogEntryItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    number: str
    role: str
    content: str
    tool_call: ToolCallSummary | None = None
    tool_input: str | None = None
    tool_result: str | None = None


class SessionLogEntry(BaseModel):
    model_config = ConfigDict(frozen=True)

    index: int
    segment: int
    segment_start_message: int
    segment_end_message: int
    role: str
    content: str
    items: tuple[SessionLogEntryItem, ...] = ()
    # Deprecated in 0.40, kept until 0.41: flat list of the turn's messages.
    messages: tuple[SessionLogEntryMessage, ...] = ()
    kind: Literal["setup", "interaction", "annotation"] = "interaction"


class SessionLogOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    session_id: str
    requested_ref: str | None = None
    source: str | None = None
    view_label: str | None = None
    spawn_agent: str | None = None
    spawn_status: str | None = None
    total_entries: int
    total_segments: int
    # The turn ordinals that start each segment after the first: each compaction's summary.
    compactions: tuple[int, ...] = ()
    segment_index: int | None = None
    segment_entries: int | None = None
    segment_label: str | None = None
    showing: str
    focus_index: int | None = None
    entries: tuple[SessionLogEntry, ...]
    previous_command: str | None = None
    next_command: str | None = None
    previous_segment_command: str | None = None
    next_segment_command: str | None = None
    report_command: str | None = None
    hints: tuple[str, ...] = ()
    truncate: bool = True
    _text: str | None = PrivateAttr(default=None)

    def with_page_text(self, text: str) -> SessionLogOutput:
        self._text = text
        return self

    @property
    def messages(self) -> tuple[SessionLogEntryMessage, ...]:
        return tuple(message for entry in self.entries for message in entry.messages)

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        if self._text is None:
            raise RuntimeError("Only select_session_log_window builds a text page.")
        return f"{self.view_label}\n{self._text}" if self.view_label else self._text


def _count(count: int, one: str, many: str) -> str:
    return f"{count} {one if count == 1 else many}"


def _format_key(key: int | tuple[int, int]) -> str:
    if isinstance(key, tuple):
        return f"{key[0]}.{key[1]}" if key[1] > 0 else str(key[0])
    return str(key)


def _parse_expand(value: str) -> tuple[int, int | None]:
    raw = value.strip()
    if "." in raw:
        parts = raw.split(".")
        if len(parts) != 2 or not parts[0].isdigit() or not parts[1].isdigit():
            raise ValueError("--expand takes a turn number (N) or an item (N.K).")
        return int(parts[0]), int(parts[1])
    if not raw.isdigit():
        raise ValueError("--expand takes a turn number (N) or an item (N.K).")
    return int(raw), None


def _parse_int_pos(value: int | str, flag: str, *, min_value: int, unit: str) -> int:
    if isinstance(value, bool):
        raise ValueError(f"{flag} takes a {unit} number, {min_value} or more.")
    if isinstance(value, int):
        parsed = value
    else:
        raw = value.strip()
        if not raw.isdigit():
            raise ValueError(f"{flag} takes a {unit} number, {min_value} or more.")
        parsed = int(raw)
    if parsed < min_value:
        raise ValueError(f"{flag} takes a {unit} number, {min_value} or more.")
    return parsed


def _parse_turn_pos(value: int | str, flag: str) -> int:
    return _parse_int_pos(value, flag, min_value=0, unit="turn")


def _parse_expand_item_pos(value: int | str, flag: str) -> int:
    return _parse_int_pos(value, flag, min_value=1, unit="item")


def _parse_item_stream_pos(value: int | str, flag: str) -> tuple[int, int]:
    err = f"{flag} takes a turn (N) or item (N.K), with N >= 0 and K >= 1."
    if isinstance(value, bool):
        raise ValueError(err)
    if isinstance(value, int):
        if value < 0:
            raise ValueError(err)
        return (value, 0)
    raw = value.strip()
    if "." in raw:
        parts = raw.split(".")
        if len(parts) != 2 or not parts[0].isdigit() or not parts[1].isdigit():
            raise ValueError(err)
        turn_n, item_k = int(parts[0]), int(parts[1])
        if item_k < 1:
            raise ValueError(err)
        return (turn_n, item_k)
    if not raw.isdigit():
        raise ValueError(err)
    return (int(raw), 0)


def _parse_window_request(
    payload: SessionLogInput,
    parse_pos: Callable[[int | str, str], _K],
    *,
    allow_full: bool = True,
) -> WindowRequest[_K]:
    return WindowRequest(
        full=payload.full if allow_full else False,
        tail=payload.tail,
        from_key=(
            parse_pos(payload.from_ordinal, "--from") if payload.from_ordinal is not None else None
        ),
        before_key=(
            parse_pos(payload.before_ordinal, "--before")
            if payload.before_ordinal is not None
            else None
        ),
        around_key=(
            parse_pos(payload.around_ordinal, "--around")
            if payload.around_ordinal is not None
            else None
        ),
        limit=payload.limit,
    )


def _validate_request_bounds(
    payload: SessionLogInput,
    request: WindowRequest[_K],
    *,
    unit: str,
) -> None:
    if payload.full and (
        request.positioned or payload.tail is not None or payload.limit is not None
    ):
        raise ValueError(
            "--full prints every turn; drop --tail, --limit, --from, --before and --around."
        )
    if payload.tail is not None and payload.limit is not None:
        raise ValueError("--tail N already sets the size; use --tail N or --limit N, not both.")
    if payload.tail is not None and request.positioned:
        raise ValueError(
            "--tail reads the end of the session; drop it to use --from, --before or --around."
        )
    if request.around_key is not None and (
        request.from_key is not None or request.before_key is not None
    ):
        raise ValueError(
            f"Use --around N alone, or --from and --before; --limit sets how many {unit}s."
        )
    if request.from_key is not None and request.before_key is not None:
        if payload.limit is not None:
            raise ValueError("--from A --before B is already a range; drop --limit.")
        if request.from_key >= request.before_key:
            raise ValueError("--from A --before B needs A less than B.")


def _validate_window(payload: SessionLogInput) -> None:
    """Usage errors, each naming the fix; checked before the transcript is read."""
    expand_spec = _parse_expand(payload.expand) if payload.expand is not None else None
    if expand_spec is not None:
        if payload.user or payload.tools or payload.full:
            raise ValueError("--expand inspects one turn; drop --user, --tools and --full.")
        if payload.segment is not None:
            raise ValueError("--expand takes a session-wide turn number; drop --segment.")
        if expand_spec[1] is not None and any(
            v is not None
            for v in (
                payload.tail,
                payload.limit,
                payload.from_ordinal,
                payload.before_ordinal,
                payload.around_ordinal,
            )
        ):
            raise ValueError(
                "--expand N.K prints one item whole; drop --tail, --limit, --from, --before "
                "and --around."
            )
    if payload.user and (payload.tools or payload.raw):
        raise ValueError("--user shows only the user's messages; drop --tools and --raw.")
    if payload.tools and payload.raw:
        raise ValueError("--tools lists tool calls; drop --raw.")
    for flag, value in (("--tail", payload.tail), ("--limit", payload.limit)):
        if value is not None and value < 1:
            raise ValueError(f"{flag} must be at least 1.")

    if expand_spec is not None:
        if expand_spec[1] is None:
            req = _parse_window_request(payload, _parse_expand_item_pos, allow_full=False)
            _validate_request_bounds(payload, req, unit="item")
    elif payload.tools or payload.raw:
        req_item = _parse_window_request(payload, _parse_item_stream_pos)
        _validate_request_bounds(payload, req_item, unit="item")
    else:
        req_turn = _parse_window_request(payload, _parse_turn_pos)
        _validate_request_bounds(payload, req_turn, unit="turn")


def _resolve_segment_index(*, total_segments: int, segment: str) -> int:
    if total_segments == 0:
        raise ValueError("--segment: this session has no turns.")
    normalized = segment.strip().lower()
    if normalized == "current":
        return total_segments - 1
    if normalized == "previous":
        if total_segments < 2:
            raise ValueError("No previous segment: this session has no compaction.")
        return total_segments - 2
    if not normalized.isdigit():
        raise ValueError("--segment takes current, previous or a segment number.")
    segment_index = int(normalized)
    if segment_index >= total_segments:
        raise ValueError(
            f"Segment {segment_index} out of range (available: 0-{total_segments - 1})"
        )
    return segment_index


def _resolve_turn_scope(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> tuple[int | None, tuple[AbsoluteTranscriptEntry, ...]]:
    """Slice ``parsed.entries`` to ``--segment`` without offsetting turn numbers."""
    if payload.segment is None:
        return None, parsed.entries
    starts = parsed.segment_starts
    segment_index = _resolve_segment_index(total_segments=len(starts), segment=payload.segment)
    start = starts[segment_index]
    end = starts[segment_index + 1] if segment_index + 1 < len(starts) else len(parsed.entries)
    return segment_index, parsed.entries[start:end]


def _clamp_request(
    request: WindowRequest[_K],
    *,
    first: int,
    last: int,
    turn_of: Callable[[_K], int],
    make_key: Callable[[int], _K],
    unit: str,
    label_prefix: str = "",
) -> tuple[WindowRequest[_K], str | None]:
    """Clamp out-of-range positions against unfiltered ``[first, last]`` bounds."""

    def fmt(k: _K) -> str:
        return f"{label_prefix}{_format_key(k)}"

    def fmt_bound(n: int) -> str:
        return f"{label_prefix}{n}"

    lo_key, hi_incl, hi_excl = make_key(first), make_key(last), make_key(last + 1)
    cap = unit[0].upper() + unit[1:]

    if request.around_key is not None:
        asked = request.around_key
        t = turn_of(asked)
        if t > last:
            return (
                request._replace(around_key=hi_incl),
                f"{cap} {fmt(asked)} is past the last {unit} ({fmt_bound(last)}); "
                f"showing around {fmt_bound(last)}.",
            )
        if t < first:
            return (
                request._replace(around_key=lo_key),
                f"{cap} {fmt(asked)} is before the first {unit} ({fmt_bound(first)}); "
                f"showing around {fmt_bound(first)}.",
            )
        return request, None

    if request.from_key is not None:
        asked = request.from_key
        t = turn_of(asked)
        if t > last:
            return (
                request._replace(from_key=hi_incl, before_key=None),
                f"{cap} {fmt(asked)} is past the last {unit} ({fmt_bound(last)}); "
                f"showing from {fmt_bound(last)}.",
            )
        note: str | None = None
        new_from, new_before = asked, request.before_key
        if t < first:
            if new_before is not None and new_before <= lo_key:
                return (
                    request._replace(from_key=lo_key, before_key=None),
                    f"No {unit}s before {fmt(new_before)}; showing from {fmt_bound(first)}.",
                )
            new_from = lo_key
            note = (
                f"{cap} {fmt(asked)} is before the first {unit} ({fmt_bound(first)}); "
                f"showing from {fmt_bound(first)}."
            )
        if new_before is not None and new_before > hi_excl:
            if note is None:
                note = (
                    f"{cap} {fmt(new_before)} is past the last {unit} ({fmt_bound(last)}); "
                    f"showing up to {fmt_bound(last)}."
                )
            new_before = hi_excl
        if note is not None:
            return request._replace(from_key=new_from, before_key=new_before), note
        return request, None

    if request.before_key is not None:
        asked = request.before_key
        if asked <= lo_key:
            return (
                request._replace(from_key=lo_key, before_key=None),
                f"No {unit}s before {fmt(asked)}; showing from {fmt_bound(first)}.",
            )
        if asked > hi_excl:
            return (
                request._replace(before_key=hi_excl),
                f"{cap} {fmt(asked)} is past the last {unit} ({fmt_bound(last)}); "
                f"showing up to {fmt_bound(last)}.",
            )

    return request, None


def _measured(
    _units: Sequence[_T],
    render_unit: Callable[[_T], str],
    key_fn: Callable[[_T], _K],
    separator: str,
) -> tuple[Callable[[_T], int], Callable[[_T], str]]:
    """Cache rendered strings so budget measuring and page printing share one render."""
    cache: dict[_K, str] = {}
    sep_bytes = len(separator.encode("utf-8"))

    def get_rendered(unit: _T) -> str:
        k = key_fn(unit)
        rendered = cache.get(k)
        if rendered is None:
            rendered = render_unit(unit)
            cache[k] = rendered
        return rendered

    def byte_size(unit: _T) -> int:
        return len(get_rendered(unit).encode("utf-8")) + sep_bytes

    return byte_size, get_rendered


def _build_continuations(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
    request: WindowRequest[_K],
    page: PageWindow[_T],
    *,
    format_pos: Callable[[_T], int | str],
    default_count: int | None,
    segment_index: int | None = None,
    expand: str | None = None,
) -> tuple[str | None, str | None]:
    """Build ``Earlier:`` and ``Later:`` preserving every scope and sizing option."""
    no_truncate = not payload.truncate and not payload.full
    if default_count is None:
        if payload.tail is not None:
            nav_limit: int | None = payload.tail
        elif payload.limit is not None:
            nav_limit = payload.limit
        elif payload.around_ordinal is not None:
            nav_limit = DEFAULT_PAGE_ENTRIES
        else:
            nav_limit = None
    else:
        size = request.size
        nav_limit = size if size != DEFAULT_PAGE_ENTRIES else None

    previous_command: str | None = None
    if page.previous is not None:
        if page.elements:
            before_pos: int | str = format_pos(page.elements[0])
        else:
            bound = request.from_key if request.from_key is not None else request.before_key
            assert bound is not None
            before_pos = _format_key(bound)
        previous_command = build_session_log_command(
            parsed.route,
            user=payload.user,
            tools=payload.tools,
            raw=payload.raw,
            expand=expand,
            segment=segment_index,
            before_ordinal=before_pos,
            limit=nav_limit,
            no_truncate=no_truncate,
        )

    next_command: str | None = None
    if page.next is not None:
        before_bound: str | None = (
            _format_key(request.before_key)
            if page.stopped_before_bound and request.before_key is not None
            else None
        )
        next_command = build_session_log_command(
            parsed.route,
            user=payload.user,
            tools=payload.tools,
            raw=payload.raw,
            expand=expand,
            segment=segment_index,
            from_ordinal=format_pos(page.next),
            before_ordinal=before_bound,
            limit=None if before_bound is not None else nav_limit,
            no_truncate=no_truncate,
        )

    return previous_command, next_command


def _build_segment_commands(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
    *,
    segment_index: int | None,
    focus_turn_ordinal: int | None,
) -> tuple[str | None, str | None]:
    starts = parsed.segment_starts
    if len(starts) <= 1:
        return None, None
    about = (
        segment_index
        if segment_index is not None
        else parsed.entries[focus_turn_ordinal].segment_index
        if focus_turn_ordinal is not None
        else None
    )
    if about is None:
        return None, None
    full_seg = payload.full and segment_index is not None
    prev_cmd = (
        build_session_log_command(
            parsed.route,
            user=payload.user,
            tools=payload.tools,
            raw=payload.raw,
            segment=about - 1,
            full=full_seg,
        )
        if about > 0
        else None
    )
    next_cmd = (
        build_session_log_command(
            parsed.route,
            user=payload.user,
            tools=payload.tools,
            raw=payload.raw,
            segment=about + 1,
            full=full_seg,
        )
        if about + 1 < len(starts)
        else None
    )
    return prev_cmd, next_cmd


def _project_tool_call(tool_call: ToolCall | None, *, clip: bool) -> ToolCallSummary | None:
    if tool_call is None:
        return None
    if clip:
        body = " ".join(tool_call.body.split())
        if len(body) > TOOL_LINE_MAX_CHARS:
            body = f"{body[: TOOL_LINE_MAX_CHARS - 3].rstrip()}..."
    else:
        body = tool_call.body
    return ToolCallSummary(name=tool_call.name, body=body)


def _item_row(
    item: TranscriptItem,
    *,
    clip_tool: bool,
    include_input: bool,
    include_result: bool,
) -> SessionLogEntryItem:
    return SessionLogEntryItem(
        number=item.number,
        role=item.role,
        content=item.content,
        tool_call=_project_tool_call(item.tool_call, clip=clip_tool),
        tool_input=(
            item.tool_call.input if (include_input and item.tool_call is not None) else None
        ),
        tool_result=item.tool_result if include_result else None,
    )


def _message_row(message: AbsoluteTranscriptMessage, *, clip_tool: bool) -> SessionLogEntryMessage:
    return SessionLogEntryMessage(
        segment_message=message.segment_message_index,
        role=message.role,
        content=message.content,
        tool_call=_project_tool_call(message.tool_call, clip=clip_tool),
        is_tool_result=message.is_tool_result,
    )


def _entry_shell(
    turn: AbsoluteTranscriptEntry,
    *,
    content: str,
    items: tuple[SessionLogEntryItem, ...],
    messages: tuple[SessionLogEntryMessage, ...],
) -> SessionLogEntry:
    return SessionLogEntry(
        index=turn.ordinal,
        segment=turn.segment_index,
        segment_start_message=turn.start_segment_message_index,
        segment_end_message=turn.end_segment_message_index,
        role=turn.role,
        kind=turn.kind,
        content=content,
        items=items,
        messages=messages,
    )


def _visible_summary_items(turn: AbsoluteTranscriptEntry) -> tuple[TranscriptItem, ...]:
    """The item(s) a budgeted default / ``--user`` text page prints for ``turn``."""
    if turn.kind == "setup":
        return tuple(it for it in turn.items if it.kind == "setup")
    if turn.role == "user":
        return tuple(it for it in turn.items if it.role == "user")
    if turn.role == INJECTED_ROLE:
        return tuple(it for it in turn.items if it.role == INJECTED_ROLE)
    for it in reversed(turn.items):
        if (
            it.role == "assistant"
            and it.tool_call is None
            and it.tool_result is None
            and it.content.strip()
        ):
            return (it,)
    if any(it.tool_call is not None or it.tool_result is not None for it in turn.items):
        return ()
    return tuple(it for it in turn.items if it.role == "annotation" and it.content.strip())


def _turn_entry_row(turn: AbsoluteTranscriptEntry, *, full: bool) -> SessionLogEntry:
    if full:
        return _entry_shell(
            turn,
            content=turn.content,
            items=tuple(
                _item_row(it, clip_tool=False, include_input=False, include_result=True)
                for it in turn.items
            ),
            messages=tuple(_message_row(m, clip_tool=False) for m in turn.messages),
        )
    visible = _visible_summary_items(turn)
    visible_indices = {it.segment_message_index for it in visible if it.segment_message_index > 0}
    return _entry_shell(
        turn,
        content=turn.content,
        items=tuple(
            _item_row(it, clip_tool=True, include_input=False, include_result=False)
            for it in visible
        ),
        messages=tuple(
            _message_row(m, clip_tool=True)
            for m in turn.messages
            if m.segment_message_index in visible_indices
            and m.tool_call is None
            and not m.is_tool_result
        ),
    )


def _item_stream_entry_rows(
    selected: tuple[TranscriptItem, ...],
    turns_by_ordinal: dict[int, AbsoluteTranscriptEntry],
    *,
    raw: bool,
    clip_tool: bool,
) -> tuple[SessionLogEntry, ...]:
    grouped: list[tuple[int, list[TranscriptItem]]] = []
    for item in selected:
        if grouped and grouped[-1][0] == item.turn_ordinal:
            grouped[-1][1].append(item)
        else:
            grouped.append((item.turn_ordinal, [item]))

    rows: list[SessionLogEntry] = []
    for turn_ordinal, turn_items in grouped:
        turn = turns_by_ordinal[turn_ordinal]
        indices: set[int] = {it.segment_message_index for it in turn_items}
        if raw:
            indices.update(
                it.tool_result_segment_message_index
                for it in turn_items
                if it.tool_result_segment_message_index is not None
            )
        rows.append(
            _entry_shell(
                turn,
                content="",
                items=tuple(
                    _item_row(it, clip_tool=clip_tool, include_input=False, include_result=raw)
                    for it in turn_items
                ),
                messages=tuple(
                    _message_row(m, clip_tool=clip_tool)
                    for m in turn.messages
                    if m.segment_message_index in indices
                ),
            )
        )
    return tuple(rows)


def _spawn_status(spawn: SpawnRecord | None) -> str | None:
    if spawn is None:
        return None
    if spawn.status == "failed" and spawn.terminal is not None:
        return f"failed (exit {spawn.terminal.exit_code})"
    return spawn.status


def _report_command(parsed: ParsedSessionTranscript) -> str | None:
    spawn = parsed.target.spawn
    runtime_root = parsed.target.runtime_root
    if (
        spawn is not None
        and runtime_root is not None
        and LaunchPaths.for_row(runtime_root, spawn).report.is_file()
    ):
        return f"meridian spawn report show {spawn.id}"
    return None


def _session_title(parsed: ParsedSessionTranscript, payload: SessionLogInput, *, raw: bool) -> str:
    label = payload.ref.strip() or parsed.target.source.session_id
    spawn = parsed.target.spawn
    if raw:
        source = (
            f" ({parsed.target.source.source_label}: {parsed.target.source.session_id})"
            if parsed.target.source.source_label
            else ""
        )
        return f"Session {label}{source}"
    return " · ".join(
        part
        for part in (
            f"# Session {label}",
            spawn.agent if spawn is not None else None,
            _spawn_status(spawn),
        )
        if part
    )


def _session_header_lines(
    parsed: ParsedSessionTranscript,
    *,
    segment_index: int | None,
    showing: str,
    has_units: bool,
    previous_command: str | None,
    next_command: str | None,
    previous_segment_command: str | None,
    next_segment_command: str | None,
    report_command: str | None,
    note: str | None,
) -> tuple[str, ...]:
    starts = parsed.segment_starts
    scope_label = f" · segment {segment_index}" if segment_index is not None else ""
    summary_parts = [
        f"{_count(len(parsed.entries), 'turn', 'turns')}{scope_label}",
        f"showing {showing}" if has_units else "nothing to show",
    ]
    if previous_command:
        summary_parts.append(f"Earlier: {previous_command}")
    if next_command:
        summary_parts.append(f"Later: {next_command}")
    lines: list[str] = [" · ".join(summary_parts)]
    if len(starts) > 1:
        lines.append(
            "Compactions: "
            + " · ".join(
                f"[{ordinal}] starts segment {seg}" for seg, ordinal in enumerate(starts[1:], 1)
            )
        )
    seg_nav = [
        f"{name}: {cmd}"
        for name, cmd in (
            ("Previous segment", previous_segment_command),
            ("Next segment", next_segment_command),
        )
        if cmd is not None
    ]
    if seg_nav:
        lines.append(" · ".join(seg_nav))
    if report_command:
        lines.append(f"Report: {report_command}")
    if note:
        lines.append(note)
    return tuple(lines)


def _build_output(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
    *,
    rendered: str,
    showing: str,
    focus_index: int | None,
    entries: tuple[SessionLogEntry, ...],
    truncate: bool,
    segment_index: int | None = None,
    segment_entries: int | None = None,
    previous_command: str | None = None,
    next_command: str | None = None,
    previous_segment_command: str | None = None,
    next_segment_command: str | None = None,
) -> SessionLogOutput:
    spawn = parsed.target.spawn
    return SessionLogOutput(
        session_id=parsed.target.source.session_id,
        requested_ref=payload.ref.strip() or None,
        source=parsed.target.source.source_label,
        view_label=parsed.target.view_label,
        spawn_agent=spawn.agent if spawn is not None else None,
        spawn_status=_spawn_status(spawn),
        total_entries=len(parsed.entries),
        total_segments=len(parsed.segment_starts),
        compactions=parsed.segment_starts[1:],
        segment_index=segment_index,
        segment_entries=segment_entries,
        segment_label=f"segment {segment_index}" if segment_index is not None else None,
        showing=showing,
        focus_index=focus_index,
        entries=entries,
        previous_command=previous_command,
        next_command=next_command,
        previous_segment_command=previous_segment_command,
        next_segment_command=next_segment_command,
        report_command=_report_command(parsed),
        hints=parsed.read_reasons,
        truncate=truncate,
    ).with_page_text(rendered)


def _empty_session_output(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> SessionLogOutput:
    rendered = render_log_page(
        LogPage(
            title=_session_title(parsed, payload, raw=payload.raw),
            header_lines=("This session has no turns.",),
            blocks=(),
            hints=parsed.read_reasons,
        )
    )
    return _build_output(
        parsed,
        payload,
        rendered=rendered,
        showing="0-0",
        focus_index=None,
        entries=(),
        truncate=False,
    )


def _select_expand_item(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
    turn_ordinal: int,
    item_index: int,
) -> SessionLogOutput:
    if not parsed.entries:
        return _empty_session_output(parsed, payload)

    last_turn = len(parsed.entries) - 1
    turn_clamped = turn_ordinal > last_turn
    actual_turn = min(turn_ordinal, last_turn)
    turn = parsed.entries[actual_turn]
    readable = readable_text(parsed.parser.display)
    turn_cmd = build_session_log_command(parsed.route, expand=str(actual_turn), raw=payload.raw)

    if not turn.items:
        note = (
            f"Turn {turn_ordinal} is past the last turn ({last_turn}); "
            f"turn {actual_turn} has no items."
            if turn_clamped
            else f"Turn {actual_turn} has no items."
        )
        fallback = (
            (turn.content if payload.raw else readable(turn.content))
            if turn.content
            else "(no items)"
        )
        rendered = render_log_page(
            LogPage(
                title=_session_title(parsed, payload, raw=payload.raw),
                header_lines=(f"Turn {actual_turn} ({turn.role}) · Turn: {turn_cmd}", note),
                blocks=(fallback,),
                hints=parsed.read_reasons,
            )
        )
        return _build_output(
            parsed,
            payload,
            rendered=rendered,
            showing=f"{actual_turn}.0",
            focus_index=turn.ordinal,
            entries=(_entry_shell(turn, content="", items=(), messages=()),),
            truncate=False,
        )

    actual_item = max(1, min(item_index, len(turn.items)))
    item = turn.items[actual_item - 1]
    clamp_note: str | None = None
    if turn_clamped:
        clamp_note = (
            f"Item {turn_ordinal}.{item_index} is out of range; "
            f"showing {actual_turn}.{actual_item}."
        )
    elif item_index > len(turn.items):
        clamp_note = (
            f"Item {actual_turn}.{item_index} is past the last item "
            f"({actual_turn}.{len(turn.items)}); showing {actual_turn}.{actual_item}."
        )
    elif item_index < 1:
        clamp_note = (
            f"Item {actual_turn}.{item_index} is before the first item "
            f"({actual_turn}.1); showing {actual_turn}.1."
        )

    header_lines = tuple(
        line
        for line in (f"Item {item.number} ({item.role}) · Turn: {turn_cmd}", clamp_note)
        if line
    )
    rendered = render_log_page(
        LogPage(
            title=_session_title(parsed, payload, raw=payload.raw),
            header_lines=header_lines,
            blocks=(render_item_block(item, readable=readable, whole=True, raw=payload.raw),),
            hints=parsed.read_reasons,
        )
    )
    return _build_output(
        parsed,
        payload,
        rendered=rendered,
        showing=item.number,
        focus_index=turn.ordinal,
        entries=(
            _entry_shell(
                turn,
                content="",
                items=(_item_row(item, clip_tool=False, include_input=True, include_result=True),),
                messages=(),
            ),
        ),
        truncate=False,
    )


def _select_expand_turn_view(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
    turn_ordinal: int,
) -> SessionLogOutput:
    if not parsed.entries:
        return _empty_session_output(parsed, payload)

    last_turn = len(parsed.entries) - 1
    turn_clamped = turn_ordinal > last_turn
    actual_turn = min(turn_ordinal, last_turn)
    turn = parsed.entries[actual_turn]
    readable = readable_text(parsed.parser.display)
    turn_note = (
        f"Turn {turn_ordinal} is past the last turn ({last_turn}); showing turn {actual_turn}."
        if turn_clamped
        else None
    )

    if not turn.items:
        context_cmd = build_session_log_command(parsed.route, around_ordinal=actual_turn)
        header_lines = tuple(
            line
            for line in (
                f"Turn {actual_turn} ({turn.role}) · 0 items · nothing to show",
                f"Context: {context_cmd}",
                turn_note,
            )
            if line
        )
        fallback = (
            (turn.content if payload.raw else readable(turn.content),) if turn.content else ()
        )
        rendered = render_log_page(
            LogPage(
                title=_session_title(parsed, payload, raw=payload.raw),
                header_lines=header_lines,
                blocks=fallback,
                hints=parsed.read_reasons,
            )
        )
        return _build_output(
            parsed,
            payload,
            rendered=rendered,
            showing=f"{actual_turn}.0",
            focus_index=turn.ordinal,
            entries=(_entry_shell(turn, content="", items=(), messages=()),),
            truncate=payload.truncate,
        )

    request = _parse_window_request(payload, _parse_expand_item_pos, allow_full=False)
    if not (request.positioned or request.tail is not None):
        request = request._replace(from_key=1)
    request, item_note = _clamp_request(
        request,
        first=1,
        last=len(turn.items),
        turn_of=lambda k: k,
        make_key=lambda n: n,
        unit="item",
        label_prefix=f"{actual_turn}.",
    )

    byte_size, get_rendered = _measured(
        turn.items,
        lambda it: render_item_block(it, readable=readable, whole=False, raw=payload.raw),
        lambda it: it.item_index,
        "\n\n",
    )
    page = select_page_window(
        turn.items,
        request,
        key=lambda it: it.item_index,
        byte_size=byte_size,
        budget=PAGE_BUDGET if payload.truncate else None,
        default_count=None,
    )
    selected = page.elements
    previous_command, next_command = _build_continuations(
        parsed,
        payload,
        request,
        page,
        format_pos=lambda it: it.item_index,
        default_count=None,
        expand=str(actual_turn),
    )
    showing = (
        showing_range(selected[0].item_index, selected[-1].item_index, prefix=f"{actual_turn}.")
        if selected
        else f"{actual_turn}.0"
    )
    summary_parts = [
        f"Turn {actual_turn} ({turn.role})",
        _count(len(turn.items), "item", "items"),
        f"showing {showing}" if selected else "nothing to show",
    ]
    if previous_command:
        summary_parts.append(f"Earlier: {previous_command}")
    if next_command:
        summary_parts.append(f"Later: {next_command}")
    context_cmd = build_session_log_command(parsed.route, around_ordinal=actual_turn)
    header_lines = tuple(
        line
        for line in (" · ".join(summary_parts), f"Context: {context_cmd}", turn_note, item_note)
        if line
    )
    rendered = render_log_page(
        LogPage(
            title=_session_title(parsed, payload, raw=payload.raw),
            header_lines=header_lines,
            blocks=tuple(get_rendered(it) for it in selected),
            hints=parsed.read_reasons,
        )
    )
    clip_tool = payload.truncate and not payload.raw
    return _build_output(
        parsed,
        payload,
        rendered=rendered,
        showing=showing,
        focus_index=turn.ordinal,
        entries=(
            _entry_shell(
                turn,
                content="",
                items=tuple(
                    _item_row(
                        it,
                        clip_tool=clip_tool,
                        include_input=False,
                        include_result=payload.raw,
                    )
                    for it in selected
                ),
                messages=(),
            ),
        ),
        truncate=payload.truncate,
        previous_command=previous_command,
        next_command=next_command,
    )


def _select_item_stream_view(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> SessionLogOutput:
    """``--tools`` and ``--raw``: page ``TranscriptItem`` units ``(turn, item)`` across scope."""
    segment_index, scope_turns = _resolve_turn_scope(parsed, payload)
    request = _parse_window_request(payload, _parse_item_stream_pos)

    note: str | None = None
    if scope_turns:
        first_turn, last_turn = scope_turns[0].ordinal, scope_turns[-1].ordinal
        if not (request.full or request.tail is not None or request.positioned) and (
            segment_index is not None or (payload.tools and request.limit is None)
        ):
            request = request._replace(from_key=(first_turn, 0))
        request, note = _clamp_request(
            request,
            first=first_turn,
            last=last_turn,
            turn_of=lambda k: k[0],
            make_key=lambda n: (n, 0),
            unit="turn",
        )

    units: tuple[TranscriptItem, ...] = (
        tuple(it for t in scope_turns for it in t.items if it.tool_call is not None)
        if payload.tools
        else tuple(it for t in scope_turns for it in t.items)
    )

    truncate = payload.truncate and not payload.full
    readable = readable_text(parsed.parser.display)
    separator = "\n" if payload.tools else "\n\n"
    byte_size, get_rendered = _measured(
        units,
        (
            (lambda it: render_tool_line(it, whole=not truncate))
            if payload.tools
            else (lambda it: render_item_block(it, readable=readable, whole=False, raw=True))
        ),
        lambda it: (it.turn_ordinal, it.item_index),
        separator,
    )
    page = select_page_window(
        units,
        request,
        key=lambda it: (it.turn_ordinal, it.item_index),
        byte_size=byte_size,
        budget=PAGE_BUDGET if truncate else None,
        default_count=None,
    )
    selected = page.elements
    previous_command, next_command = _build_continuations(
        parsed,
        payload,
        request,
        page,
        format_pos=lambda it: it.number,
        default_count=None,
        segment_index=segment_index,
    )
    focus_turn = page.focus.turn_ordinal if page.focus is not None else None
    previous_segment_command, next_segment_command = _build_segment_commands(
        parsed,
        payload,
        segment_index=segment_index,
        focus_turn_ordinal=focus_turn,
    )
    showing = showing_range(selected[0].number, selected[-1].number) if selected else "0-0"
    entries = _item_stream_entry_rows(
        selected,
        {t.ordinal: t for t in scope_turns},
        raw=payload.raw,
        clip_tool=truncate and not payload.raw,
    )

    if payload.tools:
        label = payload.ref.strip() or parsed.target.source.session_id
        scope_label = f" · segment {segment_index}" if segment_index is not None else ""
        head = (
            f"Tool calls in {label}, items {showing}{scope_label}"
            if selected
            else f"Tool calls in {label}{scope_label}"
        )
        title_parts = [head]
        if previous_command:
            title_parts.append(f"Earlier: {previous_command}")
        if next_command:
            title_parts.append(f"Later: {next_command}")
        header_lines: list[str] = []
        if previous_segment_command:
            header_lines.append(f"Previous segment: {previous_segment_command}")
        if next_segment_command:
            header_lines.append(f"Next segment: {next_segment_command}")
        if note:
            header_lines.append(note)
        body = "\n".join(get_rendered(it) for it in selected) if selected else "(no tool calls)"
        rendered = render_log_page(
            LogPage(
                title=" · ".join(title_parts),
                header_lines=tuple(header_lines),
                blocks=(body,),
                hints=parsed.read_reasons,
            )
        )
    else:
        raw_header = _session_header_lines(
            parsed,
            segment_index=segment_index,
            showing=showing,
            has_units=bool(selected),
            previous_command=previous_command,
            next_command=next_command,
            previous_segment_command=previous_segment_command,
            next_segment_command=next_segment_command,
            report_command=_report_command(parsed),
            note=note,
        )
        blocks = tuple(get_rendered(it) for it in selected)
        if not blocks and not units and scope_turns:
            blocks = tuple(t.content for t in scope_turns if t.content)
        search_target = (
            f"--file {parsed.route.value}" if parsed.route.mode == "file" else parsed.route.value
        )
        rendered = render_log_page(
            LogPage(
                title=_session_title(parsed, payload, raw=True),
                header_lines=raw_header,
                blocks=blocks,
                footer=(f"Also: meridian session search TEXT {search_target}",),
                hints=parsed.read_reasons,
            )
        )

    return _build_output(
        parsed,
        payload,
        rendered=rendered,
        showing=showing,
        focus_index=focus_turn,
        entries=entries,
        truncate=truncate,
        segment_index=segment_index,
        segment_entries=len(scope_turns) if segment_index is not None else None,
        previous_command=previous_command,
        next_command=next_command,
        previous_segment_command=previous_segment_command,
        next_segment_command=next_segment_command,
    )


def _select_turns_view(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> SessionLogOutput:
    """Default and ``--user`` views (with or without ``--full``)."""
    segment_index, scope_turns = _resolve_turn_scope(parsed, payload)
    request = _parse_window_request(payload, _parse_turn_pos)

    note: str | None = None
    if scope_turns:
        first_turn, last_turn = scope_turns[0].ordinal, scope_turns[-1].ordinal
        if segment_index is not None and not (
            request.full or request.tail is not None or request.positioned
        ):
            request = request._replace(from_key=first_turn)
        request, note = _clamp_request(
            request,
            first=first_turn,
            last=last_turn,
            turn_of=lambda k: k,
            make_key=lambda n: n,
            unit="turn",
        )

    units: tuple[AbsoluteTranscriptEntry, ...] = (
        tuple(t for t in scope_turns if t.kind == "interaction" and t.role == "user")
        if payload.user
        else scope_turns
    )

    truncate = payload.truncate and not payload.full
    readable = readable_text(parsed.parser.display)
    route = parsed.route
    byte_size, get_rendered = _measured(
        units,
        lambda turn: render_turn_block(
            turn,
            readable=readable,
            expand_command=build_session_log_command(route, expand=str(turn.ordinal)),
            full=payload.full,
        ),
        lambda turn: turn.ordinal,
        "\n\n",
    )
    first_is_zero = bool(units) and units[0].ordinal == 0
    zero_has_content = first_is_zero and (not units[0].is_placeholder or bool(units[0].items))
    page = select_page_window(
        units,
        request,
        key=lambda t: t.ordinal,
        byte_size=byte_size,
        budget=PAGE_BUDGET if truncate else None,
        skip_first_at_tail=first_is_zero and not payload.user,
        hide_first_nav=first_is_zero and not zero_has_content,
        default_count=DEFAULT_PAGE_ENTRIES,
    )
    selected = page.elements
    focus_ordinal = page.focus.ordinal if page.focus is not None else None

    asked_explicit = payload.around_ordinal is not None or payload.from_ordinal is not None
    asked = request.around_key if request.around_key is not None else request.from_key
    if (
        note is None
        and payload.user
        and asked_explicit
        and asked is not None
        and focus_ordinal != asked
    ):
        instead = (
            f"showing {focus_ordinal}" if focus_ordinal is not None else "nothing shown after it"
        )
        note = f"Turn {asked} isn't the user's; {instead}. Drop --user to see it."

    previous_command, next_command = _build_continuations(
        parsed,
        payload,
        request,
        page,
        format_pos=lambda t: t.ordinal,
        default_count=DEFAULT_PAGE_ENTRIES,
        segment_index=segment_index,
    )
    previous_segment_command, next_segment_command = _build_segment_commands(
        parsed,
        payload,
        segment_index=segment_index,
        focus_turn_ordinal=focus_ordinal,
    )
    showing = showing_range(selected[0].ordinal, selected[-1].ordinal) if selected else "0-0"
    header_lines = _session_header_lines(
        parsed,
        segment_index=segment_index,
        showing=showing,
        has_units=bool(selected),
        previous_command=previous_command,
        next_command=next_command,
        previous_segment_command=previous_segment_command,
        next_segment_command=next_segment_command,
        report_command=_report_command(parsed),
        note=note,
    )
    search_target = f"--file {route.value}" if route.mode == "file" else route.value
    other_views = (
        () if payload.user else ("--user (only the user's messages)", "--tools (tool calls)")
    )
    also = (*other_views, f"meridian session search TEXT {search_target}")
    rendered = render_log_page(
        LogPage(
            title=_session_title(parsed, payload, raw=False),
            header_lines=header_lines,
            blocks=tuple(get_rendered(t) for t in selected),
            footer=(f"Also: {' · '.join(also)}",),
            hints=parsed.read_reasons,
        )
    )
    return _build_output(
        parsed,
        payload,
        rendered=rendered,
        showing=showing,
        focus_index=focus_ordinal,
        entries=tuple(_turn_entry_row(t, full=payload.full) for t in selected),
        truncate=truncate,
        segment_index=segment_index,
        segment_entries=len(scope_turns) if segment_index is not None else None,
        previous_command=previous_command,
        next_command=next_command,
        previous_segment_command=previous_segment_command,
        next_segment_command=next_segment_command,
    )


def select_session_log_window(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> SessionLogOutput:
    """Window an already-parsed transcript; ``session_log_sync`` validates ``payload`` first."""
    if payload.expand is not None:
        turn_ordinal, item_index = _parse_expand(payload.expand)
        if item_index is not None:
            return _select_expand_item(parsed, payload, turn_ordinal, item_index)
        return _select_expand_turn_view(parsed, payload, turn_ordinal)
    if payload.tools or payload.raw:
        return _select_item_stream_view(parsed, payload)
    return _select_turns_view(parsed, payload)


def session_log_sync(
    payload: SessionLogInput,
    ctx: RuntimeContext | None = None,
) -> SessionLogOutput:
    _ = ctx
    _validate_window(payload)  # before the read: bad flags never cost a transcript parse
    parsed = read_session_transcript(
        ref=payload.ref,
        file_path=payload.file_path,
        project_root=payload.project_root,
    )
    return select_session_log_window(parsed, payload)


__all__ = [
    "SessionLogEntry",
    "SessionLogEntryItem",
    "SessionLogEntryMessage",
    "SessionLogInput",
    "SessionLogOutput",
    "ToolCallSummary",
    "select_session_log_window",
    "session_log_sync",
]
