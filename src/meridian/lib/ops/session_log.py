from __future__ import annotations

from typing import Literal, NamedTuple

from pydantic import BaseModel, ConfigDict, PrivateAttr

from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.util import FormatContext
from meridian.lib.harness.transcript import ToolCall
from meridian.lib.ops.session_log_render import (
    LogPage,
    readable_text,
    render_item_block,
    render_log_page,
    render_tool_lines_for_turn,
    render_turn_block,
)
from meridian.lib.ops.session_render import (
    DEFAULT_PAGE_ENTRIES,
    PAGE_BUDGET,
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


class SessionLogInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str = ""
    # A segment to open at its start; positions passed with it count from that start.
    segment: str | None = None
    expand: str | None = None
    full: bool = False
    tools: bool = False
    user: bool = False
    raw: bool = False
    truncate: bool = True
    tail: int | None = None
    from_ordinal: int | None = None
    before_ordinal: int | None = None
    around_ordinal: int | None = None
    limit: int | None = None
    file_path: str | None = None
    project_root: str | None = None


class SessionLogEntryMessage(BaseModel):
    model_config = ConfigDict(frozen=True)

    segment_message: int
    role: str
    content: str
    tool_call: ToolCall | None = None
    is_tool_result: bool = False


class SessionLogEntryItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    number: str
    role: str
    content: str
    tool_call: ToolCall | None = None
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


class _PageText(NamedTuple):
    """Pre-built text page (or raw re-render inputs), never serialized to JSON."""

    rendered: str
    raw_rendered: str | None = None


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
    _text: _PageText | None = PrivateAttr(default=None)

    def with_page_text(self, text: _PageText) -> SessionLogOutput:
        self._text = text
        return self

    @property
    def messages(self) -> tuple[SessionLogEntryMessage, ...]:
        return tuple(message for entry in self.entries for message in entry.messages)

    def format_text(self, ctx: FormatContext | None = None) -> str:
        resolved_ctx = ctx or FormatContext()
        text = self._text
        if text is None:
            raise RuntimeError("Only select_session_log_window builds a text page.")
        page = (
            text.raw_rendered
            if resolved_ctx.verbosity > 0 and text.raw_rendered is not None
            else text.rendered
        )
        return f"{self.view_label}\n{page}" if self.view_label else page


def _count(count: int, one: str, many: str) -> str:
    return f"{count} {one if count == 1 else many}"


def _parse_expand(value: str) -> tuple[int, int | None]:
    raw = value.strip()
    if "." in raw:
        parts = raw.split(".")
        if len(parts) != 2 or not parts[0].isdigit() or not parts[1].isdigit():
            raise ValueError("--expand takes a turn number (N) or an item (N.K).")
        turn_ordinal = int(parts[0])
        item_index = int(parts[1])
        if item_index < 1:
            raise ValueError("--expand N.K item number K must be at least 1.")
        return turn_ordinal, item_index
    if not raw.isdigit():
        raise ValueError("--expand takes a turn number (N) or an item (N.K).")
    return int(raw), None


def _validate_window(payload: SessionLogInput) -> None:
    """Usage errors, each naming the fix; checked before the transcript is read."""
    expand_spec = _parse_expand(payload.expand) if payload.expand is not None else None
    if expand_spec is not None:
        if payload.user or payload.tools or payload.full:
            raise ValueError("--expand inspects one turn; drop --user, --tools and --full.")
        if payload.segment is not None:
            raise ValueError("--expand takes a session-wide turn number; drop --segment.")
        if expand_spec[1] is not None and (
            payload.tail is not None
            or payload.limit is not None
            or payload.from_ordinal is not None
            or payload.before_ordinal is not None
            or payload.around_ordinal is not None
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
    min_pos = 1 if expand_spec is not None else 0
    unit = "item" if expand_spec is not None else "turn"
    for flag, value in (
        ("--from", payload.from_ordinal),
        ("--before", payload.before_ordinal),
        ("--around", payload.around_ordinal),
    ):
        if value is not None and value < min_pos:
            raise ValueError(f"{flag} takes a {unit} number, {min_pos} or more.")
    positioned = any(
        value is not None
        for value in (payload.from_ordinal, payload.before_ordinal, payload.around_ordinal)
    )
    if payload.full and (positioned or payload.tail is not None or payload.limit is not None):
        raise ValueError(
            "--full prints every turn; drop --tail, --limit, --from, --before and --around."
        )
    if payload.tail is not None and payload.limit is not None:
        raise ValueError("--tail N already sets the size; use --tail N or --limit N, not both.")
    if payload.tail is not None and positioned:
        raise ValueError(
            "--tail reads the end of the session; drop it to use --from, --before or --around."
        )
    if payload.around_ordinal is not None and (
        payload.from_ordinal is not None or payload.before_ordinal is not None
    ):
        raise ValueError(
            f"Use --around N alone, or --from and --before; --limit sets how many {unit}s."
        )
    if payload.from_ordinal is not None and payload.before_ordinal is not None:
        if payload.limit is not None:
            raise ValueError("--from A --before B is already a range; drop --limit.")
        if payload.from_ordinal >= payload.before_ordinal:
            raise ValueError("--from A --before B needs A less than B.")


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


def _item_row(item: TranscriptItem) -> SessionLogEntryItem:
    return SessionLogEntryItem(
        number=item.number,
        role=item.role,
        content=item.content,
        tool_call=item.tool_call,
        tool_result=item.tool_result,
    )


def _message_row(message: AbsoluteTranscriptMessage) -> SessionLogEntryMessage:
    return SessionLogEntryMessage(
        segment_message=message.segment_message_index,
        role=message.role,
        content=message.content,
        tool_call=message.tool_call,
        is_tool_result=message.is_tool_result,
    )


def _entry_row(
    entry: AbsoluteTranscriptEntry,
    *,
    items_override: tuple[TranscriptItem, ...] | None = None,
) -> SessionLogEntry:
    selected_items = entry.items if items_override is None else items_override
    return SessionLogEntry(
        index=entry.ordinal,
        segment=entry.segment_index,
        segment_start_message=entry.start_segment_message_index,
        segment_end_message=entry.end_segment_message_index,
        role=entry.role,
        kind=entry.kind,
        content=entry.content,
        items=tuple(_item_row(item) for item in selected_items),
        messages=tuple(_message_row(message) for message in entry.messages),
    )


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


def _select_expand_window(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
    turn_ordinal: int,
    item_index: int | None,
) -> SessionLogOutput:
    if not parsed.entries or turn_ordinal >= len(parsed.entries):
        last = len(parsed.entries) - 1
        if last < 0:
            raise ValueError("--expand: this session has no turns.")
        raise ValueError(f"--expand {turn_ordinal} is past the last turn, {last}.")

    turn = parsed.entries[turn_ordinal]
    readable = readable_text(parsed.parser.display)
    route = parsed.route
    spawn = parsed.target.spawn
    report_command = _report_command(parsed)

    if item_index is not None:
        if not turn.items or item_index > len(turn.items):
            raise ValueError(
                f"--expand {turn_ordinal}.{item_index} out of range "
                f"(turn {turn_ordinal} has {_count(len(turn.items), 'item', 'items')})."
            )
        item = turn.items[item_index - 1]
        turn_cmd = build_session_log_command(route, expand=str(turn_ordinal), raw=payload.raw)
        item_header_lines = (f"Item {item.number} ({item.role}) · Turn: {turn_cmd}",)
        rendered = render_log_page(
            LogPage(
                title=_session_title(parsed, payload, raw=payload.raw),
                header_lines=item_header_lines,
                blocks=(render_item_block(item, readable=readable, whole=True, raw=payload.raw),),
                hints=parsed.read_reasons,
            )
        )
        raw_rendered = render_log_page(
            LogPage(
                title=_session_title(parsed, payload, raw=True),
                header_lines=item_header_lines,
                blocks=(render_item_block(item, readable=readable, whole=True, raw=True),),
                hints=parsed.read_reasons,
            )
        )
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
            showing=item.number,
            focus_index=turn.ordinal,
            entries=(_entry_row(turn, items_override=(item,)),),
            report_command=report_command,
            hints=parsed.read_reasons,
            truncate=False,
        ).with_page_text(_PageText(rendered=rendered, raw_rendered=raw_rendered))

    # --expand N: page over turn N's items in order with the same pager and budget.
    request = WindowRequest(
        full=False,
        tail=payload.tail,
        from_ordinal=payload.from_ordinal,
        before_ordinal=payload.before_ordinal,
        around_ordinal=payload.around_ordinal,
        limit=payload.limit,
    )
    if not (request.positioned or request.tail is not None):
        request = request._replace(from_ordinal=1)

    for flag, position in (("--from", request.from_ordinal), ("--around", request.around_ordinal)):
        if position is not None and turn.items and position > len(turn.items):
            raise ValueError(
                f"{flag} {position} is past the last item of turn {turn_ordinal}, "
                f"{len(turn.items)}."
            )

    budget = PAGE_BUDGET if payload.truncate else None

    def item_bytes(it: TranscriptItem) -> int:
        return len(
            render_item_block(it, readable=readable, whole=False, raw=payload.raw).encode("utf-8")
        )

    page = select_page_window(
        turn.items,
        request,
        ordinal=lambda it: it.item_index,
        byte_size=item_bytes,
        budget=budget,
        skip_zero_at_tail=False,
        unbounded_count=True,
    )
    selected_items = page.elements
    nav_limit = payload.limit
    previous_command = (
        build_session_log_command(
            route,
            expand=str(turn_ordinal),
            raw=payload.raw,
            before_ordinal=selected_items[0].item_index,
            limit=nav_limit,
        )
        if page.has_previous and selected_items
        else None
    )
    next_command = (
        build_session_log_command(
            route,
            expand=str(turn_ordinal),
            raw=payload.raw,
            from_ordinal=selected_items[-1].item_index + 1,
            limit=nav_limit,
        )
        if page.has_next and selected_items
        else None
    )
    showing = (
        showing_range(
            selected_items[0].item_index,
            selected_items[-1].item_index,
            prefix=f"{turn_ordinal}.",
        )
        if selected_items
        else f"{turn_ordinal}.0"
    )
    summary_parts = [
        f"Turn {turn_ordinal} ({turn.role})",
        _count(len(turn.items), "item", "items"),
        f"showing {showing}" if selected_items else "nothing to show",
    ]
    if previous_command:
        summary_parts.append(f"Earlier: {previous_command}")
    if next_command:
        summary_parts.append(f"Later: {next_command}")
    context_cmd = build_session_log_command(route, around_ordinal=turn_ordinal)
    header_lines: list[str] = [" · ".join(summary_parts), f"Context: {context_cmd}"]

    # A placeholder setup turn has no items; its placeholder text is the page.
    blocks = tuple(
        render_item_block(it, readable=readable, whole=False, raw=payload.raw)
        for it in selected_items
    ) or ((readable(turn.content),) if turn.content and not turn.items else ())
    raw_blocks = tuple(
        render_item_block(it, readable=readable, whole=False, raw=True) for it in selected_items
    )
    rendered = render_log_page(
        LogPage(
            title=_session_title(parsed, payload, raw=payload.raw),
            header_lines=tuple(header_lines),
            blocks=blocks,
            hints=parsed.read_reasons,
        )
    )
    raw_rendered = render_log_page(
        LogPage(
            title=_session_title(parsed, payload, raw=True),
            header_lines=tuple(header_lines),
            blocks=raw_blocks,
            hints=parsed.read_reasons,
        )
    )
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
        showing=showing,
        focus_index=turn.ordinal,
        entries=(_entry_row(turn, items_override=selected_items),),
        previous_command=previous_command,
        next_command=next_command,
        report_command=report_command,
        hints=parsed.read_reasons,
        truncate=payload.truncate,
    ).with_page_text(_PageText(rendered=rendered, raw_rendered=raw_rendered))


def select_session_log_window(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> SessionLogOutput:
    """Window an already-parsed transcript; ``session_log_sync`` validates ``payload`` first."""
    if payload.expand is not None:
        turn_ordinal, item_index = _parse_expand(payload.expand)
        return _select_expand_window(parsed, payload, turn_ordinal, item_index)

    starts = parsed.segment_starts
    segment_index: int | None = None
    scope = parsed.entries
    offset = 0
    if payload.segment is not None:
        segment_index = _resolve_segment_index(total_segments=len(starts), segment=payload.segment)
        offset = starts[segment_index]
        end = starts[segment_index + 1] if segment_index + 1 < len(starts) else len(parsed.entries)
        scope = parsed.entries[offset:end]

    def absolute(position: int | None) -> int | None:
        return None if position is None else position + offset

    request = WindowRequest(
        full=payload.full,
        tail=payload.tail,
        from_ordinal=absolute(payload.from_ordinal),
        before_ordinal=absolute(payload.before_ordinal),
        around_ordinal=absolute(payload.around_ordinal),
        limit=payload.limit,
    )
    if segment_index is not None and not (request.full or request.tail or request.positioned):
        # A segment opens at its start: its compaction summary, or the session's beginning.
        request = request._replace(from_ordinal=offset)
    for flag, position in (("--from", request.from_ordinal), ("--around", request.around_ordinal)):
        if position is None:
            continue
        if not scope:
            raise ValueError(f"{flag}: this session has no turns.")
        last = scope[-1].ordinal
        if position > last:
            raise ValueError(f"{flag} {position - offset} is past the last turn, {last - offset}.")

    shown: tuple[AbsoluteTranscriptEntry, ...] = (
        tuple(entry for entry in scope if entry.kind == "interaction" and entry.role == "user")
        if payload.user
        else scope
    )

    readable = readable_text(parsed.parser.display)
    route = parsed.route
    truncate = payload.truncate and not payload.full
    budget = PAGE_BUDGET if truncate else None

    def expand_cmd(ordinal: int) -> str:
        return build_session_log_command(route, expand=str(ordinal))

    def open_setup_cmd(ordinal: int) -> str:
        return build_session_log_command(route, from_ordinal=ordinal, limit=1, no_truncate=True)

    entry_rows: dict[int, SessionLogEntry] = {t.ordinal: _entry_row(t) for t in shown}

    def whole_setup(ordinal: int) -> bool:
        # Only the turn the page was asked to start at prints a compaction summary whole;
        # measuring and rendering must agree or the page overruns its budget.
        return request.from_ordinal == ordinal

    def turn_bytes(turn: AbsoluteTranscriptEntry) -> int:
        row = entry_rows[turn.ordinal]
        if payload.tools:
            lines = render_tool_lines_for_turn(row, whole=not truncate)
            return len("\n".join(lines).encode("utf-8"))
        rendered = render_turn_block(
            row,
            readable=readable,
            expand_command=expand_cmd(turn.ordinal),
            open_setup_command=open_setup_cmd(turn.ordinal),
            whole_setup=whole_setup(turn.ordinal),
            full=payload.full,
            raw=payload.raw,
        )
        return len(rendered.encode("utf-8"))

    page = select_page_window(
        shown,
        request,
        ordinal=lambda t: t.ordinal,
        byte_size=turn_bytes,
        budget=budget,
        skip_zero_at_tail=not payload.user,
    )
    selected = page.elements

    asked = absolute(
        payload.around_ordinal if payload.around_ordinal is not None else payload.from_ordinal
    )
    note: str | None = None
    if payload.user and asked is not None and page.focus != asked:
        instead = f"showing {page.focus}" if page.focus is not None else "nothing shown after it"
        note = f"Turn {asked} isn't the user's; {instead}. Drop --user to see it."

    size = request.size
    nav_limit = size if size != DEFAULT_PAGE_ENTRIES else None
    previous_command = (
        build_session_log_command(
            route,
            user=payload.user,
            tools=payload.tools,
            raw=payload.raw,
            before_ordinal=selected[0].ordinal,
            limit=nav_limit,
        )
        if page.has_previous and selected
        else None
    )
    next_command = (
        build_session_log_command(
            route,
            user=payload.user,
            tools=payload.tools,
            raw=payload.raw,
            from_ordinal=selected[-1].ordinal + 1,
            limit=nav_limit,
        )
        if page.has_next and selected
        else None
    )

    previous_segment_command: str | None = None
    next_segment_command: str | None = None
    focus_entry = next((entry for entry in selected if entry.ordinal == page.focus), None)
    about = (
        segment_index
        if segment_index is not None
        else focus_entry.segment_index
        if focus_entry is not None
        else None
    )
    if about is not None and len(starts) > 1:
        full_seg = payload.full and segment_index is not None
        if about > 0:
            previous_segment_command = build_session_log_command(
                route,
                user=payload.user,
                tools=payload.tools,
                raw=payload.raw,
                segment=about - 1,
                full=full_seg,
            )
        if about + 1 < len(starts):
            next_segment_command = build_session_log_command(
                route,
                user=payload.user,
                tools=payload.tools,
                raw=payload.raw,
                segment=about + 1,
                full=full_seg,
            )

    report_command = _report_command(parsed)
    showing = showing_range(selected[0].ordinal, selected[-1].ordinal) if selected else "0-0"
    selected_rows = tuple(entry_rows[t.ordinal] for t in selected)

    def build_page_text(*, raw: bool) -> str:
        label = payload.ref.strip() or parsed.target.source.session_id
        scope_label = f" · segment {segment_index}" if segment_index is not None else ""

        if payload.tools and not raw:
            title_parts = [f"Tool calls in {label}, turns {showing}{scope_label}"]
            if previous_command:
                title_parts.append(f"Earlier: {previous_command}")
            if next_command:
                title_parts.append(f"Later: {next_command}")
            header_lines: list[str] = []
            if previous_segment_command:
                header_lines.append(f"Previous segment: {previous_segment_command}")
            if next_segment_command:
                header_lines.append(f"Next segment: {next_segment_command}")
            tool_lines: list[str] = []
            for row in selected_rows:
                tool_lines.extend(render_tool_lines_for_turn(row, whole=not truncate))
            body = "\n".join(tool_lines) if tool_lines else "(no tool calls)"
            return render_log_page(
                LogPage(
                    title=" · ".join(title_parts),
                    header_lines=tuple(header_lines),
                    blocks=(body,),
                    hints=parsed.read_reasons,
                )
            )

        title = _session_title(parsed, payload, raw=raw)
        showing_text = f"showing {showing}" if selected_rows else "nothing to show"
        summary_parts = [
            f"{_count(len(parsed.entries), 'turn', 'turns')}{scope_label}",
            showing_text,
        ]
        if previous_command:
            summary_parts.append(f"Earlier: {previous_command}")
        if next_command:
            summary_parts.append(f"Later: {next_command}")
        header_lines = [" · ".join(summary_parts)]
        if len(starts) > 1:
            header_lines.append(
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
            header_lines.append(" · ".join(seg_nav))
        if report_command:
            header_lines.append(f"Report: {report_command}")
        if note:
            header_lines.append(note)

        blocks = tuple(
            render_turn_block(
                row,
                readable=readable,
                expand_command=expand_cmd(row.index),
                open_setup_command=open_setup_cmd(row.index),
                whole_setup=whole_setup(row.index),
                full=payload.full,
                raw=raw,
            )
            for row in selected_rows
        )
        search_target = f"--file {route.value}" if route.mode == "file" else route.value
        other_views = (
            ()
            if payload.user or payload.tools or raw
            else ("--user (only the user's messages)", "--tools (tool calls in range)")
        )
        also = (*other_views, f"meridian session search TEXT {search_target}")
        footer = (f"Also: {' · '.join(also)}",) if also else ()
        return render_log_page(
            LogPage(
                title=title,
                header_lines=tuple(header_lines),
                blocks=blocks,
                footer=footer,
                hints=parsed.read_reasons,
            )
        )

    spawn = parsed.target.spawn
    return SessionLogOutput(
        session_id=parsed.target.source.session_id,
        requested_ref=payload.ref.strip() or None,
        source=parsed.target.source.source_label,
        view_label=parsed.target.view_label,
        spawn_agent=spawn.agent if spawn is not None else None,
        spawn_status=_spawn_status(spawn),
        total_entries=len(parsed.entries),
        total_segments=len(starts),
        compactions=starts[1:],
        segment_index=segment_index,
        segment_entries=len(scope) if segment_index is not None else None,
        segment_label=f"segment {segment_index}" if segment_index is not None else None,
        showing=showing,
        focus_index=page.focus,
        entries=selected_rows,
        previous_command=previous_command,
        next_command=next_command,
        previous_segment_command=previous_segment_command,
        next_segment_command=next_segment_command,
        report_command=report_command,
        hints=parsed.read_reasons,
        truncate=truncate,
    ).with_page_text(
        _PageText(
            rendered=build_page_text(raw=payload.raw),
            raw_rendered=build_page_text(raw=True),
        )
    )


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
    "select_session_log_window",
    "session_log_sync",
]
