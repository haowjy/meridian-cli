"""What ``agy``'s model context holds, read from the conversation's transcript.

``agy`` has no compaction hook (its plugin events in 1.5.15 are ``SessionStart``,
``PreInvocation``, ``PostInvocation``, ``PreToolUse``, ``PostToolUse`` and ``Stop``), and a
compaction keeps neither of Meridian's injected blocks. The model's context is the
transcript's steps after its last ``CHECKPOINT`` (``agy`` 1.5.14 appends; nothing earlier is
rewritten), so a block is held when an injected message after that step opens with it.

``guard.sh`` greps the bytes after a recorded offset for ``CHECKPOINT``, and ``transcript.py``
documents the format for the session log reader. A format change for a newer ``agy`` updates
all three.
"""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import NamedTuple, cast

PROFILE_HEADING = "# Agent Profile: "

CHECKPOINT = b'"type":"CHECKPOINT"'
_SYSTEM_MESSAGE = b'"type":"SYSTEM_MESSAGE"'
_MODEL_STEP = b'"type":"PLANNER_RESPONSE"'
# ``agy`` wraps what a hook injected in a preamble, ``<SYSTEM_MESSAGE>`` tags on lines of their
# own, and a line naming the hook (1.5.19).
_INJECTED = re.compile(
    r"^<SYSTEM_MESSAGE>\n(?:The following system message was injected by an? \w+ hook:\n)?"
    r"(.*?)\n?^</SYSTEM_MESSAGE>",
    re.DOTALL | re.MULTILINE,
)
# What ``TurnQueueEntry.render`` opens a queued message with. Such a message quotes whatever its
# sender wrote, including a block's heading, so it never counts as the block itself.
_QUEUED = re.compile(r"\[meridian:[^\]\s]+\]")


class Segment(NamedTuple):
    """The injected messages in the model's current context, and where this read ended.

    ``texts`` are the injected texts after the last ``CHECKPOINT``, without queued messages and
    profile blocks: a profile's body is free text and may quote any block, so ``holds`` never
    searches it. ``held_profile`` is whether a profile block is after that ``CHECKPOINT``;
    ``profile`` is the name in the last one anywhere in the transcript, compacted away or not.
    ``answered`` is whether the model has answered yet. ``end`` is the offset after the last
    complete line: the transcript is written mid-turn, so an unfinished last line is left for
    the next read.
    """

    texts: list[str]
    held_profile: bool
    profile: str | None
    answered: bool
    end: int
    open_turn_offset: int = 0

    def holds(self, text: str) -> bool:
        return any(text in held for held in self.texts)


def _scan_open_turn_offset(data: bytes) -> int:
    """Byte offset immediately after the last complete non-tool ``PLANNER_RESPONSE`` or idle
    ``CHECKPOINT`` (one with no ``USER_INPUT`` or ``SYSTEM_MESSAGE`` since the previous boundary).
    """

    end = data.rfind(b"\n") + 1
    pos = 0
    open_turn_offset = 0
    turn_started = False
    for raw_line in data[:end].splitlines(keepends=True):
        pos += len(raw_line)
        if not (
            b"PLANNER_RESPONSE" in raw_line
            or b"CHECKPOINT" in raw_line
            or b"USER_INPUT" in raw_line
            or b"SYSTEM_MESSAGE" in raw_line
        ):
            continue
        try:
            step: object = json.loads(raw_line)
        except ValueError:
            continue
        if not isinstance(step, dict):
            continue
        step_dict = cast("dict[str, object]", step)
        step_type = step_dict.get("type")
        if step_type == "PLANNER_RESPONSE":
            if not step_dict.get("tool_calls"):
                open_turn_offset = pos
                turn_started = False
        elif step_type == "CHECKPOINT":
            if not turn_started:
                open_turn_offset = pos
        elif step_type in ("USER_INPUT", "SYSTEM_MESSAGE"):
            turn_started = True
    return open_turn_offset


def after_last_complete_turn(path: str | Path | None) -> int:
    """Byte offset where an in-progress or next turn begins in ``path`` (0 if unreadable)."""

    return _scan_open_turn_offset(_read(str(path) if path is not None else None, 0))


def read_segment(path: str | None) -> Segment:
    data = _read(path, 0)
    end = data.rfind(b"\n") + 1
    texts: list[str] = []
    held_profile = False
    profile: str | None = None
    answered = False
    for line in data[:end].split(b"\n"):
        if CHECKPOINT in line:
            texts, held_profile = [], False
        elif _MODEL_STEP in line:
            answered = True
        elif _SYSTEM_MESSAGE in line:
            text = _injected_text(line)
            # A queued message is matched by where it starts, so one a profile quotes is
            # still part of the profile.
            if text is None or _QUEUED.match(text):
                continue
            if text.startswith(PROFILE_HEADING):
                held_profile = True
                profile = text[len(PROFILE_HEADING) :].partition("\n")[0].strip() or None
            else:
                texts.append(text)
    return Segment(texts, held_profile, profile, answered, end, _scan_open_turn_offset(data))


def _injected_text(line: bytes) -> str | None:
    try:
        step = json.loads(line)
    except ValueError:
        return None
    content = cast("dict[str, object]", step).get("content") if isinstance(step, dict) else None
    if not isinstance(content, str):
        return None
    found = _INJECTED.search(content)
    return found.group(1) if found else content


class Scan(NamedTuple):
    """What the transcript gained since an offset.

    ``recheck`` is true when the model's context may have changed: a compaction, or a file
    shorter than the offset (rewritten or rewound). ``end`` is the offset after the last
    complete line read.
    """

    recheck: bool
    end: int


def scan_since(path: str | None, offset: int) -> Scan:
    try:
        if path:
            with Path(path).open("rb") as handle:
                if handle.seek(0, 2) < offset:
                    return Scan(True, offset)
                handle.seek(offset)
                data = handle.read()
            return Scan(CHECKPOINT in data, offset + data.rfind(b"\n") + 1)
    except OSError:
        pass
    return Scan(False, offset)


def is_typed_step(step: dict[str, object]) -> bool:
    return step.get("type") == "USER_INPUT" and step.get("source") == "USER_EXPLICIT"


def typed_since(path: str | None, offset: int) -> bool:
    """Check for a typed return. An unreadable or rewound file cannot keep a session quiet."""

    try:
        if not path:
            return True
        with Path(path).open("rb") as handle:
            if offset < 0 or handle.seek(0, 2) < offset:
                return True
            handle.seek(offset)
            for line in handle:
                if b'"USER_EXPLICIT"' not in line or not line.endswith(b"\n"):
                    continue
                try:
                    step: object = json.loads(line)
                except ValueError:
                    continue
                if isinstance(step, dict) and is_typed_step(cast("dict[str, object]", step)):
                    return True
        return False
    except OSError:
        return True


def _read(path: str | None, offset: int) -> bytes:
    if not path:
        return b""
    try:
        with Path(path).open("rb") as handle:
            handle.seek(offset)
            return handle.read()
    except OSError:
        return b""
