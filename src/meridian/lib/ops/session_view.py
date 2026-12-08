"""A session's turns as a reader sees them: `session export` writes them as Markdown, the
dashboard shows them with the triage block above."""

from __future__ import annotations

import os
from collections import deque
from collections.abc import Callable, Sequence

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.refs import RefNotFound
from meridian.lib.harness.transcript import TranscriptMessage, preview
from meridian.lib.markdown.types import MarkdownText
from meridian.lib.ops.locate import Located, Untracked, locate
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.ops.session_transcript import read_session_transcript
from meridian.lib.ops.session_triage import SessionTriage, session_triage
from meridian.lib.state.native_identity import NativeSessionUnavailable

_TOOL_RESULT_PREFIX = "[tool_result]"
_SHORT_TOOL_RESULT_MAX_LINES = 7
_LONG_TOOL_RESULT_PREVIEW_LINES = 5


class SessionTurn(BaseModel):
    """One thing said in a session, or one tool call with its clipped result."""

    model_config = ConfigDict(frozen=True)

    role: str
    """``user``, ``assistant``, ``annotation`` (a compaction boundary) or ``tool``."""
    text: MarkdownText | None = None
    command: str | None = None
    """A tool call's one-line preview."""
    output: str | None = None
    """A tool result: whole when short, else its first lines."""
    more_lines: int = 0
    """Lines of ``output`` left out."""


def flatten_segments(
    segments: list[list[TranscriptMessage]], segment_setups: tuple[str | None, ...]
) -> list[TranscriptMessage]:
    """The segments as one list, a compaction boundary note between each two."""

    messages: list[TranscriptMessage] = []
    for index, segment in enumerate(segments):
        if index:
            summary = segment_setups[index] if index < len(segment_setups) else None
            messages.append(
                TranscriptMessage(
                    "annotation",
                    "Compaction boundary" + (f":\n{summary}" if summary else ""),
                    kind="annotation",
                )
            )
        messages.extend(segment)
    return messages


def _tool_result(command: str | None, body: str) -> SessionTurn:
    lines = (body.strip() or "(no output)").splitlines()
    if len(lines) <= _SHORT_TOOL_RESULT_MAX_LINES:
        return SessionTurn(role="tool", command=command, output="\n".join(lines))
    head = lines[:_LONG_TOOL_RESULT_PREVIEW_LINES]
    return SessionTurn(
        role="tool", command=command, output="\n".join(head), more_lines=len(lines) - len(head)
    )


def session_turns(
    messages: Sequence[TranscriptMessage], display: Callable[[str], str]
) -> tuple[SessionTurn, ...]:
    """The turns of ``messages``, system text left out.

    A tool result goes with the oldest call still waiting for one, so calls made together
    keep their own results.
    """

    turns: list[SessionTurn] = []
    pending: deque[str] = deque()

    def flush() -> None:
        while pending:
            turns.append(SessionTurn(role="tool", command=pending.popleft()))

    for message in messages:
        role = message.role.strip().lower()
        if role == "system":
            continue
        if message.tool_call is not None:
            pending.append(preview(message.tool_call.body) or message.tool_call.name)
            continue
        if message.is_tool_result:
            body = display(message.content.strip().removeprefix(_TOOL_RESULT_PREFIX))
            turns.append(_tool_result(pending.popleft() if pending else None, body))
            continue
        content = display(message.content).strip()
        if not content:
            continue
        flush()
        turns.append(SessionTurn(role=role, text=content))
    flush()
    return tuple(turns)


class SessionViewInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str
    full: bool = False
    project_root: str | None = None


class SessionView(BaseModel):
    """The triage block, and with ``full`` every turn."""

    model_config = ConfigDict(frozen=True)

    session_id: str
    triage: SessionTriage
    turns: tuple[SessionTurn, ...] | None = None
    notes: tuple[str, ...] = ()
    """Why the transcript may be incomplete or read from somewhere unexpected."""


def untranscribed_subject(
    ref: str, project_root: str | None, error: NativeSessionUnavailable
) -> Located:
    """The record of a session Meridian knows that has no transcript to read.

    Re-raises ``error`` for any other refusal, or when Meridian has no record of ``ref``.
    """

    if error.reason not in ("missing", "unbound"):
        raise error
    authority = resolve_runtime_authority_for_read(project_root)
    try:
        located = locate(authority.project_root, ref.strip(), runtime_root=authority.runtime_root)
    except RefNotFound:
        raise error from None
    if isinstance(located, Untracked):
        raise error
    return located


def no_transcript_note(triage: SessionTriage) -> str:
    if triage.state is not None and (
        triage.state == "running" or is_active_spawn_status(triage.state)
    ):
        return "It has no transcript yet: it hasn't finished its first turn. Open it again later."
    return (
        "It has no transcript: it stopped before its first turn finished, "
        "or its harness has removed the file."
    )


def session_view_sync(payload: SessionViewInput) -> SessionView:
    try:
        transcript = read_session_transcript(
            ref=payload.ref, file_path=None, project_root=payload.project_root
        )
    except NativeSessionUnavailable as error:
        subject = untranscribed_subject(payload.ref, payload.project_root, error)
        triage = session_triage(subject, (), str, os.environ)
        return SessionView(
            session_id=payload.ref,
            triage=triage,
            turns=() if payload.full else None,
            notes=(no_transcript_note(triage),),
        )
    display = transcript.parser.display
    messages = flatten_segments(transcript.segments, transcript.segment_setups)
    return SessionView(
        session_id=transcript.target.source.session_id,
        triage=session_triage(transcript.target.located, messages, display, os.environ),
        turns=session_turns(messages, display) if payload.full else None,
        notes=tuple(
            note for note in (transcript.target.view_label, *transcript.read_reasons) if note
        ),
    )


__all__ = [
    "SessionTurn",
    "SessionView",
    "SessionViewInput",
    "flatten_segments",
    "no_transcript_note",
    "session_turns",
    "session_view_sync",
    "untranscribed_subject",
]
