"""``agy``'s idle sensor: reports each turn's end to the idle core.

``agy`` fires no event Meridian can subscribe to, so the sensor reads the files the plugin
keeps. The ``PreInvocation`` guard creates ``busy/<conversation>`` and the ``Stop`` hook
removes it (``TurnState`` below reads it, and an Esc). When the mark goes, the sensor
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
from typing import Any, Literal, cast

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.harness.agy import turn_queue
from meridian.lib.harness.agy.context import after_last_complete_turn, is_typed_step, typed_since
from meridian.lib.harness.agy.state import (
    SensorState,
    busy_since,
    conversation_present,
    injections_path,
    is_safe_id,
    quiet_path,
    read_json,
    read_sensor_state,
    request_path,
    write_sensor_state,
)
from meridian.lib.harness.agy.state import native_store as _native_store
from meridian.lib.harness.agy.terminal import Draft, DraftChanged, Terminal, TerminalUnavailable
from meridian.lib.harness.agy.transcript import AgyTranscriptParser, transcript_path
from meridian.lib.harness.agy.watch import start_instructions, watcher_running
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


_GEMINI_TTL_SECONDS = 3600
_CLAUDE_TTL_SECONDS = 300
_DEFAULT_TTL_SECONDS = 1800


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
    if normalized.startswith("claude-") or normalized == "claude":
        return CacheTtl(_CLAUDE_TTL_SECONDS, estimated=True)
    return CacheTtl(_DEFAULT_TTL_SECONDS, estimated=True)


def detect_ttl(
    *,
    session_id: str,
    native_store: Path | None,
    provider: str | None,
    env: Mapping[str, str],
) -> CacheTtl:
    _ = provider, env
    if not is_safe_id(session_id):
        return CacheTtl(_DEFAULT_TTL_SECONDS, estimated=True)
    store = native_store if native_store is not None else _native_store()
    return _ttl_for_model(_latest_model(transcript_path(store, session_id)))


def _context_tokens(transcript: Path) -> int | None:
    try:
        with transcript.open("rb") as handle:
            for step in reverse_json_objects(handle):
                if step.get("type") == "CHECKPOINT":
                    return None
                if step.get("type") == "PLANNER_RESPONSE":
                    uncached = step.get("input_tokens")
                    cached = step.get("cache_read_tokens")
                    if (
                        type(uncached) is int
                        and type(cached) is int
                        and uncached >= 0
                        and cached >= 0
                    ):
                        return uncached + cached
                    return None
    except OSError:
        pass
    return None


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


def _termination_reason(blob: bytes) -> int | None:
    """Field 1 of an ``executor_metadata`` row: ``agy``'s ExecutorTerminationReason."""

    pos = 0
    try:
        while pos < len(blob):
            key, pos = _varint(blob, pos)
            field, wire = key >> 3, key & 7
            if wire == 0:
                value, pos = _varint(blob, pos)
                if field == 1:
                    return value
            elif wire == 1:
                pos += 8
            elif wire == 5:
                pos += 4
            elif wire == 2:
                length, pos = _varint(blob, pos)
                pos += length
            else:
                return None
    except IndexError:
        return None
    return None


_USER_CANCELED = 2
_COMPACT = "/compact"
_COMPACT_CONFIRM_SECONDS = 30
_COMPACT_CONFIRM_LIMIT_SECONDS = 180
_DRAFT_QUIET_SECONDS = 0.25
_RESTORE_SETTLE_SECONDS = 2


class CompactionInterrupted(Exception):
    """The conversation is no longer idle in its original terminal."""


class TurnState:
    """Whether a turn of one conversation is running, for the idle sensor (the watcher waits
    on the ``busy`` file alone: after Esc ``agy`` makes no model call for a finished background
    command until the person types, so reading the cancel there would only make it exit
    uselessly; the idle push still goes out after Esc, which is what this read is for).

    A turn runs while ``busy/<conversation>`` exists, which ``guard.sh`` touches on every
    ``PreInvocation`` and the ``Stop`` hook removes. ``agy`` fires no ``Stop`` on Esc, so
    the mark would stay; but it appends a row to the conversation database's
    ``executor_metadata`` when an execution ends, and field 1 of that row is the
    termination reason (2 is ``USER_CANCELED``, 4 a normal end). This reader notes the
    highest row index while the session is idle, and again whenever it sees the mark touched
    a second time; a later row with reason 2 means the turn ended. Normal ends are not read:
    ``Stop`` removes the mark for them, and a ``Stop`` continuation's first execution also
    ends with a row.

    Google documents none of this (the table, the protobuf, the enum): seen on ``agy``
    1.5.15. Every failure to read it, and a missing baseline, leave the turn running, so a
    working session is never taken for an idle one. The baseline taken on idle catches an Esc
    within a second of the turn's first ``PreInvocation``. A re-touch takes a new one: Esc and
    a retyped prompt can both land between polls, and that cancel belongs to the turn before.
    So an Esc within a second of a later model invocation, or before the first poll of a
    sensor started mid-turn, is missed and the session counts as busy until the next turn
    ends. The one way this fails open: a later build that renumbers the enum so that 2 marks
    an execution ending mid-turn would read as an Esc.
    """

    def __init__(self, proc_dir: Path, conversation: str) -> None:
        self._proc_dir = proc_dir
        self._conversation = conversation
        self._touched: int | None = None
        self._baseline: int | None = None
        self._cancelled = False

    def state(self) -> Literal["running", "idle", "cancelled"]:
        """``cancelled``: the mark is left over from an Esc. Callers serialize (the sensor's
        ``_observe_lock``): the reader keeps a baseline."""

        touched = busy_since(self._proc_dir, self._conversation)
        if touched is None:
            if self._touched is not None or self._baseline is None:
                self._touched = None
                self._cancelled = False
                self._baseline = self._last_index()
            return "idle"
        if touched != self._touched:
            retouched = self._touched is not None
            self._touched = touched
            self._cancelled = False
            if retouched or self._baseline is None:
                self._baseline = self._last_index()
                return "running"
        elif self._cancelled:
            return "cancelled"
        if self._baseline is None:
            self._baseline = self._last_index()
            return "running"
        rows = self._query("SELECT data FROM executor_metadata WHERE idx > ?", self._baseline)
        if rows is None or _USER_CANCELED not in (
            _termination_reason(data) for (data,) in rows if isinstance(data, bytes)
        ):
            return "running"
        # Sticky until the mark is touched again or removed, each of which takes a new baseline.
        self._cancelled = True
        return "cancelled"

    def _last_index(self) -> int | None:
        rows = self._query("SELECT COALESCE(MAX(idx), -1) FROM executor_metadata")
        return rows[0][0] if rows else None

    def _query(self, sql: str, *params: int) -> list[tuple[Any, ...]] | None:
        """The rows of a read-only query on the conversation's database, None when it fails."""

        database = _native_store().parent / "conversations" / f"{self._conversation}.db"
        try:
            with closing(
                sqlite3.connect(f"{database.as_uri()}?mode=ro", uri=True, timeout=0.2)
            ) as db:
                return db.execute(sql, params).fetchall()
        except (sqlite3.Error, ValueError):
            return None


@dataclass(frozen=True)
class _Turn:
    """What the transcript steps read since the last turn end say about it."""

    typed_step: str | None = None
    typed_at_ms: int | None = None
    user_text: str | None = None
    assistant_text: str | None = None
    # Every reply without a tool call, in order: the continuation the ``Stop`` hook asks for
    # (to restart the watcher) answers last and may not repeat the choice.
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
        self._turn = TurnState(proc_dir, conversation)
        self._poll_seconds = poll_seconds
        self._clock = clock if clock is not None else RealClock()
        self._transcript = transcript_path(_native_store(), conversation)
        request = read_json(request_path(proc_dir, conversation))
        existing = read_sensor_state(proc_dir, conversation)
        if existing is not None:
            self._offset = existing.offset
            self._injections_offset = existing.injections_offset
            self._armed = existing.armed
        else:
            initial = request.get("initial_offset") if request else None
            self._offset = (
                initial
                if type(initial) is int and initial >= 0
                else after_last_complete_turn(self._transcript)
            )
            self._injections_offset = 0
            self._armed = False
            self._persist_state()
        # A sensor that restarts mid-session must not take a wake for a return: only a typed
        # step the stored stretch has not seen is one.
        self._last_user_turn = stored_turn_id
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

    def _observe(self) -> Literal["running", "idle", "cancelled"]:
        """The turn's state; notes the moment the mark goes, from whichever caller sees it."""

        with self._observe_lock:
            state = self._turn.state()
            running = state == "running"
            if self._seen_running and not running:
                self._unreported = True
            self._seen_running = running
            self._publish("turn_active" if running else "idle")
            return state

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
        return self._observe() == "running" or self._unreported

    async def prompt_facts(self, kind: Literal["reminder", "ping"]) -> PromptFacts:
        """Report whether the session can wake for a prompt and (for reminders) compaction facts."""

        blocker = await asyncio.to_thread(self._wake_blocker)
        if blocker is not None:
            reason, retryable = blocker
            return PromptFacts(refusal=Refusal(reason=reason, retryable=retryable))
        if kind == "ping":
            return PromptFacts()

        tokens = await asyncio.to_thread(_context_tokens, self._transcript)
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
        notice_offset = offset if offset is not None else self._offset
        terminal = self._terminal
        submitted_at = None
        original = Draft()
        progress: list[Draft] = []
        command_started = False
        end = None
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
            await terminal.move_to_draft_end()
            await asyncio.sleep(_DRAFT_QUIET_SECONDS)
            draft = await terminal.read_settled_draft()
            await asyncio.sleep(_DRAFT_QUIET_SECONDS)
            await terminal.verify(self._proc_dir)
            if draft != await terminal.read_draft():
                raise DraftChanged("the input box changed while reading the draft")
            if draft.above or draft.below:
                raise TerminalUnavailable("agy is not showing the whole draft")
            await asyncio.to_thread(self._require_idle, offset)
            self._require_warm(expires_at)
            original, probed = await terminal.probe_draft(draft)
            progress.append(probed)
            await terminal.verify(self._proc_dir)
            await asyncio.to_thread(self._require_idle, offset)
            self._require_warm(expires_at)
            await terminal.clear_draft(progress)
            await asyncio.to_thread(self._require_idle, offset)
            command_started = True
            await terminal.type_compact()
            await terminal.verify(self._proc_dir)
            await terminal.require_compact_box()
            await asyncio.to_thread(self._require_idle, offset)
            submitted_at = self._require_warm(expires_at, before_enter=True)
            self._submitted_at = submitted_at
            await terminal.press_enter()
            end = await self._confirm_compact(terminal, offset, submitted_at)
        except (CompactionInterrupted, TerminalUnavailable) as exc:
            reason = str(exc)
        else:
            reason = None
        finally:
            if terminal is not None and progress:
                restored, draft_error = await self._recover_draft(
                    terminal, original, progress, command_started, submitted_at, end
                )
            else:
                restored, draft_error = False, None
        if end is not None:
            return CompactionOutcome(notice_offset=end, draft_error=draft_error)
        if submitted_at is not None:
            # The command may have reached the transcript even without a checkpoint.
            # Advance past it, but never past a typed return.
            tail = await asyncio.to_thread(self._read_tail, notice_offset)
            if tail is not None:
                steps, _start, after = tail
                if sum(is_typed_step(step) for _, step in steps) == 1 and _matches_submission(
                    _read_turn(steps), submitted_at
                ):
                    notice_offset = after
        return CompactionOutcome(
            skip_reason=reason,
            notice_offset=notice_offset,
            draft_note="The draft was put back in the input box." if restored else "",
            draft_error=draft_error,
        )

    @staticmethod
    def _require_warm(expires_at: int, *, before_enter: bool = False) -> int:
        now = time.time_ns() // 1_000_000
        if now >= expires_at:
            raise TerminalUnavailable(
                "the cache went cold before Enter" if before_enter else "the cache went cold"
            )
        return now

    async def _confirm_compact(self, terminal: Terminal, offset: int, submitted_at: int) -> int:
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
                    steps, _start, end = tail
                    turn = _read_turn(steps)
                    if turn.typed_step is not None:
                        if not _matches_submission(turn, submitted_at):
                            raise CompactionInterrupted("the user returned")
                        if _checkpoint(steps):
                            return end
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

    async def _recover_draft(
        self,
        terminal: Terminal,
        original: Draft,
        progress: list[Draft],
        command_started: bool,
        submitted_at: int | None,
        end: int | None,
    ) -> tuple[bool, str | None]:
        try:
            await terminal.verify(self._proc_dir)
            if end is not None:
                # agy can write the checkpoint before the input box accepts a paste.
                async with asyncio.timeout(_RESTORE_SETTLE_SECONDS):
                    while not await asyncio.to_thread(self._still_idle, end):
                        await asyncio.sleep(_DRAFT_QUIET_SECONDS)
            else:
                # A different transcript offset can itself be the reason for skipping.
                # Don't send keys to another conversation, even to recover a draft.
                await asyncio.to_thread(self._require_present)
            restored = await terminal.recover_draft(
                original,
                progress,
                remove_compact=command_started and end is None,
                enter_attempted=submitted_at is not None,
            )
            return restored, None
        except (TerminalUnavailable, CompactionInterrupted, TimeoutError) as exc:
            return False, str(exc) or type(exc).__name__

    def _require_present(self) -> None:
        if not conversation_present(self._conversation, unknown=False):
            raise CompactionInterrupted("the conversation is no longer confirmed in this terminal")

    def _require_idle(self, offset: int) -> None:
        if not self._still_idle(offset):
            raise CompactionInterrupted("another turn is running or just ended")

    def _still_idle(self, offset: int) -> bool:
        with self._observe_lock:
            self._require_present()
            try:
                size = self._transcript.stat().st_size
            except OSError as exc:
                raise TerminalUnavailable("agy's transcript could not be read") from exc
            if size != offset:
                raise CompactionInterrupted("the transcript changed during the compaction attempt")
            return self._turn.state() == "idle" and not self._unreported

    async def end_waiting(
        self, reason: str, *, last_turn_id: str | None, notice_offset: int | None = None
    ) -> None:
        await asyncio.to_thread(self._queue_end_notice, reason, last_turn_id, notice_offset)

    def _queue_end_notice(
        self, reason: str, last_turn_id: str | None, notice_offset: int | None
    ) -> None:
        with self._observe_lock:
            # The sensor may see a return before the sidecar arms its new stretch.
            if last_turn_id != self._last_user_turn:
                return
            offset = self._offset if notice_offset is None else notice_offset
        # agy can write the checkpoint while /compact is still finishing. The watcher
        # waits for the busy mark to clear; the hook rechecks for a typed return on delivery.
        if not conversation_present(self._conversation, unknown=False) or typed_since(
            str(self._transcript), offset
        ):
            return
        restart = start_instructions(self._proc_dir.name, self._conversation)
        turn_queue.enqueue(
            self._conversation,
            f"[Meridian] {reason} Meridian is no longer keeping the prompt "
            "cache warm. The watcher has stopped: messages from other sessions and finished "
            "spawn results will wait until the user's next prompt. Tell the user why and what "
            "will wait in your reply. They can also resume this session later with `--from`. "
            "Leave the watcher stopped unless you need to receive that work sooner. "
            f"To restart it yourself: {restart}",
            None,
            quiet=(self._proc_dir, offset),
        )

    def _wake_blocker(self) -> tuple[str, bool] | None:
        """Why the session cannot be woken right now, and whether retrying before cache expiry
        could succeed. A running turn or an Esc's leftover mark never makes the watcher exit,
        so nothing would wake the session (#1051)."""

        with self._observe_lock:
            state = self._turn.state()
            unreported = self._unreported
        if state == "running":
            return ("a turn is running", True)
        if state == "cancelled":
            return (
                "the last turn was cancelled (Esc); agy will not wake until the user types",
                False,
            )
        if unreported:
            return ("a turn end has not been reported yet", True)
        if not watcher_running(self._proc_dir, self._conversation, create=False):
            if quiet_path(self._proc_dir, self._conversation).exists():
                return ("no watcher is running (session is quiet)", False)
            return ("no watcher is running", True)
        return None

    def _persist_state(self) -> None:
        with suppress(OSError):
            write_sensor_state(
                self._proc_dir,
                self._conversation,
                SensorState(
                    offset=self._offset,
                    injections_offset=self._injections_offset,
                    armed=self._armed,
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
            state = await asyncio.to_thread(self._observe)
            if not await asyncio.to_thread(conversation_present, self._conversation):
                if not self._left:
                    self._left = True
                    self._armed = False
                    quiet_path(self._proc_dir, self._conversation).unlink(missing_ok=True)
                    yield IdleEvent(
                        kind="user_prompt",
                        harness_session_id=self._conversation,
                        turn_id=None,
                    )
                    await asyncio.to_thread(self._persist_state)
                continue
            self._left = False
            if self._unreported or state == "idle":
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


_RESTART_WATCHER = "Restart the watcher as a daemon before ending this turn."


def format_idle_prompt(prompt: IdlePromptContent) -> str:
    """Wrap core's idle prompt policy text with agy's inbox framing and watcher protocol."""

    if prompt.kind == "ping":
        body = (
            "[Meridian] Keepwarm ping. Waiting for the user, keeping warm. "
            f"{_RESTART_WATCHER} Reply briefly and do no other work this turn."
        )
        if prompt.stop_offered:
            body += (
                " To end this stretch's pings, end your reply with a last line that is "
                f"exactly {prompt.stop_word}: you then accept the cache going cold before the "
                "user returns. Otherwise reply briefly; Meridian may send another ping "
                "if any are left."
            )
        return body
    base = f"[Meridian] State reminder. {prompt.reminder_task} {_RESTART_WATCHER}"
    if not prompt.choices:
        return base
    return f"{base} {prompt.choices_intro}\n" + "\n".join(
        [*prompt.choices, "- anything else: leave the conversation as it is."]
    )


__all__ = ["AgyIdleSensor", "detect_ttl", "format_idle_prompt"]
