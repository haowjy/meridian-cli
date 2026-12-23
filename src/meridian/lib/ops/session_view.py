"""A session's turns as a reader sees them: `session export` writes them as Markdown, the
dashboard shows them with the triage block above."""

from __future__ import annotations

import os
from collections.abc import Callable, Sequence

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.refs import RefNotFound
from meridian.lib.harness.cost import uncached_input_tokens
from meridian.lib.harness.transcript import TranscriptMessage, preview
from meridian.lib.markdown.types import MarkdownText
from meridian.lib.ops.locate import Located, SpawnHit, Untracked, locate
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.ops.session_transcript import (
    pair_tool_messages,
    read_session_transcript,
    strip_tool_result_prefix,
)
from meridian.lib.ops.session_triage import SessionTriage, session_triage
from meridian.lib.state.history_index import HistoryIndexIncomplete, indexed_spawn_scan
from meridian.lib.state.native_identity import NativeSessionUnavailable
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_tree import collect_descendants

_SHORT_TOOL_RESULT_MAX_LINES = 7
_LONG_TOOL_RESULT_PREVIEW_LINES = 5
_DEFAULT_TAIL_MESSAGES = 6


def _slice_items(
    items: tuple[SessionItem, ...], before: int | None, count: int
) -> tuple[int, tuple[SessionItem, ...]]:
    """Return ``(start_index, slice)`` ending at ``before`` (or the end of ``items``)
    and covering the preceding ``count`` user/assistant messages plus any tool calls
    or annotations between them."""

    end = len(items) if before is None else max(0, min(before, len(items)))
    if end == 0:
        return 0, ()
    seen = 0
    for idx in range(end - 1, -1, -1):
        if items[idx].role in ("user", "assistant"):
            seen += 1
            if seen >= count:
                return idx, items[idx:end]
    return 0, items[:end]


class SessionItem(BaseModel):
    """One thing said in a session, or one tool call with its clipped result."""

    model_config = ConfigDict(frozen=True)

    role: str
    """``user``, ``assistant``, ``annotation``, ``carried_context`` or ``tool``."""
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


def _tool_result(command: str | None, body: str) -> SessionItem:
    lines = (body.strip() or "(no output)").splitlines()
    if len(lines) <= _SHORT_TOOL_RESULT_MAX_LINES:
        return SessionItem(role="tool", command=command, output="\n".join(lines))
    head = lines[:_LONG_TOOL_RESULT_PREVIEW_LINES]
    return SessionItem(
        role="tool", command=command, output="\n".join(head), more_lines=len(lines) - len(head)
    )


def session_items(
    messages: Sequence[TranscriptMessage], display: Callable[[str], str]
) -> tuple[SessionItem, ...]:
    """The flat items of ``messages``, system text left out, using the shared tool pairing."""

    visible = [message for message in messages if message.role.strip().lower() != "system"]
    items: list[SessionItem] = []

    for paired in pair_tool_messages(visible):
        message = paired.message
        if message.tool_call is not None:
            command = preview(message.tool_call.body) or message.tool_call.name
            if paired.result is not None:
                body = display(strip_tool_result_prefix(paired.result.content))
                items.append(_tool_result(command, body))
            else:
                items.append(SessionItem(role="tool", command=command))
            continue
        if message.is_tool_result:
            body = display(strip_tool_result_prefix(message.content))
            items.append(_tool_result(None, body))
            continue
        content = display(message.content).strip()
        if not content:
            continue
        role = message.role.strip().lower()
        if role == "user" and content.lstrip().startswith(
            ("<prior-run-output", "<CONTEXT_SUMMARY")
        ):
            role = "carried_context"
        items.append(SessionItem(role=role, text=content))

    return tuple(items)


class SessionViewInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    ref: str
    full: bool = False
    before: int | None = None
    limit: int | None = None
    project_root: str | None = None


class SpendPart(BaseModel):
    """One spawn's share of a session's reported cost."""

    model_config = ConfigDict(frozen=True)

    spawn_id: str
    label: str
    cost_usd: float | None = None
    share_pct: int = 0


class SessionSpend(BaseModel):
    """Per-session spend, raw token totals and cumulative cache hit rate across the session
    and its descendants, summed from ``SpawnRecord.total_usage``."""

    model_config = ConfigDict(frozen=True)

    total_cost_usd: float | None = None
    own_cost_usd: float | None = None
    """The session's own launches that have finished; ``None`` while its first still runs."""
    input_tokens: int | None = None
    """Input that missed the cache, comparable across harnesses (see ``uncached_input_tokens``)."""
    output_tokens: int | None = None
    cache_read_input_tokens: int | None = None
    cache_creation_input_tokens: int | None = None
    cache_hit_pct: int | None = None
    main_cache_misses: int | None = None
    parts: tuple[SpendPart, ...] = ()


def _sum_opt(values: Sequence[int | None]) -> int | None:
    present = [v for v in values if v is not None]
    return sum(present) if present else None


def _sum_cost(values: Sequence[float | None]) -> float | None:
    present = [v for v in values if v is not None]
    return round(sum(present), 4) if present else None


def _session_spend(
    subject: Located | None,
    *,
    main_cache_misses: int | None = None,
) -> SessionSpend | None:
    if subject is None:
        return None
    root_spawn_id = subject.spawn.id if isinstance(subject, SpawnHit) else subject.chat.spawn_id
    if not root_spawn_id:
        return None
    try:
        rows = indexed_spawn_scan(subject.runtime_root).records
    except HistoryIndexIncomplete:
        return None
    tree_rows: list[SpawnRecord] = collect_descendants(root_spawn_id, rows)
    if not tree_rows:
        return None

    usages = [row.total_usage for row in tree_rows]
    total_cost = _sum_cost([u.total_cost_usd for u in usages])
    input_tok = _sum_opt(
        [
            uncached_input_tokens(
                row.harness,
                u.input_tokens,
                u.cache_read_input_tokens,
                u.cache_creation_input_tokens,
            )
            for row, u in zip(tree_rows, usages, strict=True)
        ]
    )
    output_tok = _sum_opt([u.output_tokens for u in usages])
    cache_read = _sum_opt([u.cache_read_input_tokens for u in usages])
    cache_create = _sum_opt([u.cache_creation_input_tokens for u in usages])

    if (
        total_cost is None
        and input_tok is None
        and output_tok is None
        and cache_read is None
        and cache_create is None
    ):
        return None

    root = tree_rows[0] if tree_rows[0].id == root_spawn_id else None
    own_cost = root.total_usage.total_cost_usd if root is not None else None
    denom = (cache_read or 0) + (cache_create or 0) + (input_tok or 0)
    cache_hit_pct = (
        round(100 * cache_read / denom) if cache_read is not None and denom > 0 else None
    )

    parts_raw: list[tuple[str, str, float | None]] = []
    for row in tree_rows:
        cost = row.total_usage.total_cost_usd
        if cost is None or cost <= 0:
            continue
        who = row.agent or row.model or row.id
        label = f"{who} (this session)" if row is root else f"{who} {row.id}"
        parts_raw.append((row.id, label, cost))
    parts_raw.sort(key=lambda item: item[2] or 0.0, reverse=True)

    parts = tuple(
        SpendPart(
            spawn_id=spawn_id,
            label=label,
            cost_usd=round(cost, 4) if cost is not None else None,
            share_pct=round(100 * cost / total_cost)
            if cost is not None and total_cost and total_cost > 0
            else 0,
        )
        for spawn_id, label, cost in parts_raw[:8]
    )
    return SessionSpend(
        total_cost_usd=total_cost,
        own_cost_usd=round(own_cost, 4) if own_cost is not None else None,
        input_tokens=input_tok,
        output_tokens=output_tok,
        cache_read_input_tokens=cache_read,
        cache_creation_input_tokens=cache_create,
        cache_hit_pct=cache_hit_pct,
        main_cache_misses=main_cache_misses,
        parts=parts,
    )


class SessionView(BaseModel):
    """The triage block, per-session spend, and recent (or with ``full``, every) item."""

    model_config = ConfigDict(frozen=True)

    session_id: str
    triage: SessionTriage
    spend: SessionSpend | None = None
    turns: tuple[SessionItem, ...] | None = None
    turns_start: int = 0
    total_turns: int = 0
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
            spend=None if payload.full else _session_spend(subject),
            turns=() if payload.full else None,
            notes=(no_transcript_note(triage),),
        )
    display = transcript.parser.display
    messages = flatten_segments(transcript.segments, transcript.segment_setups)
    all_items = session_items(messages, display)
    if payload.full:
        turns_start, turns_slice = 0, all_items
    else:
        turns_start, turns_slice = _slice_items(
            all_items, payload.before, payload.limit or _DEFAULT_TAIL_MESSAGES
        )
    skip_spend = payload.full or payload.before is not None
    return SessionView(
        session_id=transcript.target.source.session_id,
        triage=session_triage(transcript.target.located, messages, display, os.environ),
        spend=None
        if skip_spend
        else _session_spend(
            transcript.target.located,
            main_cache_misses=transcript.main_cache_misses,
        ),
        turns=turns_slice,
        turns_start=turns_start,
        total_turns=len(all_items),
        notes=tuple(
            note for note in (transcript.target.view_label, *transcript.read_reasons) if note
        ),
    )


__all__ = [
    "SessionItem",
    "SessionSpend",
    "SessionView",
    "SessionViewInput",
    "SpendPart",
    "flatten_segments",
    "no_transcript_note",
    "session_items",
    "session_view_sync",
    "untranscribed_subject",
]
