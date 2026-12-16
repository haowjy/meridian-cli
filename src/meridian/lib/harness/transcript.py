from __future__ import annotations

import json
from collections.abc import Callable, Generator, Iterable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, NamedTuple, Protocol, cast

from meridian.lib.harness.extractors.base import normalize_harness_event_type
from meridian.lib.harness.injected_marker import is_marked
from meridian.lib.harness.opencode_transcript import (
    OpenCodeStorageTranscriptProvider,
    OpenCodeV2StorageTranscriptProvider,
    interpret_opencode_record,
    interpret_opencode_v2_record,
)
from meridian.lib.harness.pi_journal import is_pi_journal_entry_type, pi_context_edit_annotation
from meridian.lib.harness.transcript_frame import (
    FrameStream,
    TranscriptReadPaused,
    TranscriptValidation,
    read_jsonl_frame,
)
from meridian.lib.state.paths import LAUNCH_FILE_NAMES
from meridian.lib.utils.json_shapes import json_object

_TRANSCRIPT_TEXT_KEYS: tuple[str, ...] = (
    "text",
    "content",
    "message",
    "output",
    "toolUseResult",
)
_MAX_PREVIEW = 120


class ToolCall(NamedTuple):
    """Normalized tool invocation — harness-agnostic."""

    name: str  # Canonical lowercase name: bash, read, write, edit, grep, stdin, ...
    body: str  # Extracted meaningful payload: command string, file path, pattern, etc.
    input: str | None = None  # Full call input (compact JSON or raw argument text), when available.


class TranscriptMessage(NamedTuple):
    role: str
    content: str
    tool_call: ToolCall | None = None
    is_tool_result: bool = False
    kind: Literal["interaction", "annotation"] = "interaction"
    tool_call_id: str | None = None


class TranscriptParseResult(NamedTuple):
    segments: list[list[TranscriptMessage]]
    total_compactions: int
    segment_setups: tuple[str | None, ...]
    consumed_setup_event_indexes: tuple[int, ...] = ()
    rendering_reason: str | None = None


class NormalizedTranscriptEvent(NamedTuple):
    messages: list[TranscriptMessage]
    boundary: bool = False
    consumed_setup: bool = False
    rendering_reason: str | None = None
    # Instructions the harness delivered inside this event; the segment's setup when it has none.
    setup: str | None = None


class TranscriptEventParser(Protocol):
    """Family parser for one transcript event dictionary."""

    def parse(self, event: dict[str, object]) -> NormalizedTranscriptEvent: ...

    def display(self, text: str) -> str:
        """A message's text made readable for ``session log`` and ``export``: the harness's
        own markup rendered or dropped. ``--raw``, JSON and search keep the stored text."""
        return text


class TranscriptProvider(Protocol):
    """Provider that loads structured event dictionaries from transcript files."""

    def supports(self, path: Path) -> bool: ...

    def iter_events(
        self,
        path: Path,
        *,
        current: Callable[[], bool] | None = None,
        validation: TranscriptValidation | None = None,
    ) -> Iterator[dict[str, object]]: ...


def text_from_value(value: object) -> str:
    if isinstance(value, str):
        return value.strip()

    if isinstance(value, list):
        payload = cast("list[object]", value)
        parts = [text_from_value(item) for item in payload]
        return "\n".join(part for part in parts if part).strip()

    if isinstance(value, dict):
        payload = cast("dict[str, object]", value)
        parts: list[str] = []
        for key in _TRANSCRIPT_TEXT_KEYS:
            if key not in payload:
                continue
            text = text_from_value(payload[key])
            if text:
                parts.append(text)
        return "\n".join(parts).strip()

    return ""


def preview(value: str, *, limit: int = _MAX_PREVIEW) -> str:
    compact = " ".join(value.split())
    if len(compact) <= limit:
        return compact
    return f"{compact[: limit - 3].rstrip()}..."


_EXEC_TOOL_NAMES = frozenset({"exec_command", "shell", "terminal", "run_command"})

_STDIN_TOOL_NAMES: frozenset[str] = frozenset({"write_stdin"})

_TOOL_BODY_KEYS = ("file_path", "path", "command", "pattern", "description", "skill")


def normalize_tool(name: str, body: str, *, full_input: str | None = None) -> ToolCall:
    lowered = name.strip().lower()

    if lowered == "bash":
        return ToolCall(name="bash", body=body, input=full_input)
    if lowered in _EXEC_TOOL_NAMES:
        extracted = _extract_json_field(body, "cmd")
        return ToolCall(name="bash", body=extracted or body, input=full_input)

    if lowered in _STDIN_TOOL_NAMES:
        return ToolCall(name="stdin", body="", input=full_input)

    for verb in ("read", "write", "edit", "grep"):
        if lowered == verb:
            return ToolCall(name=verb, body=body, input=full_input)

    return ToolCall(name=lowered or "tool", body=body, input=full_input)


def _extract_json_field(body: str, field: str) -> str | None:
    try:
        parsed: object = json.loads(body)
        if isinstance(parsed, dict):
            value: object = cast("dict[str, object]", parsed).get(field)
            if isinstance(value, str) and value.strip():
                return value.strip()
    except (json.JSONDecodeError, TypeError, ValueError):
        pass
    return None


def _tool_input_body(tool_input: object) -> str:
    """The argument that says what a call is about: its path, command, pattern, ..."""
    if not isinstance(tool_input, dict):
        return ""
    input_payload = cast("dict[str, object]", tool_input)
    for key in _TOOL_BODY_KEYS:
        value = input_payload.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return ""


def _tool_summary(
    block: dict[str, object], body: str, *, full_input: str | None = None
) -> tuple[str, ToolCall]:
    name = str(block.get("name", "tool")).strip() or "tool"
    marker = f"[tool: {name} {preview(body)}]" if body else f"[tool: {name}]"
    return marker, normalize_tool(name, body, full_input=full_input)


def _tool_use_summary(block: dict[str, object]) -> tuple[str, ToolCall]:
    raw_input = block.get("input")
    return _tool_summary(
        block,
        _tool_arguments_body(raw_input),
        full_input=_tool_full_input(raw_input),
    )


def _tool_result_summary(block: dict[str, object]) -> str:
    content = text_from_value(block.get("content"))
    if not content:
        return "[tool_result]"
    return f"[tool_result] {content}"


def _normalize_message_text(value: str) -> str:
    return value.strip()


def _call_id(mapping: dict[str, object], *keys: str) -> str | None:
    for key in keys:
        value = mapping.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return None


def _extract_claude_content(role: str, content: object, text_role: str) -> list[TranscriptMessage]:
    """``text_role`` labels plain text; tool calls and results keep ``role``."""
    messages: list[TranscriptMessage] = []

    if isinstance(content, str):
        text = _normalize_message_text(content)
        if text:
            messages.append(TranscriptMessage(role=text_role, content=text))
        return messages

    if not isinstance(content, list):
        text = text_from_value(content)
        if text:
            messages.append(TranscriptMessage(role=text_role, content=text))
        return messages

    blocks = cast("list[object]", content)
    for item in blocks:
        if not isinstance(item, dict):
            text = text_from_value(item)
            if text:
                messages.append(TranscriptMessage(role=text_role, content=text))
            continue

        block = cast("dict[str, object]", item)
        block_type = str(block.get("type", "")).strip().lower()
        if block_type == "text":
            text = text_from_value(block.get("text"))
            if text:
                messages.append(TranscriptMessage(role=text_role, content=text))
            continue
        if role == "assistant" and block_type == "tool_use":
            marker, tool_call = _tool_use_summary(block)
            messages.append(
                TranscriptMessage(
                    role=role,
                    content=marker,
                    tool_call=tool_call,
                    tool_call_id=_call_id(block, "id", "tool_use_id"),
                )
            )
            continue
        if role == "assistant" and block_type in {"toolcall", "function_call", "functioncall"}:
            marker, tool_call = _pi_tool_call_summary(block)
            messages.append(
                TranscriptMessage(
                    role=role,
                    content=marker,
                    tool_call=tool_call,
                    tool_call_id=_call_id(block, "id", "call_id", "toolCallId"),
                )
            )
            continue
        if role == "user" and block_type == "tool_result":
            messages.append(
                TranscriptMessage(
                    role=role,
                    content=_tool_result_summary(block),
                    is_tool_result=True,
                    tool_call_id=_call_id(block, "tool_use_id", "call_id", "toolCallId"),
                )
            )
            continue

        text = text_from_value(block)
        if text:
            messages.append(TranscriptMessage(role=text_role, content=text))

    return messages


# Role of a user-role message that something other than the user wrote: a plugin, hook,
# scheduler, task notification, peer agent or the harness. Hidden from the conversation view.
INJECTED_ROLE = "injected"


def _claude_injected_role(record: dict[str, object]) -> str:
    """Claude tags who produced a user-role event: ``origin.kind`` is ``human`` for typed text."""
    origin = record.get("origin")
    kind = cast("dict[str, object]", origin).get("kind") if isinstance(origin, dict) else None
    injected = record.get("isMeta") is True or (kind is not None and kind != "human")
    return INJECTED_ROLE if injected else "user"


def _classify_marked(messages: list[TranscriptMessage]) -> list[TranscriptMessage]:
    """A user-role message Meridian sent in carries its marker, whatever the harness."""
    return [
        message._replace(role=INJECTED_ROLE)
        if message.role == "user" and not message.is_tool_result and is_marked(message.content)
        else message
        for message in messages
    ]


def _extract_claude_queued_prompt(event: dict[str, object]) -> list[TranscriptMessage]:
    """A message sent mid-turn: Claude stores it as an attachment, not a user event."""
    attachment = event.get("attachment")
    if not isinstance(attachment, dict):
        return []
    payload = cast("dict[str, object]", attachment)
    mode = payload.get("commandMode")
    if payload.get("type") != "queued_command" or mode not in {"prompt", "task-notification"}:
        return []
    text = text_from_value(payload.get("prompt"))
    role = _claude_injected_role(payload) if mode == "prompt" else INJECTED_ROLE
    return [TranscriptMessage(role=role, content=text)] if text else []


def _json_preview_payload(value: object) -> str:
    if isinstance(value, str):
        return value.strip()
    try:
        return json.dumps(value, sort_keys=True, separators=(",", ":"))
    except TypeError:
        return text_from_value(value)


def _tool_full_input(arguments: object) -> str | None:
    if arguments is None:
        return None
    if isinstance(arguments, str):
        stripped = arguments.strip()
        return stripped or None
    if not arguments:
        return None
    return _json_preview_payload(arguments) or None


def _tool_arguments_body(arguments: object) -> str:
    # A tool with none of the known argument keys (an MCP or extension tool) keeps its
    # arguments as JSON, so a call such as ``mcp__meridian__meridian`` still says what it did.
    if not arguments:
        return ""
    return _tool_input_body(arguments) or _json_preview_payload(arguments)


def _pi_tool_call_summary(block: dict[str, object]) -> tuple[str, ToolCall]:
    raw_args = block.get("arguments")
    return _tool_summary(
        block,
        _tool_arguments_body(raw_args),
        full_input=_tool_full_input(raw_args),
    )


def _extract_pi_message_event(payload: dict[str, object]) -> NormalizedTranscriptEvent:
    """Interpret supported Pi material and diagnose omissions in the same pass."""
    raw_message = payload.get("message")
    if not isinstance(raw_message, dict):
        return NormalizedTranscriptEvent(
            [], rendering_reason="Malformed Pi message; rendering is incomplete."
        )
    message = cast("dict[str, object]", raw_message)
    role = str(message.get("role", "")).strip().lower()
    reason = "Malformed Pi message content; rendering is incomplete."
    if role == "bashexecution":
        command, output = message.get("command"), message.get("output")
        if not isinstance(command, str) or not isinstance(output, str):
            return NormalizedTranscriptEvent([], rendering_reason=reason)
        return NormalizedTranscriptEvent(
            [
                TranscriptMessage(
                    "user",
                    f"[tool: bash {command}]",
                    ToolCall("bash", command, command or None),
                ),
                TranscriptMessage("user", f"[tool_result] {output}", is_tool_result=True),
            ]
        )
    if role not in {"assistant", "user", "system", "custom", "toolresult", "tool_result"}:
        return NormalizedTranscriptEvent(
            [], rendering_reason="Unsupported Pi message role; rendering is incomplete."
        )
    content = message.get("content")
    if not isinstance(content, (str, list)):
        return NormalizedTranscriptEvent([], rendering_reason=reason)
    blocks: list[object] = (
        [{"type": "text", "text": content}]
        if isinstance(content, str)
        else cast("list[object]", content)
    )
    messages: list[TranscriptMessage] = []
    rendering_reason: str | None = None
    rendered_role = (
        INJECTED_ROLE
        if role == "custom"
        else "user"
        if role in {"toolresult", "tool_result"}
        else role
    )
    for item in blocks:
        if not isinstance(item, dict):
            rendering_reason = reason
            continue
        block = cast("dict[str, object]", item)
        block_type = block.get("type")
        if block_type == "text":
            text = block.get("text")
            if not isinstance(text, str):
                rendering_reason = reason
            elif text.strip():
                messages.append(TranscriptMessage(rendered_role, text.strip()))
        elif block_type == "thinking" and role == "assistant":
            if not isinstance(block.get("thinking"), str):
                rendering_reason = reason
        elif block_type == "toolCall" and role == "assistant":
            name = block.get("name")
            if (
                not isinstance(name, str)
                or not name.strip()
                or not isinstance(block.get("arguments"), dict)
            ):
                rendering_reason = reason
                continue
            marker, tool = _pi_tool_call_summary(block)
            messages.append(
                TranscriptMessage(
                    "assistant",
                    marker,
                    tool,
                    tool_call_id=_call_id(block, "id", "toolCallId", "call_id"),
                )
            )
        else:
            rendering_reason = "Unsupported Pi message content; rendering is incomplete."
    if role in {"toolresult", "tool_result"} and (messages or rendering_reason is None):
        text = "\n".join(message.content for message in messages)
        messages = [
            TranscriptMessage(
                "user",
                f"[tool_result] {text}".strip(),
                is_tool_result=True,
                tool_call_id=_call_id(message, "toolCallId", "tool_call_id", "call_id"),
            )
        ]
    return NormalizedTranscriptEvent(messages, rendering_reason=rendering_reason)


# Codex delivers its own context as user-role messages; they are not the user's words.
# Codex writes "# AGENTS.md instructions for <dir>" for a project file, and the bare
# heading for the global one when the cwd has none.
_CODEX_INJECTED_CONTEXT_PREFIXES = ("# AGENTS.md instructions", "<environment_context>")


def _extract_codex_response_item(payload: dict[str, object]) -> list[TranscriptMessage]:
    item_type = str(payload.get("type", "")).strip().lower()
    if item_type == "message":
        role = str(payload.get("role", "assistant")).strip().lower() or "assistant"
        content = payload.get("content")
        messages: list[TranscriptMessage] = []
        if isinstance(content, list):
            blocks = cast("list[object]", content)
            for block in blocks:
                if not isinstance(block, dict):
                    text = text_from_value(block)
                    if text:
                        messages.append(TranscriptMessage(role=role, content=text))
                    continue
                block_payload = cast("dict[str, object]", block)
                block_type = str(block_payload.get("type", "")).strip().lower()
                if block_type in {"input_text", "output_text", "text"}:
                    text = text_from_value(block_payload.get("text"))
                    if text:
                        messages.append(TranscriptMessage(role=role, content=text))
                    continue
                text = text_from_value(block_payload)
                if text:
                    messages.append(TranscriptMessage(role=role, content=text))
        else:
            text = text_from_value(content)
            if text:
                messages.append(TranscriptMessage(role=role, content=text))
        if not messages:
            fallback = text_from_value(payload.get("text"))
            if fallback:
                messages.append(TranscriptMessage(role=role, content=fallback))
        if role == "user":
            messages = [
                message._replace(role=INJECTED_ROLE)
                if message.content.startswith(_CODEX_INJECTED_CONTEXT_PREFIXES)
                else message
                for message in messages
            ]
        return messages

    if item_type in {"function_call", "custom_tool_call"}:
        name = str(payload.get("name", "tool")).strip() or "tool"
        if "arguments" in payload and "input" in payload:
            arguments = text_from_value(payload.get("arguments"))
            full_input = _tool_full_input(payload.get("input"))
        else:
            raw_args = payload.get("arguments") if "arguments" in payload else payload.get("input")
            arguments = text_from_value(raw_args)
            full_input = _tool_full_input(raw_args)
        tool_call = normalize_tool(name, arguments, full_input=full_input)
        rendered = f"[tool: {name}]"
        if arguments:
            rendered = f"[tool: {name} {preview(arguments)}]"
        return [
            TranscriptMessage(
                role="assistant",
                content=rendered,
                tool_call=tool_call,
                tool_call_id=_call_id(payload, "call_id", "callID", "id"),
            )
        ]

    if item_type in {"function_call_output", "custom_tool_call_output"}:
        output = text_from_value(payload.get("output"))
        call_id = _call_id(payload, "call_id", "callID", "id")
        if output:
            return [
                TranscriptMessage(
                    role="user",
                    content=f"[tool_result] {output}",
                    is_tool_result=True,
                    tool_call_id=call_id,
                )
            ]
        return [
            TranscriptMessage(
                role="user",
                content="[tool_result]",
                is_tool_result=True,
                tool_call_id=call_id,
            )
        ]

    return []


def _extract_codex_exec_item(item: dict[str, object]) -> list[TranscriptMessage]:
    item_type = str(item.get("type", "")).strip().lower().replace("_", "").replace("-", "")
    if item_type == "agentmessage":
        text = text_from_value(item.get("text"))
        if not text:
            return []
        return [TranscriptMessage(role="assistant", content=text)]

    if item_type == "commandexecution":
        output = text_from_value(item.get("aggregated_output") or item.get("aggregatedOutput"))
        command = text_from_value(item.get("command"))
        if output:
            return [
                TranscriptMessage(
                    role="user",
                    content=f"[tool_result] {output}",
                    is_tool_result=True,
                )
            ]
        if command:
            tool_call = ToolCall(name="bash", body=command, input=command)
            return [
                TranscriptMessage(
                    role="assistant",
                    content=f"[tool: bash {preview(command)}]",
                    tool_call=tool_call,
                )
            ]

    return []


class DefaultTranscriptEventParser(TranscriptEventParser):
    """Cross-harness event parser that normalizes Claude/Codex/OpenCode families."""

    def parse(self, event: dict[str, object]) -> NormalizedTranscriptEvent:
        event = _unwrap_seq_envelope(event)
        event_type = normalize_harness_event_type(event)

        is_boundary = (
            event_type == "system"
            and str(event.get("subtype", "")).strip().lower() == "compact_boundary"
        )

        if event_type == "progress":
            data = event.get("data")
            if isinstance(data, dict):
                nested_message = cast("dict[str, object]", data).get("message")
                if isinstance(nested_message, dict):
                    nested = self.parse(cast("dict[str, object]", nested_message))
                    return nested._replace(boundary=is_boundary or nested.boundary)
            return NormalizedTranscriptEvent([], is_boundary)

        if event_type in {"assistant", "user"}:
            role = event_type
            text_role = _claude_injected_role(event) if role == "user" else role
            message = event.get("message")
            if isinstance(message, dict):
                content = cast("dict[str, object]", message).get("content")
                extracted = _extract_claude_content(role, content, text_role)
                if extracted:
                    return NormalizedTranscriptEvent(extracted, is_boundary)
            extracted = _extract_claude_content(role, event.get("content"), text_role)
            if extracted:
                return NormalizedTranscriptEvent(extracted, is_boundary)
            raw_text = message if isinstance(message, str) else event.get("text")
            text = text_from_value(raw_text)
            if text:
                return NormalizedTranscriptEvent(
                    [TranscriptMessage(role=text_role, content=text)], is_boundary
                )
            fallback_text = text_from_value(event.get("tool_use_result"))
            if role == "user" and fallback_text:
                return NormalizedTranscriptEvent(
                    [
                        TranscriptMessage(
                            role="user",
                            content=f"[tool_result] {fallback_text}",
                            is_tool_result=True,
                        )
                    ],
                    is_boundary,
                )
            return NormalizedTranscriptEvent([], is_boundary)

        if event_type == "attachment":
            return NormalizedTranscriptEvent(_extract_claude_queued_prompt(event), is_boundary)

        if event_type == "response_item":
            raw_payload = event.get("payload")
            if isinstance(raw_payload, dict):
                extracted = _extract_codex_response_item(cast("dict[str, object]", raw_payload))
                return NormalizedTranscriptEvent(extracted, is_boundary)
            extracted = _extract_codex_response_item(event)
            return NormalizedTranscriptEvent(extracted, is_boundary)

        if event_type == "compacted":
            # Codex: `message` is the summary; a remote compaction leaves it empty and
            # keeps the summary encrypted in `replacement_history`.
            raw_payload = event.get("payload")
            summary = (
                text_from_value(cast("dict[str, object]", raw_payload).get("message"))
                if isinstance(raw_payload, dict)
                else ""
            )
            handoff = [TranscriptMessage(role="assistant", content=summary)] if summary else []
            return NormalizedTranscriptEvent(handoff, boundary=True)

        if event_type == "item.completed":
            item = event.get("item")
            if isinstance(item, dict):
                return NormalizedTranscriptEvent(
                    _extract_codex_exec_item(cast("dict[str, object]", item)), is_boundary
                )
            return NormalizedTranscriptEvent([], is_boundary)

        if event_type == "message_end" or (event_type == "message" and "message" in event):
            return _extract_pi_message_event(event)
        if event_type == "custom_message":
            return _extract_pi_message_event(
                {"message": {"role": "custom", "content": event.get("content")}}
            )

        role = str(event.get("role", "")).strip().lower()
        if role in {"assistant", "user", "system", INJECTED_ROLE}:
            text = text_from_value(event.get("content"))
            if text:
                return NormalizedTranscriptEvent(
                    [TranscriptMessage(role=role, content=text)], is_boundary
                )

        return NormalizedTranscriptEvent([], is_boundary)


class JsonlTranscriptProvider(TranscriptProvider):
    """Generic JSONL provider for harness-native transcript files."""

    def supports(self, path: Path) -> bool:
        return path.name != LAUNCH_FILE_NAMES.history

    def iter_events(
        self,
        path: Path,
        *,
        current: Callable[[], bool] | None = None,
        validation: TranscriptValidation | None = None,
    ) -> Iterator[dict[str, object]]:
        yield from _iter_json_events(path, current=current, validation=validation)


class _CountedStream:
    """Charge raw source bytes, including snapshot envelopes, without re-encoding events."""

    def __init__(self, stream: FrameStream, consume: Callable[[int], None]) -> None:
        self.stream = stream
        self.consume = consume

    def readline(self, size: int | None = -1, /) -> bytes:
        raw = self.stream.readline(size)
        self.consume(len(raw))
        return raw

    def tell(self) -> int:
        return self.stream.tell()


def _iter_json_events(
    path: Path,
    *,
    current: Callable[[], bool] | None = None,
    validation: TranscriptValidation | None = None,
    consume: Callable[[int], None] | None = None,
) -> Iterator[dict[str, object]]:
    with path.open("rb") as handle:
        stream = _CountedStream(handle, consume) if consume else handle
        while True:
            raw = read_jsonl_frame(stream, current=current)
            if not raw:
                return
            stripped = raw.strip()
            if not raw.endswith(b"\n"):
                return
            if not stripped:
                continue
            try:
                payload_obj = json.loads(stripped.decode("utf-8", errors="ignore"))
            except json.JSONDecodeError:
                continue
            if isinstance(payload_obj, dict):
                yield cast("dict[str, object]", payload_obj)
                continue
            if isinstance(payload_obj, list):
                for item in cast("list[object]", payload_obj):
                    if isinstance(item, dict):
                        yield cast("dict[str, object]", item)


_TRANSCRIPT_PROVIDERS: tuple[TranscriptProvider, ...] = (
    OpenCodeV2StorageTranscriptProvider(
        iter_json_events=_iter_json_events,
    ),
    OpenCodeStorageTranscriptProvider(
        iter_json_events=_iter_json_events,
    ),
    JsonlTranscriptProvider(),
)


def _provider_for_path(path: Path) -> TranscriptProvider:
    for provider in _TRANSCRIPT_PROVIDERS:
        if provider.supports(path):
            return provider
    raise ValueError("not a native transcript")


def _unwrap_seq_envelope(event: dict[str, object]) -> dict[str, object]:
    if "event_type" in event and isinstance(event.get("payload"), dict):
        nested = dict(cast("dict[str, object]", event["payload"]))
        if event["event_type"] != "retained/native":
            nested.setdefault("event_type", event["event_type"])
        return _unwrap_seq_envelope(nested)
    return event


def _join_message_content(messages: list[TranscriptMessage]) -> str | None:
    parts = [message.content.strip() for message in messages if message.content.strip()]
    if not parts:
        return None
    return "\n\n".join(parts).strip()


def _is_claude_compaction_boundary(event: dict[str, object]) -> bool:
    event_type = normalize_harness_event_type(event)
    subtype = str(event.get("subtype", "")).strip().lower()
    return event_type == "system" and subtype == "compact_boundary"


def _is_opencode_compaction_boundary(event: dict[str, object]) -> bool:
    part = event.get("part")
    if not isinstance(part, dict):
        return False
    part_payload = cast("dict[str, object]", part)
    return str(part_payload.get("type", "")).strip().lower() == "compaction"


def _extract_claude_system_prologue(event: dict[str, object]) -> str | None:
    event_type = normalize_harness_event_type(event)
    if event_type != "system":
        return None
    if _is_claude_compaction_boundary(event):
        return None
    return text_from_value(event.get("content")) or text_from_value(event.get("text")) or None


def _extract_opencode_db_system_prologue(event: dict[str, object]) -> str | None:
    return text_from_value(event.get("opencode_db_setup")) or None


def _extract_claude_boundary_handoff(event: dict[str, object]) -> str | None:
    if not _is_claude_compaction_boundary(event):
        return None
    return (
        text_from_value(event.get("summary"))
        or text_from_value(event.get("handoff"))
        or text_from_value(event.get("content"))
        or None
    )


def _extract_claude_follow_on_handoff(
    event: dict[str, object],
    extracted_messages: list[TranscriptMessage],
) -> str | None:
    if normalize_harness_event_type(event) != "user":
        return None
    if not (event.get("isSynthetic") or event.get("isCompactSummary")):
        return None
    return _join_message_content(extracted_messages)


def _extract_opencode_follow_on_handoff(
    event: dict[str, object],
    extracted_messages: list[TranscriptMessage],
) -> str | None:
    role = str(event.get("role", "")).strip().lower()
    mode = str(event.get("mode", "")).strip().lower()
    agent = str(event.get("agent", "")).strip().lower()
    if role != "assistant" or mode != "compaction" or agent != "compaction":
        return None

    part_texts: list[str] = []
    for key in ("part", "parts"):
        value = event.get(key)
        if isinstance(value, dict):
            part_payload = cast("dict[str, object]", value)
            if str(part_payload.get("type", "")).strip().lower() == "text":
                text = text_from_value(part_payload.get("text"))
                if text:
                    part_texts.append(text)
        elif isinstance(value, list):
            for item in cast("list[object]", value):
                if not isinstance(item, dict):
                    continue
                part_payload = cast("dict[str, object]", item)
                if str(part_payload.get("type", "")).strip().lower() != "text":
                    continue
                text = text_from_value(part_payload.get("text"))
                if text:
                    part_texts.append(text)

    if part_texts:
        return "\n".join(part_texts).strip()
    return _join_message_content(extracted_messages)


@dataclass
class TranscriptNormalizer:
    """Canonical resumable setup/compaction interpretation, independent of accumulation."""

    setup: str | None = None
    pending_summary: str | None = None
    pi_session: bool = False
    pi_previous_entry_id: str | None = None
    rendering_reason: str | None = None
    opencode_user_seen: bool = False

    def feed(
        self, event: dict[str, object], parser: TranscriptEventParser
    ) -> NormalizedTranscriptEvent:
        normalized_event = _unwrap_seq_envelope(event)
        opencode_record = normalized_event.get("record")
        if opencode_record in ("opencode.transcript", "opencode.transcript.v2"):
            include_user_setup = not self.opencode_user_seen
            if opencode_record == "opencode.transcript.v2":
                events, is_user, reason = interpret_opencode_v2_record(
                    normalized_event, include_user_setup=include_user_setup
                )
            else:
                events, is_user, reason = interpret_opencode_record(
                    normalized_event, include_user_setup=include_user_setup
                )
            self.opencode_user_seen |= is_user
            self.rendering_reason = reason or self.rendering_reason
            messages: list[TranscriptMessage] = []
            boundary = consumed_setup = False
            for projected in events:
                normalized = self.feed(projected, parser)
                messages.extend(normalized.messages)
                boundary |= normalized.boundary
                consumed_setup |= normalized.consumed_setup
            return NormalizedTranscriptEvent(messages, boundary, consumed_setup)
        extracted = parser.parse(event)
        messages, parser_boundary = _classify_marked(extracted.messages), extracted.boundary
        self.rendering_reason = extracted.rendering_reason or self.rendering_reason
        event_type = normalized_event.get("type")
        if (
            event_type == "session"
            and isinstance(normalized_event.get("id"), str)
            and "cwd" in normalized_event
        ):
            self.pi_session = True
            self.pi_previous_entry_id = None
            version = normalized_event.get("version", 1)
            if type(version) is not int or version not in (1, 2, 3):
                self.rendering_reason = "Unsupported Pi session version; rendering is incomplete."
            return NormalizedTranscriptEvent([])
        if self.pi_session and not isinstance(event_type, str):
            self.rendering_reason = "Unsupported Pi journal entry; rendering is incomplete."
        entry_id = normalized_event.get("id")
        pi_entry = self.pi_session and isinstance(event_type, str)
        native_pi_entry = (
            isinstance(event_type, str)
            and is_pi_journal_entry_type(event_type)
            and isinstance(entry_id, str)
            and "parentId" in normalized_event
        )
        if native_pi_entry and len(cast("str", entry_id)) > 128:
            self.pi_previous_entry_id = None
            self.rendering_reason = "Unsupported Pi entry identity; rendering is incomplete."
        annotations: list[TranscriptMessage] = []
        if pi_entry:
            if not is_pi_journal_entry_type(event_type):
                self.rendering_reason = "Unsupported Pi journal entry; rendering is incomplete."
            if (
                isinstance(entry_id, str)
                and len(entry_id) <= 128
                and "parentId" in normalized_event
            ):
                if (
                    self.pi_previous_entry_id is not None
                    and normalized_event.get("parentId") != self.pi_previous_entry_id
                ):
                    annotations.append(
                        TranscriptMessage(
                            "annotation",
                            "Pi journal parent changed; continuing a different branch.",
                            kind="annotation",
                        )
                    )
                self.pi_previous_entry_id = entry_id
        if event_type == "context_edit" and pi_entry:
            annotation = pi_context_edit_annotation(normalized_event)
            annotations.append(TranscriptMessage("annotation", annotation, kind="annotation"))
        if pi_entry and event_type == "compaction":
            self.setup = text_from_value(normalized_event.get("summary")) or None
            self.pending_summary = None
            return NormalizedTranscriptEvent([], boundary=True)
        if pi_entry and event_type == "branch_summary":
            summary = text_from_value(normalized_event.get("summary"))
            annotations.append(
                TranscriptMessage("annotation", f"Pi branch summary:\n{summary}", kind="annotation")
            )
        if annotations:
            messages = [*annotations, *messages]
        opencode_boundary = _is_opencode_compaction_boundary(normalized_event)
        claude_boundary = _is_claude_compaction_boundary(normalized_event)
        if parser_boundary or opencode_boundary:
            # A parser that ends a segment with messages (agy's CHECKPOINT) hands over its summary.
            self.setup = (
                _extract_claude_boundary_handoff(normalized_event)
                if claude_boundary
                else None
                if opencode_boundary
                else _join_message_content(messages)
            )
            self.pending_summary = (
                ("claude" if claude_boundary else "opencode" if opencode_boundary else None)
                if self.setup is None
                else None
            )
            return NormalizedTranscriptEvent([], boundary=True)

        if self.pending_summary is not None or normalized_event.get("isCompactSummary"):
            setup = (
                _extract_opencode_follow_on_handoff(normalized_event, messages)
                if self.pending_summary == "opencode"
                else _extract_claude_follow_on_handoff(normalized_event, messages)
            )
            self.pending_summary = None
            if setup:
                self.setup = setup
                return NormalizedTranscriptEvent([], consumed_setup=True)

        if self.setup is None:
            self.setup = (
                extracted.setup
                or _extract_claude_system_prologue(normalized_event)
                or _extract_opencode_db_system_prologue(normalized_event)
            )
        return NormalizedTranscriptEvent(messages)


def _parse_events_with_prologues(
    events: Iterable[dict[str, object]],
    *,
    parser: TranscriptEventParser,
) -> TranscriptParseResult:
    segments: list[list[TranscriptMessage]] = [[]]
    segment_setups: list[str | None] = [None]
    consumed_setup_event_indexes: list[int] = []
    normalizer = TranscriptNormalizer()
    for event_index, event in enumerate(events):
        normalized = normalizer.feed(event, parser)
        if normalized.boundary:
            segments.append(list(normalized.messages))
            segment_setups.append(normalizer.setup)
        else:
            segment_setups[-1] = normalizer.setup
            segments[-1].extend(normalized.messages)
        if normalized.consumed_setup:
            consumed_setup_event_indexes.append(event_index)
    return TranscriptParseResult(
        segments=segments,
        total_compactions=len(segments) - 1,
        segment_setups=tuple(segment_setups),
        consumed_setup_event_indexes=tuple(consumed_setup_event_indexes),
        rendering_reason=normalizer.rendering_reason,
    )


def parse_transcript_events(
    events: Sequence[dict[str, object]],
    *,
    parser: TranscriptEventParser | None = None,
) -> tuple[list[list[TranscriptMessage]], int]:
    parsed = parse_transcript_events_with_prologues(events, parser=parser)
    return parsed.segments, parsed.total_compactions


def parse_transcript_events_with_prologues(
    events: Iterable[dict[str, object]],
    *,
    parser: TranscriptEventParser | None = None,
) -> TranscriptParseResult:
    resolved_parser = parser or DefaultTranscriptEventParser()
    return _parse_events_with_prologues(events, parser=resolved_parser)


def reject_runner_history(path: Path) -> None:
    """Explicit file reads must not reinterpret retired runner event streams."""
    _provider_for_path(path)
    with path.open("rb") as handle:
        first = handle.readline(64 * 1024 + 1)
    try:
        header = json.loads(first)
    except ValueError:
        return
    payload = json_object(header)
    if payload is not None and payload.get("record") == "meridian.transcript":
        raise ValueError("not a native transcript")


def iter_transcript_events(
    path: Path,
    *,
    validation: TranscriptValidation | None = None,
    current: Callable[[], bool] | None = None,
    consume: Callable[[int], None] | None = None,
) -> Generator[dict[str, object]]:
    try:
        provider = _provider_for_path(path)
        events = (
            _iter_json_events(path, current=current, validation=validation, consume=consume)
            if isinstance(provider, JsonlTranscriptProvider)
            else provider.iter_events(path, current=current, validation=validation)
        )
        yield from events
        if validation is not None:
            validation.state = "complete"
            validation.reason = None
    except TranscriptReadPaused:
        if validation is not None:
            validation.state = "partial"
            validation.reason = "Transcript read paused before complete EOF"
    except ValueError as exc:
        if validation is not None and validation.state != "corrupt":
            validation.state = "corrupt"
            validation.reason = str(exc)[:1024]
        raise


def parse_transcript_file(
    path: Path,
    *,
    parser: TranscriptEventParser | None = None,
) -> tuple[list[list[TranscriptMessage]], int]:
    parsed = parse_transcript_file_with_prologues(path, parser=parser)
    return parsed.segments, parsed.total_compactions


def parse_transcript_file_with_prologues(
    path: Path,
    *,
    parser: TranscriptEventParser | None = None,
) -> TranscriptParseResult:
    resolved_parser = parser or DefaultTranscriptEventParser()
    return _parse_events_with_prologues(iter_transcript_events(path), parser=resolved_parser)


__all__ = [
    "DefaultTranscriptEventParser",
    "JsonlTranscriptProvider",
    "OpenCodeStorageTranscriptProvider",
    "OpenCodeV2StorageTranscriptProvider",
    "ToolCall",
    "TranscriptEventParser",
    "TranscriptMessage",
    "TranscriptParseResult",
    "TranscriptProvider",
    "iter_transcript_events",
    "parse_transcript_events",
    "parse_transcript_events_with_prologues",
    "parse_transcript_file",
    "parse_transcript_file_with_prologues",
    "text_from_value",
]
