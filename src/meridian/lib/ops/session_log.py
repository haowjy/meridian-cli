from __future__ import annotations

from collections.abc import Callable
from typing import Literal, NamedTuple

from pydantic import BaseModel, ConfigDict, PrivateAttr

from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.util import FormatContext
from meridian.lib.harness.transcript import ToolCall
from meridian.lib.ops.session_log_render import LogPage, render_session_log
from meridian.lib.ops.session_render import (
    DEFAULT_PAGE_ENTRIES,
    WindowRequest,
    select_window,
    showing_window,
)
from meridian.lib.ops.session_transcript import (
    AbsoluteTranscriptEntry,
    AbsoluteTranscriptMessage,
    ParsedSessionTranscript,
    build_session_log_command,
    entry_in_view,
    read_session_transcript,
)
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn.model import SpawnRecord


class SessionLogInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str = ""
    # A segment to open at its start; positions passed with it count from that start.
    segment: str | None = None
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


class SessionLogEntry(BaseModel):
    model_config = ConfigDict(frozen=True)

    index: int
    segment: int
    segment_start_message: int
    segment_end_message: int
    role: str
    content: str
    messages: tuple[SessionLogEntryMessage, ...]
    kind: Literal["setup", "interaction", "annotation"] = "interaction"


class _PageText(NamedTuple):
    """What only the text page needs: built with the output, never serialized."""

    note: str | None
    also: tuple[str, ...]
    open_command: Callable[[int, bool], str]
    display: Callable[[str], str]
    raw: bool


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
    # The entries that start each segment after the first: each compaction's summary.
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
        raw = text.raw or resolved_ctx.verbosity > 0
        label = self.requested_ref or self.session_id
        scope = f" · {self.segment_label}" if self.segment_label else ""
        if raw:
            source = f" ({self.source}: {self.session_id})" if self.source else ""
            title = (
                f"Session {label}{source} — showing {self.showing} of "
                f"{_count(self.total_entries, 'entry', 'entries')}{scope}"
            )
            summary = None
        else:
            title = " · ".join(
                part for part in (f"# Session {label}", self.spawn_agent, self.spawn_status) if part
            )
            showing = f"showing {self.showing}" if self.entries else "nothing to show"
            summary = f"{_count(self.total_entries, 'entry', 'entries')}{scope} · {showing}"
        footer = tuple(
            f"{name}: {command}"
            for name, command in (
                ("Earlier", self.previous_command),
                ("Later", self.next_command),
                ("Previous segment", self.previous_segment_command),
                ("Next segment", self.next_segment_command),
                ("Report", self.report_command),
            )
            if command is not None
        ) + ((f"Also: {' · '.join(text.also)}",) if text.also else ())
        page = render_session_log(
            LogPage(
                title=title,
                summary=summary,
                compactions=tuple(
                    (ordinal, segment) for segment, ordinal in enumerate(self.compactions, 1)
                ),
                note=text.note,
                entries=self.entries,
                focus=self.focus_index,
                open_command=text.open_command,
                footer=footer,
                hints=self.hints,
                truncate=self.truncate,
                raw=raw,
                display=text.display,
            )
        )
        return f"{self.view_label}\n{page}" if self.view_label else page


def _count(count: int, one: str, many: str) -> str:
    return f"{count} {one if count == 1 else many}"


def _validate_window(payload: SessionLogInput) -> None:
    """Usage errors, each naming the fix; checked before the transcript is read."""
    if payload.user and (payload.tools or payload.raw):
        raise ValueError("--user shows only the user's messages; drop --tools and --raw.")
    for flag, value in (("--tail", payload.tail), ("--limit", payload.limit)):
        if value is not None and value < 1:
            raise ValueError(f"{flag} must be at least 1.")
    for flag, value in (
        ("--from", payload.from_ordinal),
        ("--before", payload.before_ordinal),
        ("--around", payload.around_ordinal),
    ):
        if value is not None and value < 0:
            raise ValueError(f"{flag} takes an entry number, 0 or more.")
    positioned = any(
        value is not None
        for value in (payload.from_ordinal, payload.before_ordinal, payload.around_ordinal)
    )
    if payload.full and (positioned or payload.tail is not None or payload.limit is not None):
        raise ValueError(
            "--full prints every entry; drop --tail, --limit, --from, --before and --around."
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
            "Use --around N alone, or --from and --before; --limit sets how many entries."
        )
    if payload.from_ordinal is not None and payload.before_ordinal is not None:
        if payload.limit is not None:
            raise ValueError("--from A --before B is already a range; drop --limit.")
        if payload.from_ordinal >= payload.before_ordinal:
            raise ValueError("--from A --before B needs A less than B.")


def _resolve_segment_index(*, total_segments: int, segment: str) -> int:
    if total_segments == 0:
        raise ValueError("--segment: this session has no entries.")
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


def _entry_row(entry: AbsoluteTranscriptEntry) -> SessionLogEntry:
    def message_row(message: AbsoluteTranscriptMessage) -> SessionLogEntryMessage:
        return SessionLogEntryMessage(
            segment_message=message.segment_message_index,
            role=message.role,
            content=message.content,
            tool_call=message.tool_call,
            is_tool_result=message.is_tool_result,
        )

    return SessionLogEntry(
        index=entry.ordinal,
        segment=entry.segment_index,
        segment_start_message=entry.start_segment_message_index,
        segment_end_message=entry.end_segment_message_index,
        role=entry.role,
        kind=entry.kind,
        content=entry.content,
        messages=tuple(message_row(message) for message in entry.messages),
    )


def _hidden_note(
    parsed: ParsedSessionTranscript, *, user: bool, asked: int, shown: int | None
) -> str:
    instead = f"showing {shown}" if shown is not None else "nothing shown after it"
    if user:
        return f"Entry {asked} isn't the user's; {instead}. Drop --user to see it."
    entry = parsed.entries[asked]
    hidden = "injected messages" if entry.role != "assistant" else "tool calls"
    return f"Entry {asked} is {hidden} only; {instead}. Add --tools."


def _spawn_status(spawn: SpawnRecord | None) -> str | None:
    if spawn is None:
        return None
    if spawn.status == "failed" and spawn.terminal is not None:
        return f"failed (exit {spawn.terminal.exit_code})"
    return spawn.status


def select_session_log_window(
    parsed: ParsedSessionTranscript,
    payload: SessionLogInput,
) -> SessionLogOutput:
    """Window an already-parsed transcript; ``session_log_sync`` validates ``payload`` first."""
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

    # --raw renders everything, so it implies --tools.
    tools = payload.tools or payload.raw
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
            raise ValueError(f"{flag}: this session has no entries.")
        last = scope[-1].ordinal
        if position > last:
            raise ValueError(f"{flag} {position - offset} is past the last entry, {last - offset}.")

    shown = tuple(
        entry
        for entry in (entry_in_view(item, tools=tools, user=payload.user) for item in scope)
        if entry is not None
    )
    page = select_window(shown, request)

    # The position the caller named, not the start a bare --segment opens at.
    asked = absolute(
        payload.around_ordinal if payload.around_ordinal is not None else payload.from_ordinal
    )
    note = (
        _hidden_note(parsed, user=payload.user, asked=asked, shown=page.focus)
        if asked is not None and page.focus != asked
        else None
    )

    route = parsed.route
    view = {"user": payload.user, "tools": tools, "raw": payload.raw}
    size = request.size
    nav_limit = size if size != DEFAULT_PAGE_ENTRIES else None
    previous_command = (
        build_session_log_command(
            route, **view, before_ordinal=page.entries[0].ordinal, limit=nav_limit
        )
        if page.has_previous
        else None
    )
    next_command = (
        build_session_log_command(
            route, **view, from_ordinal=page.entries[-1].ordinal + 1, limit=nav_limit
        )
        if page.has_next
        else None
    )

    # Jumping between compactions: from the segment this page is about.
    previous_segment_command: str | None = None
    next_segment_command: str | None = None
    focus_entry = next((entry for entry in page.entries if entry.ordinal == page.focus), None)
    about = (
        segment_index
        if segment_index is not None
        else focus_entry.segment_index
        if focus_entry is not None
        else None
    )
    if about is not None and len(starts) > 1:
        full = payload.full and segment_index is not None
        if about > 0:
            previous_segment_command = build_session_log_command(
                route, **view, segment=about - 1, full=full
            )
        if about + 1 < len(starts):
            next_segment_command = build_session_log_command(
                route, **view, segment=about + 1, full=full
            )

    def open_command(ordinal: int, whole: bool) -> str:
        if whole:
            return build_session_log_command(
                route, **view, from_ordinal=ordinal, limit=1, no_truncate=True
            )
        return build_session_log_command(route, **view, around_ordinal=ordinal)

    search_target = f"--file {route.value}" if route.mode == "file" else route.value
    # --user and --tools are other views of the default page and don't combine, so they are
    # offered only there.
    other_views = (
        ()
        if payload.user or tools
        else ("--user (only the user's messages)", "--tools (tool calls, injected messages)")
    )
    also = (*other_views, f"meridian session search TEXT {search_target}")

    spawn = parsed.target.spawn
    report_command: str | None = None
    runtime_root = parsed.target.runtime_root
    if (
        spawn is not None
        and runtime_root is not None
        and LaunchPaths.for_row(runtime_root, spawn).report.is_file()
    ):
        report_command = f"meridian spawn report show {spawn.id}"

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
        showing=showing_window(page.entries),
        focus_index=page.focus,
        entries=tuple(_entry_row(entry) for entry in page.entries),
        previous_command=previous_command,
        next_command=next_command,
        previous_segment_command=previous_segment_command,
        next_segment_command=next_segment_command,
        report_command=report_command,
        hints=parsed.read_reasons,
        truncate=payload.truncate and not payload.full,
    ).with_page_text(
        _PageText(
            note=note,
            also=also,
            open_command=open_command,
            display=parsed.parser.display,
            raw=payload.raw,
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
    "SessionLogEntryMessage",
    "SessionLogInput",
    "SessionLogOutput",
    "select_session_log_window",
    "session_log_sync",
]
