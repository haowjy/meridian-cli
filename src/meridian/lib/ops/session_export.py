from __future__ import annotations

import os
from datetime import datetime
from pathlib import Path

from pydantic import BaseModel, ConfigDict

from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.refs import parse_ref
from meridian.lib.core.spawn_start import resolve_spawn_display_label
from meridian.lib.core.util import FormatContext
from meridian.lib.ops.locate import ChatHit, Located, SpawnHit
from meridian.lib.ops.session_transcript import read_session_transcript
from meridian.lib.ops.session_triage import session_triage, triage_markdown
from meridian.lib.ops.session_view import (
    SessionTurn,
    flatten_segments,
    no_transcript_note,
    session_turns,
    untranscribed_subject,
)
from meridian.lib.state import session_identity
from meridian.lib.state.history_index import indexed_spawn_scan
from meridian.lib.state.native_identity import NativeSessionUnavailable
from meridian.lib.state.paths import LaunchPaths


class SessionExportInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str = ""
    file_path: str | None = None
    include_spawns: bool = False
    project_root: str | None = None


class SessionExportOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    session_id: str
    markdown: str

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        return self.markdown


def _role_label(role: str) -> str:
    normalized = role.strip().lower()
    if normalized == "user":
        return "User"
    if normalized == "assistant":
        return "Assistant"
    return normalized.title() or "Message"


def _blockquote(lines: list[str]) -> str:
    return "\n".join(f"> {line}" if line else ">" for line in lines)


def _render_tool(turn: SessionTurn) -> str:
    command = turn.command or "tool result"
    if turn.output is None:
        return _blockquote([f"`{command}`"])
    lines = turn.output.split("\n")
    if not turn.more_lines:
        return _blockquote([f"`{command}`", "", "```text", *lines, "```"])
    return _blockquote([f"`{command}` —", *lines, f"... {turn.more_lines} more lines"])


def _render_turns(turns: tuple[SessionTurn, ...]) -> list[str]:
    rendered: list[str] = []
    first_user_message = True
    for turn in turns:
        if turn.role == "tool":
            rendered.append(_render_tool(turn))
            continue
        if turn.role == "user":
            if not first_user_message:
                rendered.append("---")
            first_user_message = False
        rendered.append("\n".join([f"**{_role_label(turn.role)}:**", "", turn.text or ""]))
    return rendered


def _parse_iso(value: str | None) -> datetime | None:
    normalized = (value or "").strip()
    if not normalized:
        return None
    if normalized.endswith("Z"):
        normalized = f"{normalized[:-1]}+00:00"
    try:
        return datetime.fromisoformat(normalized)
    except ValueError:
        return None


def _format_duration(started_at: str | None, stopped_at: str | None) -> str | None:
    start = _parse_iso(started_at)
    stop = _parse_iso(stopped_at)
    if start is None or stop is None:
        return None
    seconds = max(int((stop - start).total_seconds()), 0)
    minutes, remainder = divmod(seconds, 60)
    hours, minutes = divmod(minutes, 60)
    if hours:
        return f"{hours}h {minutes}m {remainder}s"
    if minutes:
        return f"{minutes}m {remainder}s"
    return f"{remainder}s"


def _session_metadata(subject: Located | None) -> list[str]:
    lines: list[str] = []
    if subject is None:
        return lines
    match subject:
        case SpawnHit(spawn=spawn):
            started_at, stopped_at = spawn.started_at, spawn.last_attempt_exited_at
            model, harness = spawn.model, spawn.harness
        case ChatHit(chat=record):
            started_at, stopped_at = record.started_at, record.stopped_at
            model, harness = record.model, record.harness
    if started_at:
        lines.append(f"- Date: {started_at}")
    if model:
        lines.append(f"- Model: {model}")
    if harness:
        lines.append(f"- Harness: {harness}")
    duration = _format_duration(started_at, stopped_at)
    if duration:
        lines.append(f"- Duration: {duration}")
    return lines


def _session_scope(subject: Located | None, ref: str) -> tuple[str | None, str | None, str | None]:

    if subject is None:
        # A pruned or deleted spawn is gone locally, but its children may remain.
        return None, None, ref if parse_ref(ref).kind == "spawn" else None
    if isinstance(subject, SpawnHit):
        return (
            session_identity.spawn_exact_chat_id(subject.spawn),
            session_identity.spawn_owner_chat_id(subject.spawn),
            subject.spawn.id,
        )
    return (
        session_identity.session_exact_chat_id(subject.chat),
        session_identity.session_owner_chat_id(subject.runtime_root, subject.chat),
        None,
    )


def _spawn_appendices(
    runtime_root: Path,
    *,
    exact_chat_id: str | None,
    owner_chat_id: str | None,
    parent_id: str | None,
) -> list[str]:
    if exact_chat_id is None and owner_chat_id is None and parent_id is None:
        return []
    sections: list[str] = []
    seen: set[str] = set()
    for spawn in indexed_spawn_scan(runtime_root).records:
        if spawn.id in seen:
            continue
        if spawn.kind == "primary":
            continue
        included = parent_id is not None and spawn.parent_id == parent_id
        if not included and exact_chat_id is not None:
            included = session_identity.spawn_exact_chat_id(spawn) == exact_chat_id
        if not included and owner_chat_id is not None:
            included = session_identity.spawn_matches_owner_chat(spawn, owner_chat_id)
        if not included:
            continue
        report_path = LaunchPaths.for_row(runtime_root, spawn).report
        if not report_path.is_file():
            continue
        report = report_path.read_text(encoding="utf-8", errors="ignore").strip()
        if not report:
            continue
        seen.add(spawn.id)
        desc_source = resolve_spawn_display_label(spawn.goal, spawn.desc, spawn.display_label) or ""
        desc = desc_source.splitlines()[0] if desc_source else ""
        suffix = f" — {desc}" if desc else ""
        sections.append("\n".join([f"## Spawn: {spawn.id}{suffix}", "", report]))
    return sections


def _render_markdown(
    *,
    session_id: str,
    source: str,
    metadata: list[str],
    triage: str,
    turns: tuple[SessionTurn, ...],
    appendices: list[str],
) -> str:
    parts = [f"# Session {session_id}", ""]
    parts.append("\n".join([f"- Source: {source}", *metadata]))
    parts.append(triage)
    parts.extend(_render_turns(turns))
    if appendices:
        parts.extend(["", "## Spawn Reports", "", *appendices])
    return "\n\n".join(part for part in parts if part != "").rstrip() + "\n"


def _export_untranscribed(
    payload: SessionExportInput, error: NativeSessionUnavailable
) -> SessionExportOutput:
    """The triage block of a session that has no transcript, which needs none."""

    subject = untranscribed_subject(payload.ref, payload.project_root, error)
    triage = session_triage(subject, (), str, os.environ)
    ref = payload.ref.strip()
    exact_chat_id, owner_chat_id, parent_id = _session_scope(subject, ref)
    appendices = (
        _spawn_appendices(
            subject.runtime_root,
            exact_chat_id=exact_chat_id,
            owner_chat_id=owner_chat_id,
            parent_id=parent_id,
        )
        if payload.include_spawns
        else []
    )
    markdown = _render_markdown(
        session_id=ref,
        source="none",
        metadata=_session_metadata(subject),
        triage=triage_markdown(triage),
        turns=(),
        appendices=appendices,
    )
    return SessionExportOutput(
        session_id=ref, markdown=f"> {no_transcript_note(triage)}\n\n{markdown}"
    )


def session_export_sync(
    payload: SessionExportInput,
    ctx: RuntimeContext | None = None,
) -> SessionExportOutput:
    _ = ctx
    try:
        transcript = read_session_transcript(
            ref=payload.ref,
            file_path=payload.file_path,
            project_root=payload.project_root,
        )
    except NativeSessionUnavailable as error:
        return _export_untranscribed(payload, error)
    ref = payload.ref.strip() or transcript.target.source.session_id
    # The session's own rows, which for a claimed ID may be another project's.
    runtime_root = transcript.target.runtime_root
    subject = transcript.target.located
    exact_chat_id, owner_chat_id, parent_id = _session_scope(subject, ref)
    appendices = (
        _spawn_appendices(
            runtime_root,
            exact_chat_id=exact_chat_id,
            owner_chat_id=owner_chat_id,
            parent_id=parent_id,
        )
        if payload.include_spawns and runtime_root is not None
        else []
    )
    display = transcript.parser.display
    messages = flatten_segments(transcript.segments, transcript.segment_setups)
    triage = session_triage(subject, messages, display, os.environ)
    markdown = _render_markdown(
        session_id=transcript.target.source.session_id,
        source=transcript.target.source.source_label,
        metadata=_session_metadata(subject),
        triage=triage_markdown(triage),
        turns=session_turns(messages, display),
        appendices=appendices,
    )
    if transcript.target.view_label:
        markdown = f"{transcript.target.view_label}\n\n{markdown}"
    if transcript.read_reasons:
        warnings = "\n".join(f"> {reason}" for reason in transcript.read_reasons)
        markdown = f"{warnings}\n\n{markdown}"
    return SessionExportOutput(session_id=transcript.target.source.session_id, markdown=markdown)


__all__ = [
    "SessionExportInput",
    "SessionExportOutput",
    "session_export_sync",
]
