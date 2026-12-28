"""Reading ``agy``'s native transcript for ``session log``, search and ``--from``.

Google documents none of this format; it is what ``agy`` 1.5.13 (the only version seen)
writes to
``<store>/<conversation>/.system_generated/logs/transcript_full.jsonl`` while a turn runs and
keep after exit. ``transcript.jsonl`` beside it has the same steps with long fields cut
(``truncated_fields``), so only ``transcript_full.jsonl`` is read. One JSON object per step,
``step_index`` rising, ``type`` one of:

- ``USER_INPUT``: ``<USER_REQUEST>text</USER_REQUEST>`` plus metadata tags. ``source`` is
  ``USER_EXPLICIT`` for what the person typed, ``SYSTEM_SDK`` for a hook's injected step.
  A spawn's first one opens with Meridian's instructions (``agy/content.py``), which end
  at ``INSTRUCTIONS_END`` (before that marker existed, at the report instruction); they
  become the segment's setup, not the user's words.
- ``PLANNER_RESPONSE``: the model's ``content`` (may be null) and ``tool_calls``
  (``{name, args}``); its ``thinking`` is not rendered.
- ``GENERIC``: the result of a tool call, as ``content`` after ``Created At:`` lines.
- ``SYSTEM_MESSAGE``: text a hook or the harness injected, inside ``<SYSTEM_MESSAGE>``.
- ``CHECKPOINT``: the summary after a compaction. ``ERROR_MESSAGE``: a failed model call.

``context.py`` and the ``meridian-session`` hook's ``guard.sh`` match ``CHECKPOINT`` and
``SYSTEM_MESSAGE`` lines by their raw bytes; a format change for a newer ``agy`` updates all three.

An unknown ``type`` is skipped and flagged through ``rendering_reason``, so a newer ``agy``
never fails a read. The generic JSONL reader already drops malformed lines and an unfinished
last line.
"""

from __future__ import annotations

import json
import re
from collections.abc import Mapping
from datetime import datetime
from pathlib import Path
from typing import cast

from meridian.lib.harness.adapter import TranscriptFileFacts
from meridian.lib.harness.adapter_base import BaseNativeStoreReader
from meridian.lib.harness.agy.state import is_safe_id
from meridian.lib.harness.common import summed_tokens
from meridian.lib.harness.transcript import (
    INJECTED_ROLE,
    NormalizedTranscriptEvent,
    ToolCall,
    TranscriptEventParser,
    TranscriptMessage,
    normalize_tool,
    preview,
)
from meridian.lib.utils.jsonl import reverse_json_objects

# Tags on a line of their own: the system preamble mentions <SYSTEM_MESSAGE> inline.
_USER_REQUEST = re.compile(r"^<USER_REQUEST>\s*(.*)\s*^</USER_REQUEST>", re.DOTALL | re.MULTILINE)
_SYSTEM_MESSAGE = re.compile(
    r"^<SYSTEM_MESSAGE>\s*(.*)\s*^</SYSTEM_MESSAGE>", re.DOTALL | re.MULTILINE
)
_TOOL_RESULT_HEADER = re.compile(r"\A(?:(?:Created|Completed) At: [^\n]*\n)+")
# Argument names that carry what a tool call is about, in the order they are tried.
_BODY_KEYS = ("CommandLine", "Path", "query", "Prompt", "Message", "toolSummary")
_TOOL_KINDS = {
    "run_command": "bash",
    "read_file": "read",
    "write_file": "write",
    "edit_file": "edit",
}
_UNRECOGNISED = "Unrecognised Antigravity transcript entry; rendering is incomplete."
# The line ``agy/content.py`` writes between a spawn's instructions and its task.
INSTRUCTIONS_END = "<!-- meridian:instructions-end -->"
# What ended the instructions before that marker: the report instruction as builds up to
# 0.33.27 wrote it. Frozen here so rewording the live instruction leaves old transcripts
# splitting; never derive it from ``build_report_instruction()``.
_LEGACY_INSTRUCTIONS_END = (
    "# Report\n\n"
    "**IMPORTANT - Your final assistant message must be the run report.**\n\n"
    "Provide a plain markdown report in your final assistant message.\n\n"
    "Include: what was done, key decisions made, files created/modified, "
    "verification results, and any issues or blockers."
)


def _text(value: object) -> str:
    return value.strip() if isinstance(value, str) else ""


def _tagged(pattern: re.Pattern[str], text: str) -> str:
    found = pattern.search(text)
    return (found.group(1) if found else text).strip()


def _tool_call(raw: object) -> TranscriptMessage | None:
    if not isinstance(raw, dict):
        return None
    call = cast("dict[str, object]", raw)
    name = _text(call.get("name"))
    args = call.get("args")
    if not name:
        return None
    arguments = cast("dict[str, object]", args) if isinstance(args, dict) else {}
    full_input = json.dumps(arguments, sort_keys=True, separators=(",", ":")) if arguments else None
    if name == "call_mcp_tool":
        server, tool = _text(arguments.get("ServerName")), _text(arguments.get("ToolName"))
        body = json.dumps(arguments.get("Arguments"), sort_keys=True, separators=(",", ":"))
        tool_call = ToolCall("mcp", f"{server}.{tool} {body}", full_input)
    else:
        body = next((_text(arguments[key]) for key in _BODY_KEYS if _text(arguments.get(key))), "")
        kind = _TOOL_KINDS.get(name)
        tool_call = (
            ToolCall(kind, body, full_input)
            if kind is not None
            else normalize_tool(name, body, full_input=full_input)
        )
    marker = f"[tool: {name} {preview(tool_call.body)}]" if tool_call.body else f"[tool: {name}]"
    return TranscriptMessage("assistant", marker, tool_call)


def _split_instructions(text: str) -> tuple[str, str] | None:
    """A spawn's first message as (instructions, task), or None when it carries none."""

    instructions, found, task = text.partition(INSTRUCTIONS_END)
    if found:
        return instructions.strip(), task.strip()
    instructions, found, task = text.partition(_LEGACY_INSTRUCTIONS_END)
    if found:
        return f"{instructions}{found}".strip(), task.strip()
    return None


class AgyTranscriptParser(TranscriptEventParser):
    """One per read, fed from the transcript's first line: only the first typed turn can
    carry a spawn's instructions, and a later turn quoting them stays the user's words."""

    def __init__(self) -> None:
        self._seen_user_turn = False

    def parse(self, event: dict[str, object]) -> NormalizedTranscriptEvent:
        kind = event.get("type")
        content = _text(event.get("content"))
        if kind == "USER_INPUT":
            role = "user" if event.get("source") == "USER_EXPLICIT" else INJECTED_ROLE
            text = _tagged(_USER_REQUEST, content)
            split = None
            if role == "user" and not self._seen_user_turn:
                self._seen_user_turn = True
                split = _split_instructions(text)
            if split is not None:
                setup, text = split
                messages = [TranscriptMessage(role, text)] if text else []
                return NormalizedTranscriptEvent(messages, setup=setup or None)
            return NormalizedTranscriptEvent([TranscriptMessage(role, text)] if text else [])
        if kind == "SYSTEM_MESSAGE":
            text = _tagged(_SYSTEM_MESSAGE, content)
            return NormalizedTranscriptEvent(
                [TranscriptMessage(INJECTED_ROLE, text)] if text else []
            )
        if kind == "CHECKPOINT":
            return NormalizedTranscriptEvent(
                [TranscriptMessage(INJECTED_ROLE, content)] if content else [], boundary=True
            )
        if kind == "ERROR_MESSAGE":
            text = content or _text(event.get("error"))
            return NormalizedTranscriptEvent(
                [TranscriptMessage("annotation", text, kind="annotation")] if text else []
            )
        if kind == "GENERIC":
            text = _TOOL_RESULT_HEADER.sub("", content, count=1).strip()
            result = TranscriptMessage("user", f"[tool_result] {text}".strip(), is_tool_result=True)
            return NormalizedTranscriptEvent([result])
        if kind == "PLANNER_RESPONSE":
            messages = [TranscriptMessage("assistant", content)] if content else []
            calls = event.get("tool_calls")
            for raw in cast("list[object]", calls) if isinstance(calls, list) else []:
                call = _tool_call(raw)
                if call is not None:
                    messages.append(call)
            return NormalizedTranscriptEvent(messages)
        return NormalizedTranscriptEvent([], rendering_reason=_UNRECOGNISED)


_TRANSCRIPT_DIR = (".system_generated", "logs")
_TRANSCRIPT_NAME = "transcript_full.jsonl"


def transcript_path(native_store: Path, session_id: str) -> Path:
    return native_store / session_id / Path(*_TRANSCRIPT_DIR) / _TRANSCRIPT_NAME


def conversation_started_at(native_store: Path, session_id: str) -> float | None:
    """When the conversation's first step was written, or None when that can't be read."""

    if not is_safe_id(session_id):
        return None
    try:
        with transcript_path(native_store, session_id).open("rb") as handle:
            step = json.loads(handle.readline())
        return datetime.fromisoformat(step["created_at"]).timestamp()
    except (OSError, ValueError, TypeError, KeyError):
        return None


def context_tokens(transcript: Path) -> int | None:
    """What the newest response read; None after a compaction, for which agy records no size."""

    try:
        with transcript.open("rb") as handle:
            for step in reverse_json_objects(handle):
                if step.get("type") == "CHECKPOINT":
                    return None
                if step.get("type") == "PLANNER_RESPONSE":
                    tokens = summed_tokens(step, "input_tokens", "cache_read_tokens")
                    if tokens is not None:
                        return tokens
    except OSError:
        pass
    return None


class AgyReader(BaseNativeStoreReader):
    def transcript_parser(self) -> TranscriptEventParser:
        return AgyTranscriptParser()

    def transcript_file_facts(
        self, path: Path, *, prefix: bytes, header: Mapping[str, object] | None
    ) -> TranscriptFileFacts:
        _ = prefix
        in_store = (
            path.name == _TRANSCRIPT_NAME
            and (path.parent.parent.name, path.parent.name) == _TRANSCRIPT_DIR
        )
        conversation = path.parents[2].name if in_store else ""
        return TranscriptFileFacts(
            header=header is not None
            and type(header.get("step_index")) is int
            and isinstance(header.get("type"), str),
            in_store=in_store,
            session_id=conversation if is_safe_id(conversation) else None,
        )

    def resolve_native_session_file(self, *, session_id: str, native_store: Path) -> Path | None:
        if not is_safe_id(session_id):
            return None
        path = transcript_path(native_store, session_id)
        return path if path.is_file() else None

    def read_context_tokens(self, *, session_id: str, native: Path) -> int | None:
        _ = session_id
        return context_tokens(native)
