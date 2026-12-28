"""``agy``'s idle sensor: reports each turn's end to the idle core.

``agy`` fires no event Meridian can subscribe to, so the sensor reads the files the plugin
keeps. The ``PreInvocation`` guard creates ``busy/<conversation>`` and the ``Stop`` hook
removes it; ``TurnState`` below removes one an Esc left. When the mark goes, the sensor
reads the transcript past the offset it has already read and reports the turn: a typed
``USER_INPUT`` step means the person came back, while a wake appends only a
``SYSTEM_MESSAGE`` and continues the stretch the last typed turn opened. A typed ``/compact``
is a return that opens no stretch. The sensor's own ``/compact`` reports its outcome
through ``compact()``; automatic compaction does not change turn accounting. A TUI that leaves a
conversation (e.g. ``/clear``) ends its stretch and reports nothing until it holds it again.
"""

from __future__ import annotations

import asyncio
import json
import logging
import sqlite3
import threading
import time
from collections.abc import AsyncIterator, Callable, Mapping
from contextlib import closing, suppress
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Literal, cast

from meridian.lib.config.harness_models import HARNESS_CACHE_SECONDS
from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.harness.agy import turn_queue
from meridian.lib.harness.agy.context import after_last_complete_turn, is_typed_step
from meridian.lib.harness.agy.state import (
    SensorState,
    busy_since,
    conversation_present,
    injections_path,
    is_safe_id,
    mark_stopped,
    read_json,
    read_sensor_state,
    release_busy,
    request_path,
    stopped_path,
    write_sensor_state,
)
from meridian.lib.harness.agy.state import native_store as _native_store
from meridian.lib.harness.agy.terminal import Terminal, TerminalUnavailable
from meridian.lib.harness.agy.transcript import AgyTranscriptParser, context_tokens, transcript_path
from meridian.lib.harness.agy.watch import watcher_running
from meridian.lib.harness.connections.base import RawHarnessEvent
from meridian.lib.harness.idle_types import (
    CacheTtl,
    CompactionOutcome,
    IdleEvent,
    IdlePromptContent,
    PromptFacts,
    Refusal,
    SendOutcome,
)
from meridian.lib.state.primary_meta import TurnActivity
from meridian.lib.utils.jsonl import reverse_json_objects

logger = logging.getLogger(__name__)

POLL_SECONDS = 1.0


# 2026-12-20..26 audit across 567 real agy sessions (23,493 Gemini calls): non-reminder
# cache hits stayed 87-90% through 20m and ~79% through 30m (human returns 86-99% through
# 30m); 600s/warn_minutes=3 triggered premature 7m compact-now compactions.
_GEMINI_TTL_SECONDS = 1800
_DEFAULT_TTL_SECONDS = HARNESS_CACHE_SECONDS["agy"]


def _latest_model(transcript: Path) -> str | None:
    try:
        with transcript.open("rb") as handle:
            for step in reverse_json_objects(handle):
                if step.get("type") != "PLANNER_RESPONSE":
                    continue
                model = step.get("model")
                return model.strip() if isinstance(model, str) and model.strip() else None
    except OSError:
        return None
    return None


def _ttl_for_model(model: str | None) -> CacheTtl:
    normalized = (model or "").strip().lower()
    if normalized.startswith("gemini-") or normalized == "gemini":
        return CacheTtl(_GEMINI_TTL_SECONDS, estimated=True)
    return CacheTtl(_DEFAULT_TTL_SECONDS, estimated=True)


def detect_ttl(
    *,
    session_id: str,
    native_store: Path | None,
    provider: str | None,
    env: Mapping[str, str],
    launch_env: Mapping[str, str],
) -> CacheTtl:
    _ = provider, env, launch_env
    if not is_safe_id(session_id):
        return CacheTtl(_DEFAULT_TTL_SECONDS, estimated=True)
    store = native_store if native_store is not None else _native_store()
    return _ttl_for_model(_latest_model(transcript_path(store, session_id)))


def _varint(blob: bytes, pos: int) -> tuple[int, int]:
    """The varint at ``pos`` and the position after it; ``IndexError`` when it is cut off."""

    value = shift = 0
    while True:
        byte = blob[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, pos


def _fields(blob: bytes) -> dict[int, int | bytes]:
    """A protobuf message's top-level varint and length-delimited fields; empty when it can't
    be read."""

    fields: dict[int, int | bytes] = {}
    pos = 0
    try:
        while pos < len(blob):
            key, pos = _varint(blob, pos)
            field, wire = key >> 3, key & 7
            if wire == 0:
                fields[field], pos = _varint(blob, pos)
            elif wire == 1:
                if pos + 8 > len(blob):
                    return {}
                pos += 8
            elif wire == 5:
                if pos + 4 > len(blob):
                    return {}
                pos += 4
            elif wire == 2:
                length, pos = _varint(blob, pos)
                if pos + length > len(blob):
                    return {}
                fields[field] = blob[pos : pos + length]
                pos += length
            else:
                return {}
    except IndexError:
        return {}
    return fields


def _step_ended_ns(metadata: object) -> int:
    """When a step finished, from field 8 of its metadata (a Timestamp); 0 when it has none."""

    ended = _fields(metadata).get(8) if isinstance(metadata, bytes) else None
    stamp = _fields(ended) if isinstance(ended, bytes) else {}
    seconds, nanos = stamp.get(1), stamp.get(2, 0)
    if not isinstance(seconds, int) or not isinstance(nanos, int):
        return 0
    return seconds * 1_000_000_000 + nanos


# An ``executor_metadata`` row: why the execution ended, and the last step it wrote.
_REASON_FIELD, _LAST_STEP_FIELD = 1, 3
_USER_CANCELED = 2
_COMPACT = "/compact"
_COMPACT_CONFIRM_SECONDS = 30
_COMPACT_CONFIRM_LIMIT_SECONDS = 180


class CompactionInterrupted(Exception):
    """The conversation is no longer idle in its original terminal."""


class TurnState:
    """Whether a turn of one conversation is running: its ``busy`` mark, which ``guard.sh``
    touches on every ``PreInvocation`` and the ``Stop`` hook removes.

    Esc leaves the mark behind: ``agy`` fires no ``Stop`` for a cancelled turn, and an Esc
    during the ``Stop`` hook kills it. This reader removes the mark then, so the watcher and
    the child-result poll see an idle session. ``agy`` appends a row to the conversation
    database's ``executor_metadata`` when a turn is over, after its ``Stop`` hook, with the
    reason and the index of the last step it wrote. The mark is left over when no step
    follows the newest row's (``agy`` stores a typed prompt's step before that turn's first
    ``PreInvocation``) and the mark is that turn's. A turn Meridian woke stores its first
    step only after the hook, so its mark is told apart by time: it is newer than the
    ended turn's last step. A turn cancelled before its first reply has no such time; its
    row is matched once (``_released``), and a mark that comes back under it is a new turn's.

    Google documents none of this: seen on ``agy`` 1.6.4. Whatever can't be read leaves the
    turn running, so a working session is not taken for an idle one. ``AgyIdleSensor``
    persists ``_released`` in ``SensorState`` so a sensor restart after an Esc never
    releases a later woken turn's mark before its first step.
    """

    def __init__(
        self,
        proc_dir: Path,
        conversation: str,
        *,
        released: int | None = None,
        on_release: Callable[[int], object] | None = None,
    ) -> None:
        self._proc_dir = proc_dir
        self._conversation = conversation
        self._released = released
        self._on_release = on_release

    def running(self) -> bool:
        """Callers serialize (the sensor's ``_observe_lock``)."""

        touched = busy_since(self._proc_dir, self._conversation)
        if touched is None:
            return False
        latest = self._latest_end()
        if latest is None:
            return True
        row, cancelled, ended_at, last_step = latest
        if row == self._released or not (cancelled or ended_at > touched):
            return True
        if busy_since(self._proc_dir, self._conversation) != touched:
            return True
        created_stopped = False
        if cancelled:
            stopped = stopped_path(self._proc_dir, self._conversation)
            created_stopped = not stopped.exists()
            # Before the mark goes: a waiting message can start the next turn at once.
            mark_stopped(self._proc_dir, self._conversation, last_step)
        if not release_busy(self._proc_dir, self._conversation, touched):
            if created_stopped:
                stopped_path(self._proc_dir, self._conversation).unlink(missing_ok=True)
            return True
        self._released = row
        if self._on_release is not None:
            self._on_release(row)
        return False

    def _latest_end(self) -> tuple[int, bool, int, int] | None:
        """The last turn's row, whether Esc ended it, when its last step ended, and that step's
        index. None when a later turn has begun or the database can't be read."""

        database = _native_store().parent / "conversations" / f"{self._conversation}.db"
        try:
            with closing(
                sqlite3.connect(f"{database.as_uri()}?mode=ro", uri=True, timeout=0.2)
            ) as db:
                found = db.execute(
                    "SELECT e.idx, e.data, s.idx, s.metadata FROM executor_metadata e,"
                    " (SELECT idx, metadata FROM steps ORDER BY idx DESC LIMIT 1) s"
                    " ORDER BY e.idx DESC LIMIT 1"
                ).fetchone()
        except (sqlite3.Error, ValueError):
            return None
        if found is None or not isinstance(found[1], bytes):
            return None
        row, data, newest_step, metadata = found
        fields = _fields(data)
        last_step = fields.get(_LAST_STEP_FIELD, 0) if _REASON_FIELD in fields else None
        if not isinstance(last_step, int) or newest_step > last_step:
            return None
        return row, fields.get(_REASON_FIELD) == _USER_CANCELED, _step_ended_ns(metadata), last_step


@dataclass(frozen=True)
class _Turn:
    """What the transcript steps read since the last turn end say about it."""

    typed_step: str | None = None
    typed_at_ms: int | None = None
    user_text: str | None = None
    assistant_text: str | None = None
    # Every reply without a tool call, in order: the continuation the ``Stop`` hook asks for
    # (to start the watcher) answers last and may not repeat the choice.
    replies: tuple[str, ...] = ()


def _created_at_ms(step: dict[str, object]) -> int | None:
    created = step.get("created_at")
    if not isinstance(created, str):
        return None
    try:
        return int(datetime.fromisoformat(created).timestamp() * 1000)
    except ValueError:
        return None


def _read_turn(
    steps: list[tuple[int, dict[str, object]]], *, replies_after_offset: int | None = None
) -> _Turn:
    parser = AgyTranscriptParser()
    turn = _Turn()
    for step_offset, step in steps:
        kind, step_index = step.get("type"), step.get("step_index")
        if is_typed_step(step):
            messages = parser.parse(step).messages
            turn = _Turn(
                typed_step=str(step_index),
                typed_at_ms=_created_at_ms(step),
                user_text=messages[0].content if messages else None,
                assistant_text=None,
            )
        elif kind == "PLANNER_RESPONSE":
            messages = parser.parse(step).messages
            if messages and not any(message.tool_call for message in messages):
                turn = _Turn(
                    turn.typed_step,
                    turn.typed_at_ms,
                    turn.user_text,
                    messages[0].content,
                    (*turn.replies, messages[0].content)
                    if replies_after_offset is not None and step_offset >= replies_after_offset
                    else (),
                )
    return turn


def _checkpoint(steps: list[tuple[int, dict[str, object]]]) -> bool:
    return any(step.get("type") == "CHECKPOINT" for _, step in steps)


def _matches_submission(turn: _Turn, submitted_at: int | None) -> bool:
    # agy timestamps steps to the second. Attribute only the immediate /compact near this send.
    return (
        submitted_at is not None
        and (turn.user_text or "").strip() == _COMPACT
        and turn.typed_at_ms is not None
        and -1000 <= turn.typed_at_ms - submitted_at <= _COMPACT_CONFIRM_SECONDS * 1000
    )


class AgyIdleSensor:
    """One conversation's turn ends, from its ``busy`` mark and transcript."""

    external_events = True

    def __init__(
        self,
        proc_dir: Path,
        conversation: str,
        *,
        stored_turn_id: str | None,
        report_activity: Callable[[TurnActivity], object],
        poll_seconds: float = POLL_SECONDS,
        clock: Clock | None = None,
    ) -> None:
        self._proc_dir = proc_dir
        # Told each change between a running turn and none, for ``spawn list``'s activity.
        self._report_activity = report_activity
        self._reported: TurnActivity | None = None
        self._conversation = conversation
        self._poll_seconds = poll_seconds
        self._clock = clock if clock is not None else RealClock()
        self._transcript = transcript_path(_native_store(), conversation)
        request = read_json(request_path(proc_dir, conversation))
        existing = read_sensor_state(proc_dir, conversation)
        if existing is not None:
            self._offset = existing.offset
            self._injections_offset = existing.injections_offset
            self._armed = existing.armed
            self._released_row = existing.released_row
        else:
            initial = request.get("initial_offset") if request else None
            self._offset = (
                initial
                if type(initial) is int and initial >= 0
                else after_last_complete_turn(self._transcript)
            )
            self._injections_offset = 0
            self._armed = False
            self._released_row = None
            self._persist_state()
        self._turn = TurnState(
            proc_dir,
            conversation,
            released=self._released_row,
            on_release=self._record_released,
        )
        # A sensor that restarts mid-session must not take a wake for a return: only a typed
        # step the stored stretch has not seen is one.
        self._last_user_turn: str | None = stored_turn_id
        self._user_text: str | None = None
        self._terminal = Terminal.from_request(request.get("terminal") if request else None)
        self._compact_offset: int | None = None
        self._submitted_at: int | None = None
        # The ``busy`` mark was seen and has since gone, and that turn's end is not yet yielded.
        self._seen_running = False
        self._unreported = False
        self._observe_lock = threading.Lock()
        # The TUI left the conversation and the stretch was closed for it.
        self._left = False

    def on_raw_event(self, event: RawHarnessEvent) -> None:
        _ = event

    async def busy(self) -> bool:
        """A turn runs, or ended and its end is not yet reported: the poll sees the mark go up
        to a second late, and a prompt sent in that window would follow a turn that just warmed
        the cache (or a return the sidecar has not yet seen)."""

        return await asyncio.to_thread(self._busy)

    def _observe(self) -> bool:
        """Whether a turn runs; notes the moment it ends, from whichever caller sees it."""

        with self._observe_lock:
            running = self._turn.running()
            if self._seen_running and not running:
                self._unreported = True
            self._seen_running = running
            self._publish("turn_active" if running else "idle")
            return running

    def _publish(self, activity: TurnActivity) -> None:
        """Report a change once; a failed write is retried at the next observation."""

        if activity == self._reported:
            return
        try:
            self._report_activity(activity)
        except Exception:
            logger.debug("agy activity not recorded", exc_info=True)
            return
        self._reported = activity

    def _busy(self) -> bool:
        return self._observe() or self._unreported

    async def prompt_facts(self, kind: Literal["reminder", "ping"]) -> PromptFacts:
        """Whether the session can wake for a prompt, its size, and whether it can compact."""

        blocker = await asyncio.to_thread(self._wake_blocker)
        if blocker is not None:
            reason, retryable = blocker
            return PromptFacts(refusal=Refusal(reason=reason, retryable=retryable))
        tokens = await asyncio.to_thread(context_tokens, self._transcript)
        if kind == "ping":
            return PromptFacts(context_tokens=tokens)
        can_compact = False
        compact_unavailable_reason: str | None = None
        if self._terminal is None:
            compact_unavailable_reason = "no terminal recorded for this session"
        elif tokens is None:
            # Core reports "context token count unavailable" without running a terminal verify.
            can_compact = True
        else:
            try:
                await self._terminal.verify(self._proc_dir)
                can_compact = True
            except TerminalUnavailable as exc:
                compact_unavailable_reason = str(exc)
            blocker = await asyncio.to_thread(self._wake_blocker)
            if blocker is not None:
                reason, retryable = blocker
                return PromptFacts(refusal=Refusal(reason=reason, retryable=retryable))
        return PromptFacts(
            context_tokens=tokens,
            can_compact=can_compact,
            compact_unavailable_reason=compact_unavailable_reason,
        )

    async def send(
        self,
        *,
        nonce: str,
        text: str,
        expires_at: int,
    ) -> SendOutcome:
        """Queue an already-claimed Meridian idle prompt with ``nonce`` as its entry id."""

        await asyncio.to_thread(self._queue, nonce, text, expires_at)
        return SendOutcome()

    def _queue(self, nonce: str, text: str, expires_at: int) -> None:
        with self._observe_lock:
            turn_queue.enqueue(
                self._conversation,
                text,
                None,
                entry_id=nonce,
                expires_at=expires_at,
                origin_process=self._proc_dir.name,
            )

    async def compact(self, *, expires_at: int | None) -> CompactionOutcome:
        offset = self._compact_offset
        terminal = self._terminal
        try:
            if offset is None or terminal is None:
                raise TerminalUnavailable(
                    "the reminder's terminal or transcript is no longer available"
                )
            if expires_at is None:
                raise TerminalUnavailable("the cache deadline is unknown")
            self._require_warm(expires_at)
            await terminal.verify(self._proc_dir)
            await asyncio.to_thread(self._require_idle, offset)
            await terminal.follow_live()
            await terminal.clear_box()
            await asyncio.to_thread(self._require_idle, offset)
            self._require_warm(expires_at)
            await terminal.type_compact()
            await terminal.verify(self._proc_dir)
            await terminal.require_compact_box()
            await asyncio.to_thread(self._require_idle, offset)
            submitted_at = self._require_warm(expires_at, before_enter=True)
            self._submitted_at = submitted_at
            await terminal.press_enter()
            await self._confirm_compact(terminal, offset, submitted_at)
        except (CompactionInterrupted, TerminalUnavailable) as exc:
            return CompactionOutcome(skip_reason=str(exc))
        return CompactionOutcome()

    @staticmethod
    def _require_warm(expires_at: int, *, before_enter: bool = False) -> int:
        now = time.time_ns() // 1_000_000
        if now >= expires_at:
            raise TerminalUnavailable(
                "the cache went cold before Enter" if before_enter else "the cache went cold"
            )
        return now

    async def _confirm_compact(self, terminal: Terminal, offset: int, submitted_at: int) -> None:
        # A successful key command does not prove agy accepted or finished the compaction.
        try:
            async with asyncio.timeout(_COMPACT_CONFIRM_LIMIT_SECONDS):
                deadline = time.monotonic() + _COMPACT_CONFIRM_SECONDS
                while True:
                    await asyncio.sleep(self._poll_seconds)
                    tail = await asyncio.to_thread(self._read_tail, offset)
                    if tail is None:
                        raise CompactionInterrupted(
                            "agy's transcript could not be read after /compact"
                        )
                    steps, _start, _end = tail
                    turn = _read_turn(steps)
                    if turn.typed_step is not None:
                        if not _matches_submission(turn, submitted_at):
                            raise CompactionInterrupted("the user returned")
                        if _checkpoint(steps):
                            return
                        try:
                            compacting = await terminal.compacting()
                        except TerminalUnavailable:
                            # A hidden pane tells us nothing about an accepted command.
                            compacting = True
                        if compacting:
                            deadline = time.monotonic() + _COMPACT_CONFIRM_SECONDS
                    if time.monotonic() >= deadline:
                        raise TerminalUnavailable("agy did not confirm compaction")
        except TimeoutError as exc:
            raise TerminalUnavailable("agy did not confirm compaction") from exc

    def _require_idle(self, offset: int) -> None:
        with self._observe_lock:
            if not conversation_present(self._conversation, unknown=False):
                raise CompactionInterrupted(
                    "the conversation is no longer confirmed in this terminal"
                )
            try:
                size = self._transcript.stat().st_size
            except OSError as exc:
                raise TerminalUnavailable("agy's transcript could not be read") from exc
            if size != offset:
                raise CompactionInterrupted("the transcript changed during the compaction attempt")
            if self._turn.running() or self._unreported or self._stopped():
                raise CompactionInterrupted("another turn is running or just ended")

    def _wake_blocker(self) -> tuple[str, bool] | None:
        """Why the session cannot be woken right now, and whether retrying before cache expiry
        could succeed."""

        with self._observe_lock:
            running = self._turn.running()
            unreported = self._unreported
        if running:
            return ("a turn is running", True)
        if self._stopped():
            # A prompt that asks for next to nothing sent the model back to the stopped work.
            return ("the user stopped the last turn (Esc)", False)
        if unreported:
            return ("a turn end has not been reported yet", True)
        if not watcher_running(self._proc_dir, self._conversation, create=False):
            return ("no watcher is running", True)
        return None

    def _stopped(self) -> bool:
        return stopped_path(self._proc_dir, self._conversation).exists()

    def _record_released(self, row: int) -> None:
        self._released_row = row
        self._persist_state()

    def _persist_state(self) -> None:
        with suppress(OSError):
            write_sensor_state(
                self._proc_dir,
                self._conversation,
                SensorState(
                    offset=self._offset,
                    injections_offset=self._injections_offset,
                    armed=self._armed,
                    released_row=self._released_row,
                ),
            )

    def _fast_forward_injections(self) -> None:
        with suppress(OSError):
            self._injections_offset = (
                injections_path(self._proc_dir, self._conversation).stat().st_size
            )

    async def events(self) -> AsyncIterator[IdleEvent]:
        await asyncio.to_thread(self._observe)
        while True:
            await self._clock.sleep(self._poll_seconds)
            running = await asyncio.to_thread(self._observe)
            if not await asyncio.to_thread(conversation_present, self._conversation):
                if not self._left:
                    self._left = True
                    self._armed = False
                    yield IdleEvent(
                        kind="user_prompt",
                        harness_session_id=self._conversation,
                        turn_id=None,
                    )
                    await asyncio.to_thread(self._persist_state)
                continue
            self._left = False
            if self._unreported or not running:
                # While idle without ``_unreported``, still inspect the tail to catch a
                # slash command's checkpoint or a turn that finished while the MCP server was down.
                events = await asyncio.to_thread(self._turn_end, idle_peek=not self._unreported)
                for event in events:
                    yield event
                if events:
                    self._unreported = False
                    await asyncio.to_thread(self._persist_state)

    def _turn_end(
        self, *, checkpoint_only: bool = False, idle_peek: bool = False
    ) -> tuple[IdleEvent, ...]:
        """Read the turn's end, or an idle checkpoint that did not run a normal turn.

        A turn agy compacted on its own reports the compaction before its end.
        """

        with self._observe_lock:
            result = self._read_tail(self._offset, restart_if_shrunk=True)
            if result is None:
                return ()
            steps, start, end = result
            if idle_peek and not any(step.get("type") == "PLANNER_RESPONSE" for _, step in steps):
                checkpoint_only = True
            if checkpoint_only and not _checkpoint(steps):
                return ()
            if checkpoint_only:
                # agy can compact a typed prompt's context before its turn marks itself busy.
                # That prompt is a return its turn's end reports, not an idle checkpoint's.
                typed = _read_turn(steps)
                if (
                    typed.typed_step is not None
                    and typed.typed_step != self._last_user_turn
                    and (typed.user_text or "").strip() != _COMPACT
                ):
                    return ()
            self._offset = end
            replies_after_offset, prompt_nonce, wake = self._consume_injections(start, end)
            turn = _read_turn(steps, replies_after_offset=replies_after_offset)
            returned = turn.typed_step is not None and turn.typed_step != self._last_user_turn
            submitted = returned and _matches_submission(turn, self._submitted_at)
            if turn.typed_step is not None:
                self._submitted_at = None
                if not submitted:
                    self._last_user_turn = turn.typed_step
                    self._user_text = turn.user_text
                    if returned:
                        stopped_path(self._proc_dir, self._conversation).unlink(missing_ok=True)
            if submitted:
                # compact() owns the outcome. A turn end here would cancel that task.
                self._unreported = False
                self._persist_state()
                return ()
            # Not the person's /compact (a return) nor Meridian's (``submitted``): agy's own,
            # usually mid-turn. It replaced the conversation the prompts keep warm.
            compacted = (
                IdleEvent(kind="compaction", harness_session_id=self._conversation, turn_id=None)
                if not returned and _checkpoint(steps)
                else None
            )
            if returned and (turn.user_text or "").strip() == _COMPACT:
                kind = "user_prompt"
                self._armed = False
            elif checkpoint_only:
                return () if compacted is None else (compacted,)
            else:
                kind = "turn_end"
                self._armed = True
            self._compact_offset = end if prompt_nonce is not None and not returned else None
            ended = IdleEvent(
                kind=kind,
                harness_session_id=self._conversation,
                turn_id=turn.typed_step,
                implies_return=returned,
                returned_at_ms=turn.typed_at_ms if returned else None,
                last_user_text=self._user_text,
                last_assistant_text=turn.assistant_text,
                wake=wake and not returned,
                prompt_nonce=prompt_nonce if not returned else None,
                prompt_replies=turn.replies if prompt_nonce is not None and not returned else (),
            )
            return (ended,) if compacted is None else (compacted, ended)

    def _consume_injections(
        self, start_offset: int, end_offset: int
    ) -> tuple[int | None, str | None, bool]:
        """Classify this turn from ``hook.py``'s injection journal:
        ``(replies_after_offset, prompt_nonce, wake)``.
        """

        path = injections_path(self._proc_dir, self._conversation)
        try:
            size = path.stat().st_size
            if size < self._injections_offset:
                self._injections_offset = 0
            if size == self._injections_offset:
                return None, None, False
            with path.open("rb") as handle:
                handle.seek(self._injections_offset)
                data = handle.read()
        except OSError:
            return None, None, False

        complete = data[: data.rfind(b"\n") + 1]
        cursor = self._injections_offset
        prompts: list[tuple[int, str]] = []
        wake = False
        for raw_line in complete.splitlines(keepends=True):
            line_len = len(raw_line)
            try:
                rec: object = json.loads(raw_line)
            except ValueError:
                cursor += line_len
                continue
            if not isinstance(rec, dict):
                cursor += line_len
                continue
            rec_dict = cast("dict[str, object]", rec)
            rec_offset = rec_dict.get("offset")
            rec_kind = rec_dict.get("kind")
            nonce = rec_dict.get("nonce")
            if rec_offset is None:
                if end_offset == start_offset:
                    break
                cursor += line_len
                if rec_kind == "wake":
                    wake = True
                elif rec_kind == "prompt" and isinstance(nonce, str):
                    prompts.append((start_offset, nonce))
            elif type(rec_offset) is int:
                if rec_offset >= end_offset:
                    break
                cursor += line_len
                if rec_offset >= start_offset:
                    if rec_kind == "wake":
                        wake = True
                    elif rec_kind == "prompt" and isinstance(nonce, str):
                        prompts.append((rec_offset, nonce))
            else:
                cursor += line_len

        self._injections_offset = cursor
        if wake:
            return None, None, True
        if prompts:
            shown_offset, nonce = prompts[-1]
            return shown_offset, nonce, False
        return None, None, False

    def _read_tail(
        self, offset: int, *, restart_if_shrunk: bool = False
    ) -> tuple[list[tuple[int, dict[str, object]]], int, int] | None:
        """Read complete transcript steps with their starting byte offsets."""

        try:
            size = self._transcript.stat().st_size
            if size == offset:
                return [], offset, offset
            if size < offset:
                if not restart_if_shrunk:
                    return None
                offset = after_last_complete_turn(self._transcript)
                # Rebase now: a read that reports nothing must not see the shrink again and
                # skip the journal past the next turn's records.
                self._offset = offset
                self._fast_forward_injections()
            with self._transcript.open("rb") as handle:
                handle.seek(offset)
                data = handle.read()
        except OSError:
            return None
        complete = data[: data.rfind(b"\n") + 1]
        steps: list[tuple[int, dict[str, object]]] = []
        pos = offset
        for raw_line in complete.splitlines(keepends=True):
            step_offset = pos
            pos += len(raw_line)
            try:
                step: object = json.loads(raw_line)
            except ValueError:
                continue
            if isinstance(step, dict):
                steps.append((step_offset, step))  # pyright: ignore[reportUnknownArgumentType]
        return steps, offset, offset + len(complete)


def format_idle_prompt(prompt: IdlePromptContent) -> str:
    """Wrap core's idle prompt policy text with agy's inbox framing."""

    if prompt.kind == "ping":
        body = (
            "[Meridian] Keepwarm ping. Waiting for the user, keeping warm. "
            "Reply briefly and do no other work this turn."
        )
        if prompt.stop_offered:
            body += (
                " To end this stretch's pings, end your reply with a last line that is "
                f"exactly {prompt.stop_word}: you then accept the cache going cold before the "
                "user returns. Otherwise reply briefly; Meridian may send another ping "
                "if any are left."
            )
        return body
    base = f"[Meridian] State reminder. {prompt.reminder_task}"
    if not prompt.choices:
        return base
    return f"{base} {prompt.choices_intro}\n" + "\n".join(
        [*prompt.choices, "- anything else: leave the conversation as it is."]
    )


__all__ = ["AgyIdleSensor", "detect_ttl", "format_idle_prompt"]
