"""The ``session log`` text page: each entry's text, sized to a byte budget.

The page holds about ``PAGE_BUDGET`` bytes of entry text. The focus entry (the one the reader
asked for) gets most of it; every other entry is a preview. A cut entry ends with the command
that opens it. The budget is what an MCP reader can take in one tool result: agy cuts a result
off at about 10 KB, and the labels and footer need the rest.
"""

from __future__ import annotations

import re
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import Protocol

from meridian.lib.harness.transcript import INJECTED_ROLE, ToolCall

PAGE_BUDGET = 8000
PREVIEW_BYTES = 600
PREVIEW_SHARE = 6000  # what previews share on a page of more than 11 entries
PREVIEW_FLOOR = 120
FOCUS_FLOOR = 2000
# A cut at a line end is kept when it keeps at least this share of the limit.
_LINE_CUT_SHARE = 0.6
_TOOL_LINE_MAX_CHARS = 200
_TOOL_RESULT_PREVIEW_MAX_CHARS = 240
_TOOL_RESULT_PREFIX = "[tool_result]"  # Text marker prefix for tool results
_TASK_STATE_RE = re.compile(r"<task\b[^>]*\bstate=[\"'](?P<state>[^\"']+)[\"']", re.IGNORECASE)
_TASK_RESULT_RE = re.compile(r"<task_result>(?P<body>.*?)</task_result>", re.DOTALL | re.IGNORECASE)


class SessionLogRenderableMessage(Protocol):
    @property
    def segment_message(self) -> int: ...

    @property
    def role(self) -> str: ...

    @property
    def content(self) -> str: ...

    @property
    def tool_call(self) -> ToolCall | None: ...

    @property
    def is_tool_result(self) -> bool: ...


class SessionLogRenderableEntry(Protocol):
    @property
    def index(self) -> int: ...

    @property
    def segment(self) -> int: ...

    @property
    def segment_start_message(self) -> int: ...

    @property
    def segment_end_message(self) -> int: ...

    @property
    def role(self) -> str: ...

    @property
    def kind(self) -> str: ...

    @property
    def content(self) -> str: ...

    @property
    def messages(self) -> Sequence[SessionLogRenderableMessage]: ...


type Readable = Callable[[str], str]


@dataclass(frozen=True)
class LogPage:
    """Everything the text page shows, with the commands already built."""

    title: str
    summary: str | None
    compactions: tuple[tuple[int, int], ...]  # (ordinal of the summary, segment it starts)
    note: str | None
    entries: Sequence[SessionLogRenderableEntry]
    focus: int | None
    # The command that opens an entry: as the focus of its own page, or printed whole.
    open_command: Callable[[int, bool], str]
    footer: tuple[str, ...]
    hints: tuple[str, ...]
    truncate: bool
    raw: bool
    display: Readable


def readable_text(display: Readable) -> Readable:
    """A harness parser's ``display``, with the whitespace cleanup every harness gets."""

    def readable(text: str) -> str:
        return re.sub(r"\n{3,}", "\n\n", display(text.replace("\r\n", "\n"))).strip()

    return readable


def cut_text(text: str, limit: int) -> tuple[str, int]:
    """``text`` cut to ``limit`` UTF-8 bytes, and the number of characters it left out.

    The cut falls at the last line end inside the limit when that keeps most of it, and
    never inside a character.
    """
    encoded = text.encode("utf-8")
    if len(encoded) <= limit:
        return text, 0
    shown = encoded[:limit].decode("utf-8", errors="ignore")
    line_end = shown.rfind("\n")
    if line_end >= 0 and len(shown[:line_end].encode("utf-8")) >= limit * _LINE_CUT_SHARE:
        shown = shown[:line_end]
    shown = shown.rstrip()
    return shown, len(text) - len(shown)


def entry_limits(sizes: Sequence[int], focus: int | None) -> list[int]:
    """Each entry's byte limit on a page; ``focus`` is the focus entry's position in ``sizes``."""
    count = len(sizes)
    preview = PREVIEW_BYTES if count <= 11 else max(PREVIEW_SHARE // (count - 1), PREVIEW_FLOOR)
    limits = [preview] * count
    if focus is not None:
        previews_used = sum(
            min(size, preview) for position, size in enumerate(sizes) if position != focus
        )
        limits[focus] = max(PAGE_BUDGET - previews_used, FOCUS_FLOOR)
    return limits


def _tool_result_body(content: str) -> str | None:
    stripped = content.strip()
    if not stripped.startswith(_TOOL_RESULT_PREFIX):
        return None
    return stripped[len(_TOOL_RESULT_PREFIX) :].strip()


def _entry_label(entry: SessionLogRenderableEntry) -> str:
    if entry.kind == "setup":
        return "Compaction summary" if entry.segment > 0 else "System prompt"
    normalized = entry.role.strip().lower()
    if normalized == INJECTED_ROLE:
        return "Injected"
    return normalized.title() or "Message"


def _indent_block(content: str, *, prefix: str = "  ") -> list[str]:
    if not content:
        return [f"{prefix}(no output)"]
    return [f"{prefix}{line}" if line else prefix.rstrip() for line in content.splitlines()]


def _tool_line(tool_call: ToolCall, *, whole: bool) -> str:
    name = tool_call.name
    detail = " ".join(tool_call.body.split())
    if not whole and len(detail) > _TOOL_LINE_MAX_CHARS:
        detail = f"{detail[: _TOOL_LINE_MAX_CHARS - 3].rstrip()}..."

    if name == "bash":
        return f"  $ {detail or 'bash'}"

    if name == "stdin":
        return "  (stdin)"

    for verb in ("read", "write", "edit", "grep"):
        if name == verb:
            return f"  {verb.title()} {detail}" if detail else f"  {verb.title()}"

    if detail:
        return f"  {name}: {detail}"
    return f"  {name}"


def _tool_failed_reason(result_body: str, readable: Readable) -> str | None:
    normalized = readable(result_body)
    exit_match = re.search(
        r"(?:exit(?:ed)?(?:\s+(?:with\s+)?(?:status|code))?|exit_code|\[exit_code\])\s*[:=]?\s*(\d+)",
        normalized,
        flags=re.IGNORECASE,
    )
    if exit_match is not None:
        exit_code = int(exit_match.group(1))
        if exit_code != 0:
            return f"exit {exit_code}"
        return None
    if re.search(r"\bfailed\b", normalized, flags=re.IGNORECASE):
        return "failed"
    return None


def _preview_first_line(content: str, readable: Readable) -> str:
    for line in readable(content).splitlines():
        compact = " ".join(line.split())
        if not compact:
            continue
        if len(compact) <= _TOOL_RESULT_PREVIEW_MAX_CHARS:
            return compact
        return f"{compact[: _TOOL_RESULT_PREVIEW_MAX_CHARS - 3].rstrip()}..."
    return ""


def _task_result_summary(result_body: str, readable: Readable) -> str | None:
    state_match = _TASK_STATE_RE.search(result_body)
    state = state_match.group("state").strip() if state_match is not None else ""
    task_result_match = _TASK_RESULT_RE.search(result_body)
    task_result = task_result_match.group("body") if task_result_match is not None else result_body
    preview = _preview_first_line(task_result, readable)

    if state and preview:
        return f"({state}) {preview}"
    if state:
        return f"({state})"
    if preview:
        return f"(result) {preview}"
    return None


def _collapsed_tool_result(tool_call: ToolCall, result_body: str, readable: Readable) -> list[str]:
    if tool_call.name == "bash":
        failure = _tool_failed_reason(result_body, readable)
        if failure is None:
            return []
        return [f"  (failed: {failure})" if failure.startswith("exit") else "  (failed)"]
    if tool_call.name == "task":
        summary = _task_result_summary(result_body, readable)
        return [f"  {summary}"] if summary is not None else []
    return []


def _message_lines(
    messages: Sequence[SessionLogRenderableMessage], readable: Readable, *, expand: bool
) -> list[str]:
    """An entry's messages; tool output collapses to a line unless ``expand``."""
    rendered: list[str] = []
    index = 0
    while index < len(messages):
        message = messages[index]

        if message.tool_call is not None:
            tool_call = message.tool_call
            rendered.append(_tool_line(tool_call, whole=expand))
            following = messages[index + 1] if index + 1 < len(messages) else None
            result_body = (
                _tool_result_body(following.content)
                if following is not None and following.is_tool_result
                else None
            )
            if result_body is not None:
                rendered.extend(
                    _indent_block(readable(result_body))
                    if expand
                    else _collapsed_tool_result(tool_call, result_body, readable)
                )
                index += 2
                continue
            index += 1
            continue

        if message.is_tool_result:
            result_body = _tool_result_body(message.content)
            if expand:
                rendered.append("  (tool output)")
                if result_body is not None:
                    rendered.extend(_indent_block(readable(result_body)))
            else:
                first = readable(result_body).splitlines() if result_body is not None else []
                rendered.append(f"  (tool output): {first[0].strip() if first else '(no output)'}")
            index += 1
            continue

        cleaned = readable(message.content)
        if cleaned:
            rendered.append(cleaned)
        index += 1

    return rendered


def _raw_body(entry: SessionLogRenderableEntry) -> str:
    if len(entry.messages) <= 1:
        return entry.messages[0].content if entry.messages else entry.content
    return "\n\n".join(
        f"[message {message.segment_message} · {message.role}]\n{message.content}"
        for message in entry.messages
    )


def _entry_body(entry: SessionLogRenderableEntry, page: LogPage, readable: Readable) -> str:
    if page.raw:
        return _raw_body(entry)
    if not entry.messages:
        return readable(entry.content)
    return "\n".join(
        line for line in _message_lines(entry.messages, readable, expand=not page.truncate) if line
    )


def _entry_heading(entry: SessionLogRenderableEntry, *, raw: bool) -> str:
    if raw:
        return (
            f"--- {entry.index} [segment {entry.segment} · "
            f"messages {entry.segment_start_message}-{entry.segment_end_message}] "
            f"[{entry.role}] ---"
        )
    return f"**{_entry_label(entry)}** [{entry.index}]"


def render_session_log(page: LogPage) -> str:
    readable = readable_text(page.display)
    lines = [page.title] + ([page.summary] if page.summary else [])
    if page.compactions:
        lines.append(
            "Compactions: "
            + " · ".join(
                f"[{ordinal}] starts segment {segment}" for ordinal, segment in page.compactions
            )
        )
    if page.note:
        lines.append(page.note)

    bodies = [_entry_body(entry, page, readable) for entry in page.entries]
    focus_position = next(
        (position for position, entry in enumerate(page.entries) if entry.index == page.focus),
        None,
    )
    limits = (
        entry_limits([len(body.encode("utf-8")) for body in bodies], focus_position)
        if page.truncate
        else None
    )
    for position, (entry, body) in enumerate(zip(page.entries, bodies, strict=True)):
        lines.extend(["", _entry_heading(entry, raw=page.raw)])
        if limits is None:
            shown, omitted = body, 0
        else:
            shown, omitted = cut_text(body, limits[position])
        if shown:
            lines.append(shown)
        if omitted:
            command = page.open_command(entry.index, position == focus_position)
            lines.append(f"[+{omitted:,} chars: {command}]")

    if page.footer:
        lines.append("")
        lines.extend(page.footer)
    if page.hints:
        lines.append("")
        lines.extend(page.hints)
    return "\n".join(lines)


__all__ = ["LogPage", "cut_text", "entry_limits", "readable_text", "render_session_log"]
