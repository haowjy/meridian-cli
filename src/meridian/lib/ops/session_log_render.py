"""The ``session log`` text page: turns on the default page, items inside ``--expand``.

Each turn's last message is printed whole; pages fit ``PAGE_BUDGET`` by choosing fewer turns
or items rather than cutting message text (except compaction summaries not at the start of a
page). Navigation lives in the header so an MCP reader that cuts off at ~10 KB keeps commands.
"""

from __future__ import annotations

import re
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import Protocol

from meridian.lib.harness.transcript import INJECTED_ROLE, ToolCall

SETUP_PREVIEW_BYTES = 600
# A cut at a line end is kept when it keeps at least this share of the limit.
_LINE_CUT_SHARE = 0.6
_TOOL_SUMMARY_MAX_ITEMS = 5
_TOOL_SUMMARY_DETAIL_MAX_CHARS = 60
_TOOL_LINE_MAX_CHARS = 200
_TOOL_RESULT_PREVIEW_MAX_CHARS = 240
_TASK_STATE_RE = re.compile(r"<task\b[^>]*\bstate=[\"'](?P<state>[^\"']+)[\"']", re.IGNORECASE)
_TASK_RESULT_RE = re.compile(r"<task_result>(?P<body>.*?)</task_result>", re.DOTALL | re.IGNORECASE)


class RenderableItem(Protocol):
    @property
    def number(self) -> str: ...

    @property
    def role(self) -> str: ...

    @property
    def content(self) -> str: ...

    @property
    def tool_call(self) -> ToolCall | None: ...

    @property
    def tool_result(self) -> str | None: ...


class RenderableTurn(Protocol):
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
    def items(self) -> Sequence[RenderableItem]: ...


type Readable = Callable[[str], str]


@dataclass(frozen=True)
class LogPage:
    """Everything a text page needs, with header navigation already built."""

    title: str
    header_lines: tuple[str, ...]
    blocks: tuple[str, ...]
    footer: tuple[str, ...] = ()
    hints: tuple[str, ...] = ()


def readable_text(display: Readable) -> Readable:
    """A harness parser's ``display``, with the whitespace cleanup every harness gets."""

    def readable(text: str) -> str:
        return re.sub(r"\n{3,}", "\n\n", display(text.replace("\r\n", "\n"))).strip()

    return readable


def cut_text(text: str, limit: int) -> tuple[str, int]:
    """``text`` cut to ``limit`` UTF-8 bytes, and the number of characters it left out."""
    encoded = text.encode("utf-8")
    if len(encoded) <= limit:
        return text, 0
    shown = encoded[:limit].decode("utf-8", errors="ignore")
    line_end = shown.rfind("\n")
    if line_end >= 0 and len(shown[:line_end].encode("utf-8")) >= limit * _LINE_CUT_SHARE:
        shown = shown[:line_end]
    shown = shown.rstrip()
    return shown, len(text) - len(shown)


def _plural(count: int, singular: str, plural: str) -> str:
    return f"{count} {singular if count == 1 else plural}"


def _turn_label(turn: RenderableTurn) -> str:
    if turn.kind == "setup":
        return "compaction summary" if turn.segment > 0 else "system prompt"
    normalized = turn.role.strip().lower()
    if normalized == INJECTED_ROLE:
        return INJECTED_ROLE
    return normalized or "message"


def _indent_block(content: str, *, prefix: str = "  ") -> list[str]:
    if not content:
        return [f"{prefix}(no output)"]
    return [f"{prefix}{line}" if line else prefix.rstrip() for line in content.splitlines()]


def format_tool_call(tool_call: ToolCall, *, max_detail_chars: int | None) -> str:
    """Compact ``verb target`` representation of a tool call."""
    name = tool_call.name
    detail = " ".join(tool_call.body.split())
    if max_detail_chars is not None and len(detail) > max_detail_chars:
        detail = f"{detail[: max_detail_chars - 3].rstrip()}..."
    if name == "stdin":
        return "(stdin)"
    return f"{name} {detail}" if detail else name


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


def render_item_block(
    item: RenderableItem,
    *,
    readable: Readable,
    whole: bool,
    raw: bool,
) -> str:
    """Render one item (``N.K``) for ``--expand N``, ``--expand N.K``, ``--full`` or ``--raw``."""
    if raw:
        lines = [f"[{item.number} · {item.role}]"]
        if item.content:
            lines.append(item.content)
        if item.tool_result is not None:
            lines.append(
                f"[tool_result]\n{item.tool_result}" if item.tool_result else "[tool_result]"
            )
        return "\n".join(lines)

    if item.tool_call is not None:
        max_chars = None if whole else _TOOL_LINE_MAX_CHARS
        header = f"[{item.number}] {format_tool_call(item.tool_call, max_detail_chars=max_chars)}"
        lines = [header]
        if item.tool_result is not None:
            if whole:
                lines.extend(_indent_block(readable(item.tool_result)))
            else:
                lines.extend(_collapsed_tool_result(item.tool_call, item.tool_result, readable))
        elif whole:
            lines.append("  (no result)")
        return "\n".join(lines)

    if item.tool_result is not None:
        if whole:
            return "\n".join(
                [f"[{item.number}] (tool output)", *_indent_block(readable(item.tool_result))]
            )
        first = _preview_first_line(item.tool_result, readable) or "(no output)"
        return f"[{item.number}] (tool output): {first}"

    body = readable(item.content)
    lines = [f"[{item.number}] {item.role}"]
    if body:
        lines.append(body)
    return "\n".join(lines)


def render_tool_lines_for_turn(turn: RenderableTurn, *, whole: bool) -> list[str]:
    """One ``N.K verb target`` line per tool call in ``turn`` (for ``--tools``)."""
    max_chars = None if whole else _TOOL_LINE_MAX_CHARS
    lines: list[str] = []
    for item in turn.items:
        if item.tool_call is not None:
            lines.append(
                f"{item.number} {format_tool_call(item.tool_call, max_detail_chars=max_chars)}"
            )
    return lines


def _raw_turn_block(turn: RenderableTurn) -> str:
    heading = (
        f"--- {turn.index} [segment {turn.segment} · "
        f"messages {turn.segment_start_message}-{turn.segment_end_message}] "
        f"[{turn.role}] ---"
    )
    if not turn.items:
        return f"{heading}\n{turn.content}" if turn.content else heading
    rendered_items = [
        render_item_block(item, readable=lambda s: s, whole=True, raw=True) for item in turn.items
    ]
    return "\n\n".join([heading, *rendered_items])


def _full_turn_block(turn: RenderableTurn, *, readable: Readable) -> str:
    heading = f"[{turn.index}] {_turn_label(turn)}"
    if not turn.items:
        body = readable(turn.content)
        return f"{heading}\n{body}" if body else heading
    rendered_items = [
        render_item_block(item, readable=readable, whole=False, raw=False) for item in turn.items
    ]
    return "\n\n".join([heading, *rendered_items])


def _hidden_line(
    *,
    earlier_messages: int = 0,
    tool_calls: int = 0,
    injected_messages: int = 0,
    annotations: int = 0,
    expand_command: str,
) -> str | None:
    parts: list[str] = []
    if earlier_messages:
        parts.append(_plural(earlier_messages, "earlier message", "earlier messages"))
    if tool_calls:
        parts.append(_plural(tool_calls, "tool call", "tool calls"))
    if injected_messages:
        parts.append(_plural(injected_messages, "injected message", "injected messages"))
    if annotations:
        parts.append(_plural(annotations, "annotation", "annotations"))
    if not parts:
        return None
    return f"({', '.join(parts)}: {expand_command})"


def render_turn_block(
    turn: RenderableTurn,
    *,
    readable: Readable,
    expand_command: str,
    open_setup_command: str,
    whole_setup: bool,
    full: bool,
    raw: bool,
) -> str:
    """Render one turn for the default, ``--user``, ``--full``, or ``--raw`` page."""
    if raw:
        return _raw_turn_block(turn)
    if full:
        return _full_turn_block(turn, readable=readable)

    heading = f"[{turn.index}] {_turn_label(turn)}"

    if turn.kind == "setup":
        body = readable(turn.content)
        lines = [heading]
        if whole_setup:
            if body:
                lines.append(body)
        else:
            shown, omitted = cut_text(body, SETUP_PREVIEW_BYTES)
            if shown:
                lines.append(shown)
            if omitted:
                lines.append(f"[+{omitted:,} chars: {open_setup_command}]")
        injected_count = sum(
            1 for it in turn.items if it.role == INJECTED_ROLE and readable(it.content)
        )
        if injected_count:
            hidden = _hidden_line(injected_messages=injected_count, expand_command=expand_command)
            if hidden:
                lines.append(hidden)
        return "\n".join(lines)

    if turn.role == "user":
        user_texts = [
            text for it in turn.items if it.role == "user" and (text := readable(it.content))
        ]
        injected_count = sum(
            1 for it in turn.items if it.role == INJECTED_ROLE and readable(it.content)
        )
        lines = [heading]
        if user_texts:
            lines.append("\n\n".join(user_texts))
        hidden = _hidden_line(injected_messages=injected_count, expand_command=expand_command)
        if hidden:
            lines.append(hidden)
        return "\n".join(lines)

    if turn.role == INJECTED_ROLE:
        texts = [text for it in turn.items if (text := readable(it.content))]
        lines = [heading]
        if texts:
            lines.append("\n\n".join(texts))
        return "\n".join(lines)

    # Assistant turn: last assistant text whole, with one line counting hidden work;
    # if no assistant text, short summary of up to 5 tool calls.
    assistant_texts: list[str] = []
    tools: list[RenderableItem] = []
    injected_count = 0
    annotations: list[str] = []
    for it in turn.items:
        if it.tool_call is not None or it.tool_result is not None:
            tools.append(it)
        elif it.role == INJECTED_ROLE:
            if readable(it.content):
                injected_count += 1
        elif it.role == "annotation":
            if text := readable(it.content):
                annotations.append(text)
        elif text := readable(it.content):
            assistant_texts.append(text)

    lines = [heading]
    if assistant_texts:
        lines.append(assistant_texts[-1])
        hidden = _hidden_line(
            earlier_messages=len(assistant_texts) - 1,
            tool_calls=len(tools),
            injected_messages=injected_count,
            annotations=len(annotations),
            expand_command=expand_command,
        )
        if hidden:
            lines.append(hidden)
        return "\n".join(lines)

    if tools:
        tool_labels: list[str] = []
        for it in tools[:_TOOL_SUMMARY_MAX_ITEMS]:
            if it.tool_call is not None:
                tool_labels.append(
                    format_tool_call(it.tool_call, max_detail_chars=_TOOL_SUMMARY_DETAIL_MAX_CHARS)
                )
            else:
                tool_labels.append("(tool output)")
        if len(tools) > _TOOL_SUMMARY_MAX_ITEMS:
            tool_labels.append(f"+{len(tools) - _TOOL_SUMMARY_MAX_ITEMS} more")
        lines.append(" · ".join(tool_labels))
        hidden = _hidden_line(
            injected_messages=injected_count,
            annotations=len(annotations),
            expand_command=expand_command,
        )
        lines.append(hidden or f"({expand_command})")
        return "\n".join(lines)

    if annotations:
        lines.append("\n\n".join(annotations))
        hidden = _hidden_line(injected_messages=injected_count, expand_command=expand_command)
        if hidden:
            lines.append(hidden)
        return "\n".join(lines)

    hidden = _hidden_line(injected_messages=injected_count, expand_command=expand_command)
    if hidden:
        lines.append(hidden)
    return "\n".join(lines)


def render_log_page(page: LogPage) -> str:
    lines: list[str] = [page.title, *page.header_lines]
    for block in page.blocks:
        lines.extend(["", block])
    if page.footer:
        lines.append("")
        lines.extend(page.footer)
    if page.hints:
        lines.append("")
        lines.extend(page.hints)
    return "\n".join(lines)


__all__ = [
    "SETUP_PREVIEW_BYTES",
    "LogPage",
    "RenderableItem",
    "RenderableTurn",
    "cut_text",
    "format_tool_call",
    "readable_text",
    "render_item_block",
    "render_log_page",
    "render_tool_lines_for_turn",
    "render_turn_block",
]
