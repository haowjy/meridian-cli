from __future__ import annotations

import json
import time
from collections.abc import Callable, Generator, Iterator
from dataclasses import dataclass, field
from typing import Literal, NamedTuple
from uuid import UUID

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
    is_native_snapshot,
    iter_transcript_events,
    parse_transcript_events_with_prologues,
)
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.ops.session_target import (
    SessionLogTarget,
    TranscriptSource,
    resolve_transcript_source,
)
from meridian.lib.state.native_snapshot import (
    SnapshotHeader,
    TranscriptValidation,
    snapshot_binding,
)
from meridian.lib.state.retention_archive import iter_archived_events

_PROLOGUE_PLACEHOLDER = "[prologue slot reserved: no extractable system prompt]"
_HANDOFF_PLACEHOLDER = "[compaction handoff slot reserved: no extractable handoff]"


class AbsoluteTranscriptMessage(NamedTuple):
    ordinal: int
    segment_index: int
    segment_message_index: int
    role: str
    content: str
    tool_call: ToolCall | None = None
    is_tool_result: bool = False
    kind: Literal["interaction", "annotation"] = "interaction"


class AbsoluteTranscriptEntry(NamedTuple):
    # One number per entry across the whole session; each segment opens with its setup entry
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
        validation = self.storage_validation
        # Ordinary append streams retain their existing partial-result contract.
        # Snapshot prefixes have not proved their enclosing integrity yet.
        return (
            validation is None or validation.state == "complete" or validation.header is None
        ) and not self.completeness_reasons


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


def _is_visible_message(message: AbsoluteTranscriptMessage) -> bool:
    return message.role in {"assistant", "user", INJECTED_ROLE} or message.kind == "annotation"


def _entry_role(message: AbsoluteTranscriptMessage) -> str:
    if message.kind == "annotation":
        return message.role
    if _is_user_text(message):
        return "user"
    return INJECTED_ROLE if _is_injected(message) else "assistant"


def _closes_chunk(
    message: AbsoluteTranscriptMessage, following: AbsoluteTranscriptMessage | None
) -> bool:
    if following is None or following.segment_index != message.segment_index:
        return True
    if message.kind == "annotation" or following.kind == "annotation":
        return True
    if _entry_role(message) != _entry_role(following):
        return True
    # An agent step ends once its tool results are in.
    return message.is_tool_result and not following.is_tool_result


def group_transcript_entries(
    messages: tuple[AbsoluteTranscriptMessage, ...],
) -> tuple[AbsoluteTranscriptEntry, ...]:
    """Entries are the user's text, or one agent step: its text, tool calls and results."""
    interaction_messages = tuple(message for message in messages if _is_visible_message(message))

    chunks: list[list[AbsoluteTranscriptMessage]] = []
    current: list[AbsoluteTranscriptMessage] = []
    for index, message in enumerate(interaction_messages):
        current.append(message)
        following = (
            interaction_messages[index + 1] if index + 1 < len(interaction_messages) else None
        )
        if _closes_chunk(message, following):
            chunks.append(current)
            current = []

    entries: list[AbsoluteTranscriptEntry] = []
    for chunk in chunks:
        first = chunk[0]
        last = chunk[-1]
        role = _entry_role(first)
        entries.append(
            AbsoluteTranscriptEntry(
                ordinal=-1,  # numbered by ``number_session_entries``
                segment_index=first.segment_index,
                start_segment_message_index=first.segment_message_index,
                end_segment_message_index=last.segment_message_index,
                role=role,
                content="\n\n".join(message.content for message in chunk),
                messages=tuple(chunk),
                kind=first.kind,
            )
        )

    return tuple(entries)


def entry_in_view(
    entry: AbsoluteTranscriptEntry, *, tools: bool, user: bool = False
) -> AbsoluteTranscriptEntry | None:
    """The entry as a view shows it, or ``None`` when the view has nothing of it to show.

    The conversation view is the user's text and the assistant's text; ``tools`` adds tool
    calls and their output, and messages a plugin, hook or the harness injected. Setup and
    annotation entries show in both. ``user`` shows only the user's own text.
    """
    if user:
        return entry if entry.kind == "interaction" and entry.role == "user" else None
    if tools or entry.kind != "interaction":
        return entry
    shown = tuple(
        message
        for message in entry.messages
        if not (is_tool_message(message) or _is_injected(message))
    )
    if not shown:
        return None
    if len(shown) == len(entry.messages):
        return entry
    return entry._replace(messages=shown, content="\n\n".join(message.content for message in shown))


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


def number_session_entries(
    *,
    segments: list[list[TranscriptMessage]],
    segment_setups: tuple[str | None, ...],
    interaction_entries: tuple[AbsoluteTranscriptEntry, ...],
) -> tuple[tuple[AbsoluteTranscriptEntry, ...], tuple[int, ...]]:
    """Every entry numbered once across the session, and the ordinal each segment starts at."""
    entries_by_segment: dict[int, list[AbsoluteTranscriptEntry]] = {}
    for entry in interaction_entries:
        entries_by_segment.setdefault(entry.segment_index, []).append(entry)

    numbered: list[AbsoluteTranscriptEntry] = []
    starts: list[int] = []
    for segment_index in range(len(segments)):
        setup_content, is_placeholder = _setup_content_for_segment(
            segment_index=segment_index,
            segment_setups=segment_setups,
        )
        starts.append(len(numbered))
        numbered.append(
            AbsoluteTranscriptEntry(
                ordinal=len(numbered),
                segment_index=segment_index,
                start_segment_message_index=0,
                end_segment_message_index=0,
                role="system",
                content=setup_content,
                messages=(),
                kind="setup",
                is_placeholder=is_placeholder,
            )
        )
        for interaction in entries_by_segment.get(segment_index, []):
            numbered.append(interaction._replace(ordinal=len(numbered)))

    return tuple(numbered), tuple(starts)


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


def _source_binding(source: TranscriptSource) -> Callable[[SnapshotHeader], None]:
    """Header binding: a live file names its native session; a retained one its history."""
    if source.kind == "native_file":
        return snapshot_binding(harness=source.harness, native_session_id=source.session_id)
    if source.kind == "snapshot":
        return snapshot_binding(history_id=source.history_id, harness=source.harness)
    return snapshot_binding()


def _source_events(
    source: TranscriptSource, validation: TranscriptValidation, budget: TranscriptBudget | None
) -> Generator[dict[str, object]]:
    current = budget.current if budget else None
    consume = budget.consume if budget else None
    check_header = _source_binding(source)
    if source.kind == "snapshot" and source.manifest_sha256 is not None:
        if source.history_id is None:
            raise ValueError("Archived snapshot source requires its history identity")
        return iter_archived_events(
            source.path,
            UUID(source.history_id),
            source.manifest_sha256,
            validation=validation,
            current=current,
            consume=consume,
            check_header=check_header,
        )
    return iter_transcript_events(
        source.path,
        validation=validation,
        current=current,
        consume=consume,
        check_header=check_header,
    )


def read_native_source(
    source: TranscriptSource, *, budget: TranscriptBudget | None = None
) -> NativeRead:
    """One native byte/snapshot read for log, preview and search.

    The iterator owns the read-only connection; callers must exhaust or close it.
    Validation, Pi view metadata and the before witness belong to these same bytes.
    Retained snapshots stream through the same codec and render as captured.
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
                    if source.kind == "native_file" and not is_native_snapshot(source.path):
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
                validation.descriptor = None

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

    entries, segment_starts = number_session_entries(
        segments=parsed.segments,
        segment_setups=parsed.segment_setups,
        interaction_entries=group_transcript_entries(flatten_transcript_segments(parsed.segments)),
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
    segment: int | None = None,
    from_ordinal: int | None = None,
    before_ordinal: int | None = None,
    around_ordinal: int | None = None,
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
    "ParsedSessionTranscript",
    "SessionLogRoute",
    "build_session_log_command",
    "entry_in_view",
    "flatten_transcript_segments",
    "group_transcript_entries",
    "number_session_entries",
    "parse_session_target",
    "read_session_transcript",
]
