from __future__ import annotations

import json
import time
from collections.abc import Callable, Generator, Iterator, Sequence
from dataclasses import dataclass, field
from typing import Literal, NamedTuple, Protocol, TypeVar

from meridian.lib.core.command_strings import format_command_for_display
from meridian.lib.harness.cost import CacheMissCounter
from meridian.lib.harness.native_witness import Witness, file_witness
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.harness.transcript import (
    INJECTED_ROLE,
    DefaultTranscriptEventParser,
    ToolCall,
    TranscriptEventParser,
    TranscriptMessage,
    iter_transcript_events,
    parse_transcript_events_with_prologues,
)
from meridian.lib.harness.transcript_frame import TranscriptValidation
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.ops.session_target import (
    SessionLogTarget,
    TranscriptSource,
    resolve_transcript_source,
)

_PROLOGUE_PLACEHOLDER = "[prologue slot reserved: no extractable system prompt]"
_HANDOFF_PLACEHOLDER = "[compaction handoff slot reserved: no extractable handoff]"
_TOOL_RESULT_PREFIX = "[tool_result]"
_TOOL_SUMMARY_MAX_ITEMS = 5
_TOOL_SUMMARY_DETAIL_MAX_CHARS = 60


def format_tool_call(tool_call: ToolCall, *, max_detail_chars: int | None) -> str:
    """Compact ``verb target`` representation of a tool call."""
    name = tool_call.name
    detail = " ".join(tool_call.body.split())
    if max_detail_chars is not None and len(detail) > max_detail_chars:
        detail = f"{detail[: max_detail_chars - 3].rstrip()}..."
    if name == "stdin":
        return "(stdin)"
    return f"{name} {detail}" if detail else name


def format_tool_summary(tools: Sequence[TranscriptItem]) -> str:
    """Compact summary of up to 5 tool items joined by `` · ``, plus ``+N more``."""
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
    return " · ".join(tool_labels)


class _ToolMessageLike(Protocol):
    @property
    def tool_call(self) -> ToolCall | None: ...

    @property
    def is_tool_result(self) -> bool: ...

    @property
    def tool_call_id(self) -> str | None: ...

    @property
    def content(self) -> str: ...


_M = TypeVar("_M", bound=_ToolMessageLike)


@dataclass
class _PairingSlot[T]:
    message: T
    result: T | None = None


class PairedMessage[T](NamedTuple):
    """One message in transcript order; a tool call carries its matched result."""

    message: T
    result: T | None = None


def strip_tool_result_prefix(content: str) -> str:
    stripped = content.strip()
    if stripped.startswith(_TOOL_RESULT_PREFIX):
        return stripped[len(_TOOL_RESULT_PREFIX) :].strip()
    return stripped


def pair_tool_messages(messages: Sequence[_M]) -> tuple[PairedMessage[_M], ...]:
    """Pair tool calls with their results once: by call ID when the result has one, else the
    oldest call still waiting.

    Each paired call stays at the call's position in transcript order. A call with no result
    keeps ``result=None``; a result with no waiting call stays as an orphan message. A result
    whose ID matches no waiting call is an orphan too: giving it to another call would print
    the wrong output under that call.
    """
    slots: list[_PairingSlot[_M]] = []
    waiting: list[int] = []

    for message in messages:
        if message.tool_call is not None:
            waiting.append(len(slots))
            slots.append(_PairingSlot(message))
            continue
        if message.is_tool_result:
            result_id = message.tool_call_id
            target = next(
                (
                    idx
                    for idx in waiting
                    if result_id is None or slots[idx].message.tool_call_id == result_id
                ),
                None,
            )
            if target is not None:
                waiting.remove(target)
                slots[target].result = message
            else:
                slots.append(_PairingSlot(message))
            continue
        slots.append(_PairingSlot(message))

    return tuple(PairedMessage(slot.message, slot.result) for slot in slots)


class AbsoluteTranscriptMessage(NamedTuple):
    ordinal: int
    segment_index: int
    segment_message_index: int
    role: str
    content: str
    tool_call: ToolCall | None = None
    is_tool_result: bool = False
    kind: Literal["interaction", "annotation"] = "interaction"
    tool_call_id: str | None = None


class TranscriptItem(NamedTuple):
    """One item inside a turn, numbered ``N.K`` from 1 in transcript order."""

    turn_ordinal: int
    item_index: int
    role: str  # "user", "assistant", "injected", "tool", "annotation", "system"
    content: str
    segment_message_index: int
    tool_call: ToolCall | None = None
    tool_result: str | None = None
    tool_result_segment_message_index: int | None = None
    kind: Literal["setup", "interaction", "annotation"] = "interaction"

    @property
    def number(self) -> str:
        return f"{self.turn_ordinal}.{self.item_index}"


class AbsoluteTranscriptEntry(NamedTuple):
    # One number per turn across the whole session; each segment opens with its setup turn
    # (the system prompt slot, then each compaction's summary).
    ordinal: int
    segment_index: int
    start_segment_message_index: int
    end_segment_message_index: int
    role: str
    content: str
    messages: tuple[AbsoluteTranscriptMessage, ...]
    kind: Literal["setup", "interaction", "annotation"]
    is_placeholder: bool = False
    items: tuple[TranscriptItem, ...] = ()


class SearchUnit(NamedTuple):
    """One searchable projection unit from the turn model.

    ``item`` is ``None`` when the default page already prints this unit whole (input turns,
    setup text, or an assistant turn's last text message) so ``session search`` opens it with
    ``--around N``; otherwise ``"N.K"`` so it opens with ``--expand N.K``.
    """

    ordinal: int
    item: str | None
    segment: int
    seg_start: int
    seg_end: int
    role: str
    kind: str
    content: str


class SessionLogRoute(NamedTuple):
    mode: Literal["ref", "file"]
    value: str


class ParsedSessionTranscript(NamedTuple):
    target: SessionLogTarget
    route: SessionLogRoute
    segments: list[list[TranscriptMessage]]
    segment_setups: tuple[str | None, ...]
    entries: tuple[AbsoluteTranscriptEntry, ...]
    # The ordinal of each segment's setup entry; segment s runs to the next segment's start.
    segment_starts: tuple[int, ...]
    # The harness parser that read it; its ``display`` makes text readable for the views.
    parser: TranscriptEventParser
    rendering_reason: str | None = None
    storage_validation: TranscriptValidation | None = None
    view_basis: Literal["reopen-default"] | None = None
    completeness_reasons: tuple[str, ...] = ()
    main_cache_misses: int | None = None

    @property
    def read_reasons(self) -> tuple[str, ...]:
        storage = self.storage_validation
        return tuple(
            reason
            for reason in (
                storage.reason if storage is not None and storage.state != "complete" else None,
                self.rendering_reason,
                *(f"partial: {reason}" for reason in self.completeness_reasons),
            )
            if reason
        )

    @property
    def search_ready(self) -> bool:
        return not self.completeness_reasons


def flatten_transcript_segments(
    segments: list[list[TranscriptMessage]],
) -> tuple[AbsoluteTranscriptMessage, ...]:
    flattened: list[AbsoluteTranscriptMessage] = []
    ordinal = 1
    for segment_index, segment_messages in enumerate(segments):
        for segment_message_index, message in enumerate(segment_messages, start=1):
            flattened.append(
                AbsoluteTranscriptMessage(
                    ordinal=ordinal,
                    segment_index=segment_index,
                    segment_message_index=segment_message_index,
                    role=message.role,
                    content=message.content,
                    tool_call=message.tool_call,
                    is_tool_result=message.is_tool_result,
                    kind=message.kind,
                    tool_call_id=message.tool_call_id,
                )
            )
            ordinal += 1
    return tuple(flattened)


def is_tool_message(message: AbsoluteTranscriptMessage) -> bool:
    """Tool traffic: a call, or its result, whatever role the harness stored it under."""
    return message.tool_call is not None or message.is_tool_result


def _is_user_text(message: AbsoluteTranscriptMessage) -> bool:
    return message.role == "user" and not is_tool_message(message)


def _is_injected(message: AbsoluteTranscriptMessage) -> bool:
    return message.role == INJECTED_ROLE


def _is_assistant_text(message: AbsoluteTranscriptMessage) -> bool:
    return (
        message.role == "assistant"
        and not is_tool_message(message)
        and message.kind == "interaction"
    )


def _is_visible_message(message: AbsoluteTranscriptMessage) -> bool:
    return message.role in {"assistant", "user", INJECTED_ROLE} or message.kind == "annotation"


def _setup_content_for_segment(
    *,
    segment_index: int,
    segment_setups: tuple[str | None, ...],
) -> tuple[str, bool]:
    if segment_index < len(segment_setups):
        extracted = (segment_setups[segment_index] or "").strip()
        if extracted:
            return (extracted, False)
    return (
        (_PROLOGUE_PLACEHOLDER if segment_index == 0 else _HANDOFF_PLACEHOLDER),
        True,
    )


def _build_turn_items(
    turn_ordinal: int, messages: Sequence[AbsoluteTranscriptMessage]
) -> tuple[TranscriptItem, ...]:
    items: list[TranscriptItem] = []
    for item_index, paired in enumerate(pair_tool_messages(messages), start=1):
        msg = paired.message
        if msg.tool_call is not None:
            result_text = (
                strip_tool_result_prefix(paired.result.content)
                if paired.result is not None
                else None
            )
            items.append(
                TranscriptItem(
                    turn_ordinal=turn_ordinal,
                    item_index=item_index,
                    role="tool",
                    content=msg.content,
                    segment_message_index=msg.segment_message_index,
                    tool_call=msg.tool_call,
                    tool_result=result_text,
                    tool_result_segment_message_index=(
                        paired.result.segment_message_index if paired.result is not None else None
                    ),
                    kind="interaction",
                )
            )
        elif msg.is_tool_result:
            items.append(
                TranscriptItem(
                    turn_ordinal=turn_ordinal,
                    item_index=item_index,
                    role="tool",
                    content="",
                    segment_message_index=msg.segment_message_index,
                    tool_call=None,
                    tool_result=strip_tool_result_prefix(msg.content),
                    tool_result_segment_message_index=msg.segment_message_index,
                    kind="interaction",
                )
            )
        elif msg.kind == "annotation":
            items.append(
                TranscriptItem(
                    turn_ordinal=turn_ordinal,
                    item_index=item_index,
                    role="annotation",
                    content=msg.content,
                    segment_message_index=msg.segment_message_index,
                    kind="annotation",
                )
            )
        else:
            items.append(
                TranscriptItem(
                    turn_ordinal=turn_ordinal,
                    item_index=item_index,
                    role=msg.role,
                    content=msg.content,
                    segment_message_index=msg.segment_message_index,
                    kind="interaction",
                )
            )
    return tuple(items)


def _turn_summary_content(
    role: str,
    items: tuple[TranscriptItem, ...],
) -> str:
    if role == "user":
        return "\n\n".join(it.content for it in items if it.role == "user" and it.content)
    if role == INJECTED_ROLE:
        return "\n\n".join(it.content for it in items if it.role == INJECTED_ROLE and it.content)
    # Assistant turn: last assistant text item if any, else compact tool summary (never raw
    # tool outputs), else annotations.
    for it in reversed(items):
        if (
            it.role == "assistant"
            and it.tool_call is None
            and it.tool_result is None
            and it.content
        ):
            return it.content
    tools = [it for it in items if it.tool_call is not None or it.tool_result is not None]
    if tools:
        return format_tool_summary(tools)
    return "\n\n".join(it.content for it in items if it.role == "annotation" and it.content)


def build_session_turns(
    *,
    segments: list[list[TranscriptMessage]],
    segment_setups: tuple[str | None, ...],
) -> tuple[tuple[AbsoluteTranscriptEntry, ...], tuple[int, ...]]:
    """Group messages into numbered turns with numbered items across all segments.

    Rules:
    - Each segment opens with a setup turn (system prompt ``[0]`` or compaction summary).
      Injected messages and annotations before a segment's first user or assistant message
      attach as items of that setup turn.
    - Annotations always attach to the current turn (or segment setup if none) without
      opening, closing, or redirecting a turn.
    - User text starts a ``user`` turn (consecutive user text joins it).
    - An injected message starts an ``injected`` turn when the last real (non-annotation)
      message before it was plain assistant text (the AI had finished its reply). An injected
      message right after an ``injected`` turn joins that turn. Otherwise it joins the current
      turn as an item.
    - All assistant work (text, tool calls/results, mid-turn injected messages, annotations)
      until the next input turn is one ``assistant`` turn.
    """
    flattened = flatten_transcript_segments(segments)
    by_segment: dict[int, list[AbsoluteTranscriptMessage]] = {}
    for message in flattened:
        if _is_visible_message(message):
            by_segment.setdefault(message.segment_index, []).append(message)

    numbered: list[AbsoluteTranscriptEntry] = []
    starts: list[int] = []

    for segment_index in range(len(segments)):
        setup_content, is_placeholder = _setup_content_for_segment(
            segment_index=segment_index,
            segment_setups=segment_setups,
        )
        seg_messages = by_segment.get(segment_index, [])

        setup_msgs: list[AbsoluteTranscriptMessage] = []
        raw_turns: list[tuple[str, list[AbsoluteTranscriptMessage]]] = []
        last_msg: AbsoluteTranscriptMessage | None = None

        for msg in seg_messages:
            if msg.kind == "annotation":
                if raw_turns:
                    raw_turns[-1][1].append(msg)
                else:
                    setup_msgs.append(msg)
                continue

            if not raw_turns and _is_injected(msg):
                setup_msgs.append(msg)
                continue

            if _is_user_text(msg):
                if raw_turns and raw_turns[-1][0] == "user":
                    raw_turns[-1][1].append(msg)
                else:
                    raw_turns.append(("user", [msg]))
            elif _is_injected(msg):
                if raw_turns[-1][0] == INJECTED_ROLE:
                    raw_turns[-1][1].append(msg)
                elif (
                    raw_turns[-1][0] == "assistant"
                    and last_msg is not None
                    and _is_assistant_text(last_msg)
                ):
                    raw_turns.append((INJECTED_ROLE, [msg]))
                else:
                    raw_turns[-1][1].append(msg)
            else:
                if raw_turns and raw_turns[-1][0] == "assistant":
                    raw_turns[-1][1].append(msg)
                else:
                    raw_turns.append(("assistant", [msg]))
            last_msg = msg

        setup_ordinal = len(numbered)
        starts.append(setup_ordinal)
        setup_items: list[TranscriptItem] = []
        if not is_placeholder:
            setup_items.append(
                TranscriptItem(
                    turn_ordinal=setup_ordinal,
                    item_index=1,
                    role="system",
                    content=setup_content,
                    segment_message_index=0,
                    kind="setup",
                )
            )
        for msg in setup_msgs:
            is_annot = msg.kind == "annotation"
            setup_items.append(
                TranscriptItem(
                    turn_ordinal=setup_ordinal,
                    item_index=len(setup_items) + 1,
                    role="annotation" if is_annot else INJECTED_ROLE,
                    content=msg.content,
                    segment_message_index=msg.segment_message_index,
                    kind="annotation" if is_annot else "interaction",
                )
            )
        numbered.append(
            AbsoluteTranscriptEntry(
                ordinal=setup_ordinal,
                segment_index=segment_index,
                start_segment_message_index=(
                    setup_msgs[0].segment_message_index if setup_msgs else 0
                ),
                end_segment_message_index=(
                    setup_msgs[-1].segment_message_index if setup_msgs else 0
                ),
                role="system",
                content=setup_content,
                messages=tuple(setup_msgs),
                kind="setup",
                is_placeholder=is_placeholder,
                items=tuple(setup_items),
            )
        )

        for turn_role, turn_msgs in raw_turns:
            ordinal = len(numbered)
            items = _build_turn_items(ordinal, turn_msgs)
            numbered.append(
                AbsoluteTranscriptEntry(
                    ordinal=ordinal,
                    segment_index=segment_index,
                    start_segment_message_index=turn_msgs[0].segment_message_index,
                    end_segment_message_index=turn_msgs[-1].segment_message_index,
                    role=turn_role,
                    content=_turn_summary_content(turn_role, items),
                    messages=tuple(turn_msgs),
                    kind="interaction",
                    is_placeholder=False,
                    items=items,
                )
            )

    return tuple(numbered), tuple(starts)


def iter_search_units(transcript: ParsedSessionTranscript) -> Iterator[SearchUnit]:
    """Project a parsed transcript's turns into searchable units.

    Shared by index writes, the no-index fallback, and single-session search.
    """
    for turn in transcript.entries:
        if turn.kind == "setup":
            if not turn.is_placeholder:
                text = " ".join(turn.content.split())
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=None,
                        segment=turn.segment_index,
                        seg_start=0,
                        seg_end=0,
                        role="system",
                        kind="setup",
                        content=text,
                    )
            for it in turn.items:
                if it.kind == "setup":
                    continue
                text = " ".join(it.content.split())
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=it.number,
                        segment=turn.segment_index,
                        seg_start=it.segment_message_index,
                        seg_end=it.segment_message_index,
                        role=it.role,
                        kind=it.kind,
                        content=text,
                    )
            continue

        if turn.role == "user":
            user_items = [it for it in turn.items if it.role == "user"]
            if user_items:
                text = " ".join(
                    " ".join(it.content.split()) for it in user_items if it.content.strip()
                )
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=None,
                        segment=turn.segment_index,
                        seg_start=user_items[0].segment_message_index,
                        seg_end=user_items[-1].segment_message_index,
                        role="user",
                        kind="interaction",
                        content=text,
                    )
            for it in turn.items:
                if it.role == "user":
                    continue
                text = " ".join(it.content.split())
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=it.number,
                        segment=turn.segment_index,
                        seg_start=it.segment_message_index,
                        seg_end=it.segment_message_index,
                        role=it.role,
                        kind=it.kind,
                        content=text,
                    )
            continue

        if turn.role == INJECTED_ROLE:
            inj_items = [it for it in turn.items if it.role == INJECTED_ROLE]
            if inj_items:
                text = " ".join(
                    " ".join(it.content.split()) for it in inj_items if it.content.strip()
                )
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=None,
                        segment=turn.segment_index,
                        seg_start=inj_items[0].segment_message_index,
                        seg_end=inj_items[-1].segment_message_index,
                        role=INJECTED_ROLE,
                        kind="interaction",
                        content=text,
                    )
            for it in turn.items:
                if it.role == INJECTED_ROLE:
                    continue
                text = " ".join(it.content.split())
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=it.number,
                        segment=turn.segment_index,
                        seg_start=it.segment_message_index,
                        seg_end=it.segment_message_index,
                        role=it.role,
                        kind=it.kind,
                        content=text,
                    )
            continue

        # Assistant turn: last non-empty assistant text item opens with --around N;
        # earlier text items, tools, mid-turn injected, and annotations open with --expand N.K.
        last_text_idx: int | None = None
        for it in reversed(turn.items):
            if (
                it.role == "assistant"
                and it.tool_call is None
                and it.tool_result is None
                and it.content.strip()
            ):
                last_text_idx = it.item_index
                break

        for it in turn.items:
            if it.tool_call is not None or it.tool_result is not None:
                parts = [p for p in (it.content, it.tool_result) if p and p.strip()]
                text = " ".join(" ".join(p.split()) for p in parts)
                if text:
                    yield SearchUnit(
                        ordinal=turn.ordinal,
                        item=it.number,
                        segment=turn.segment_index,
                        seg_start=it.segment_message_index,
                        seg_end=it.tool_result_segment_message_index or it.segment_message_index,
                        role="tool",
                        kind="interaction",
                        content=text,
                    )
                continue
            text = " ".join(it.content.split())
            if not text:
                continue
            yield SearchUnit(
                ordinal=turn.ordinal,
                item=None if it.item_index == last_text_idx else it.number,
                segment=turn.segment_index,
                seg_start=it.segment_message_index,
                seg_end=it.segment_message_index,
                role=it.role,
                kind=it.kind,
                content=text,
            )


def _route_from_request(
    *,
    ref: str,
    file_path: str | None,
    target: SessionLogTarget,
) -> SessionLogRoute:
    normalized_file = (file_path or "").strip()
    if normalized_file:
        return SessionLogRoute(mode="file", value=normalized_file)
    normalized_ref = ref.strip() or target.source.session_id
    return SessionLogRoute(mode="ref", value=normalized_ref)


@dataclass
class TranscriptBudget:
    deadline: float
    remaining_bytes: int
    exhausted: bool = False
    selected: Callable[[], bool] | None = None

    def current(self) -> bool:
        if (
            self.remaining_bytes < 0
            or time.monotonic() >= self.deadline
            or (self.selected is not None and not self.selected())
        ):
            self.exhausted = True
        return not self.exhausted

    def consume(self, size: int) -> None:
        self.remaining_bytes -= size

    def events(self, events: Iterator[dict[str, object]]) -> Iterator[dict[str, object]]:
        while True:
            if not self.current():
                return
            try:
                event = next(events)
            except StopIteration:
                return
            if self.remaining_bytes < 0 or time.monotonic() >= self.deadline:
                self.exhausted = True
                return
            yield event


@dataclass
class NativeRead:
    events: Generator[dict[str, object]]
    validation: TranscriptValidation = field(default_factory=TranscriptValidation)
    view_basis: Literal["reopen-default"] | None = None
    reasons: tuple[str, ...] = ()
    witness: Witness | None = None


def _source_events(
    source: TranscriptSource, validation: TranscriptValidation, budget: TranscriptBudget | None
) -> Generator[dict[str, object]]:
    current = budget.current if budget else None
    consume = budget.consume if budget else None
    return iter_transcript_events(
        source.path,
        validation=validation,
        current=current,
        consume=consume,
    )


def read_native_source(
    source: TranscriptSource, *, budget: TranscriptBudget | None = None
) -> NativeRead:
    """One native byte read for log, preview and search.

    The iterator owns the read-only connection; callers must exhaust or close it.
    Validation, Pi view metadata and the before witness belong to these same bytes.
    """

    reader = get_default_harness_registry().find_reader(source.harness)

    def events() -> Generator[dict[str, object]]:
        validation = read.validation
        try:
            if budget and not budget.current():
                return
            if source.kind == "native_db":
                assert reader is not None
                with reader.open_session_snapshot(source.path, source.session_id) as (w, raw):
                    read.witness = w
                    yield from budget.events(raw) if budget else raw
                validation.state, validation.reason = "complete", None
                return
            read.witness = file_witness(source.path)
            raw = _source_events(source, validation, budget)
            project = reader.reopen_projector() if reader else None
            try:
                if project is not None:
                    if source.kind == "native_file":
                        data = source.path.read_bytes()
                        if budget:
                            budget.consume(len(data))
                        text = data.decode("utf-8")
                        validation.state, validation.reason = "complete", None
                    else:
                        text = "".join(json.dumps(event) + "\n" for event in raw)
                    if budget and not budget.current():
                        return
                    projection = project(text)
                    read.view_basis, read.reasons = projection.view_basis, projection.reasons
                    yield from (
                        budget.events(iter(projection.events)) if budget else projection.events
                    )
                else:
                    yield from budget.events(raw) if budget else raw
            finally:
                raw.close()
        finally:
            if budget and budget.exhausted:
                validation.state = "partial"
                validation.reason = "Transcript read budget exhausted before complete validation"

    read = NativeRead(events())
    return read


def parse_session_target(
    *,
    target: SessionLogTarget,
    route: SessionLogRoute,
    budget: TranscriptBudget | None = None,
    native_read: NativeRead | None = None,
) -> ParsedSessionTranscript:
    read = native_read or read_native_source(target.source, budget=budget)
    counter = CacheMissCounter(target.source.harness)

    def _observed() -> Iterator[dict[str, object]]:
        for event in read.events:
            counter.observe(event)
            yield event

    try:
        harness = target.source.harness
        adapter = get_default_harness_registry().find_reader(harness)
        parser = adapter.transcript_parser() if adapter else DefaultTranscriptEventParser()
        parsed = parse_transcript_events_with_prologues(_observed(), parser=parser)
    finally:
        read.events.close()

    entries, segment_starts = build_session_turns(
        segments=parsed.segments,
        segment_setups=parsed.segment_setups,
    )
    return ParsedSessionTranscript(
        target=target,
        route=route,
        segments=parsed.segments,
        segment_setups=parsed.segment_setups,
        entries=entries,
        segment_starts=segment_starts,
        parser=parser,
        rendering_reason=parsed.rendering_reason,
        storage_validation=read.validation,
        view_basis=read.view_basis,
        completeness_reasons=read.reasons,
        main_cache_misses=counter.finish(),
    )


def read_session_transcript(
    *,
    ref: str,
    file_path: str | None,
    project_root: str | None,
) -> ParsedSessionTranscript:
    authority = resolve_runtime_authority_for_read(project_root)
    target = resolve_transcript_source(
        ref=ref,
        file_path=file_path,
        project_root=authority.project_root,
        runtime_root=authority.runtime_root,
    )
    route = _route_from_request(ref=ref, file_path=file_path, target=target)
    return parse_session_target(target=target, route=route)


def build_session_log_command(
    route: SessionLogRoute,
    *,
    user: bool = False,
    tools: bool = False,
    raw: bool = False,
    expand: str | None = None,
    segment: int | None = None,
    from_ordinal: int | str | None = None,
    before_ordinal: int | str | None = None,
    around_ordinal: int | str | None = None,
    limit: int | None = None,
    full: bool = False,
    no_truncate: bool = False,
) -> str:
    command: list[str] = ["meridian", "session", "log"]
    if route.mode == "file":
        command.extend(["--file", route.value])
    else:
        command.append(route.value)
    for flag, on in (("--user", user), ("--raw", raw), ("--tools", tools and not raw)):
        if on:
            command.append(flag)
    if expand is not None:
        command.extend(["--expand", expand])
    for flag, value in (
        ("--segment", segment),
        ("--from", from_ordinal),
        ("--before", before_ordinal),
        ("--around", around_ordinal),
        ("--limit", limit),
    ):
        if value is not None:
            command.extend([flag, str(value)])
    for flag, on in (("--full", full), ("--no-truncate", no_truncate)):
        if on:
            command.append(flag)
    return format_command_for_display(command)


__all__ = [
    "AbsoluteTranscriptEntry",
    "AbsoluteTranscriptMessage",
    "PairedMessage",
    "ParsedSessionTranscript",
    "SearchUnit",
    "SessionLogRoute",
    "TranscriptItem",
    "build_session_log_command",
    "build_session_turns",
    "flatten_transcript_segments",
    "format_tool_call",
    "format_tool_summary",
    "iter_search_units",
    "pair_tool_messages",
    "parse_session_target",
    "read_session_transcript",
    "strip_tool_result_prefix",
]
