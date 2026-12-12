"""Keepwarm for harnesses whose sensor takes prompts (``PromptSink``): the stretch's record, the
reply rule, and the driver that times the prompts. Claude's mod keeps its own copy of the record
and the rule in TypeScript (``claude_runtime/meridian-idle/hooks/keepwarm.ts``); change them
together."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable
from contextlib import suppress
from dataclasses import dataclass
from typing import Literal

from meridian.lib.core.clock import Clock
from meridian.lib.harness.idle_types import (
    CompactionOutcome,
    CompactSink,
    IdleEvent,
    PromptSink,
    SidecarContext,
)
from meridian.lib.idle.service import ArmResult, IdlePolicyConfig, IdleService
from meridian.lib.idle.timeline import epoch_ms, sleep_until_epoch_ms
from meridian.lib.state.idle_store import IdleState

STOP = "stop-waiting"
COMPACT = "compact-now"
Choice = Literal["stop-waiting", "compact-now"]
COMPACT_QUIET_MS = 10_000
# Every check before a ping stops this long before the cache would expire.
EXPIRY_MARGIN_MS = 60_000
# Backoff delays when a sensor refuses a prompt (e.g. watcher starting), capped before cold_at.
_SEND_RETRY_DELAYS_MS = (15_000, 30_000, 60_000)
_NO_PROMPTS = "Meridian has no more idle prompts for this stretch."

_QUOTES = (("'", "'"), ('"', '"'), ("\u2018", "\u2019"), ("\u201c", "\u201d"), ("`", "`"))


def reply_choice(reply: str) -> Choice | None:
    """The last non-empty line, alone or inside one pair of quotes or backticks."""

    lines = reply.strip().split("\n")
    line = lines[-1].strip() if lines else ""
    for opening, closing in _QUOTES:
        if len(line) >= 2 and line.startswith(opening) and line.endswith(closing):
            line = line[len(opening) : len(line) - len(closing)]
            break
    return line if line in (STOP, COMPACT) else None


@dataclass
class Stretch:
    """What the sidecar remembers of one stretch's keepwarm. In memory only: a sidecar that
    restarts has none, which sends no more pings (never an extra one)."""

    stretch: int
    # Prompts this stretch may take with keepwarm on, the reminder's slot included.
    # 0 when keepwarm is off: only an owed reminder can go out.
    limit: int
    # The gap core placed between a turn's end and the warning, from the arm that placed it.
    lead_ms: int | None = None
    sent: int = 0
    warned: bool = False
    ended: bool = False

    # A reminder the warning could not send is the stretch's next prompt, before any ping.
    reminder_owed: bool = False

    def next_kind(self) -> Literal["reminder", "ping"] | None:
        """What the stretch sends next, as the mod's ``nextKind``: an owed reminder (until the
        stretch's slots are used up), else a ping while keepwarm is on and slots remain."""

        if self.ended or (self.limit and self.sent >= self.limit):
            return None
        if self.reminder_owed:
            return "reminder"
        return "ping" if self.limit else None

    def due(self) -> bool:
        return self.warned and self.lead_ms is not None and self.next_kind() is not None


class Keepwarm:
    """Times the prompts a ``PromptSink`` gets in a stretch: the state reminder when the warning
    acts, then keepwarm pings. Every prompt goes through ``_send_next``."""

    def __init__(
        self,
        sink: PromptSink,
        *,
        ctx: SidecarContext,
        service: IdleService,
        clock: Clock,
        harness: str,
        busy: Callable[[], Awaitable[bool]],
        report: Callable[[BaseException], None],
        report_compaction: Callable[[str], None],
        report_prompt_skipped: Callable[[str, str, bool], None],
        step_handled: Callable[[Literal["ping", "compaction"]], None],
    ) -> None:
        self._sink = sink
        self._ctx = ctx
        self._service = service
        self._clock = clock
        self._harness = harness
        self._busy = busy
        self._report = report
        self._report_compaction = report_compaction
        self._report_prompt_skipped = report_prompt_skipped
        self._step_handled = step_handled
        self._stretch: Stretch | None = None
        self._ping_task: asyncio.Task[None] | None = None
        self._pending_compaction: tuple[Stretch, asyncio.Task[None]] | None = None

    async def on_warn(self, arm: ArmResult, *, remind: bool, due_ms: int) -> None:
        """The warning acted: send the state reminder, else ping 1 when keepwarm is on. The
        reminder takes ping 1's slot with keepwarm on and none with it off."""

        kw = self._stretch if self._stretch and self._stretch.stretch == arm.stretch else None
        if kw is None:
            # A sidecar with no record sends the reminder and no pings.
            assert arm.stretch is not None
            kw = self._stretch = Stretch(arm.stretch, limit=0)
        kw.warned = True
        kw.reminder_owed = kw.reminder_owed or remind
        policy = (await asyncio.to_thread(self._service.config_for, self._harness)).policy
        await self._send_next(
            kw, cold_at=due_ms + policy.warn_minutes * 60_000 - EXPIRY_MARGIN_MS, policy=policy
        )

    async def on_turn_end(self, event: IdleEvent, result: ArmResult) -> None:
        """Keep the stretch's record from an arm: its start, its lead, its reply; schedule the
        next ping."""

        if result.stretch is None:
            await self.close(
                reason="the user returned" if event.implies_return else "the stretch closed"
            )
            return
        await self._cancel_compact(
            "the user returned" if event.implies_return else "another turn ended",
            notify=not event.implies_return,
        )
        policy = (await asyncio.to_thread(self._service.config_for, self._harness)).policy
        kw = self._stretch
        if kw is None or kw.stretch != result.stretch:
            await self._cancel_ping()
            if kw is not None:
                await self._end_waiting(kw, None)
            limit = policy.keepwarm_pings if policy.keepwarm else 0
            kw = self._stretch = Stretch(result.stretch, limit)
        now = epoch_ms(self._clock)
        if kw.lead_ms is None and result.warn_at is not None:
            kw.lead_ms = result.warn_at - now
        choice = next(
            (
                choice
                for reply in event.prompt_replies
                if (choice := reply_choice(reply)) == STOP
                or (choice == COMPACT and event.compact_offered)
            ),
            None,
        )
        if not (kw.ended or event.implies_return):
            if choice == COMPACT and isinstance(self._sink, CompactSink):
                await self._cancel_ping()
                cold_at = (
                    None
                    if kw.lead_ms is None
                    else now + kw.lead_ms + policy.warn_minutes * 60_000 - EXPIRY_MARGIN_MS
                )
                task = asyncio.create_task(
                    self._compact(self._sink, kw, now + COMPACT_QUIET_MS, cold_at)
                )
                self._pending_compaction = kw, task
                return
            if choice == STOP:
                await self._end_waiting(kw, "You chose stop-waiting.")
            elif event.prompt_delivered and kw.sent and kw.next_kind() is None:
                await self._end_waiting(kw, _NO_PROMPTS)
        await self._cancel_ping()
        if not event.implies_return and kw.due():
            assert kw.lead_ms is not None
            fire_at = now + kw.lead_ms
            cold_at = fire_at + policy.warn_minutes * 60_000 - EXPIRY_MARGIN_MS
            self._ping_task = asyncio.create_task(self._ping_safely(kw, fire_at, cold_at, policy))

    async def _end_waiting(
        self, kw: Stretch, reason: str | None, *, notice_offset: int | None = None
    ) -> None:
        if kw.ended:
            return
        kw.ended = True
        if reason is None or not self._ctx.tui_alive():
            return
        # A turn can cancel the timer that reached this transition. Once ended, the
        # notice must finish checking for a return even if that timer goes away.
        notice = asyncio.create_task(self._notify_end(kw, reason, notice_offset))
        try:
            await asyncio.shield(notice)
        except asyncio.CancelledError:
            await notice
            raise

    async def _notify_end(self, kw: Stretch, reason: str, notice_offset: int | None) -> None:
        try:
            state = await self._open_state(kw)
            if state is not None and self._stretch is kw:
                await self._sink.end_waiting(
                    reason, last_turn_id=state.last_turn_id, notice_offset=notice_offset
                )
        except Exception as exc:
            self._report(exc)

    async def close(self, *, reason: str = "the session closed") -> None:
        """A return or teardown: cancel pending work and forget the stretch."""

        await self._cancel_ping()
        await self._cancel_compact(reason, notify=False)
        if self._stretch is not None:
            await self._end_waiting(self._stretch, None)
        self._stretch = None

    async def _cancel_compact(self, reason: str, *, notify: bool) -> None:
        pending = self._pending_compaction
        self._pending_compaction = None
        if pending is None:
            return
        kw, task = pending
        if task.done():
            return
        if kw.ended:
            # The outcome already won; don't cancel its in-flight inbox write.
            await task
            return
        task.cancel()
        with suppress(asyncio.CancelledError):
            await task
        await self._finish_compact(kw, CompactionOutcome(skip_reason=reason), notify=notify)

    async def _finish_compact(
        self, kw: Stretch, outcome: CompactionOutcome, *, notify: bool = True
    ) -> None:
        if outcome.skip_reason is None:
            self._report_compaction("compacted")
            message = "Idle compaction finished."
        else:
            self._report_compaction(f"compaction skipped: {outcome.skip_reason}")
            message = f"Compaction was skipped: {outcome.skip_reason}."
            if outcome.draft_note:
                message += f" {outcome.draft_note}"
        if outcome.draft_error:
            self._report_compaction(f"draft not restored: {outcome.draft_error}")
        await self._end_waiting(
            kw, message if notify else None, notice_offset=outcome.notice_offset
        )

    async def _compact(
        self, sink: CompactSink, kw: Stretch, quiet_at: int, cold_at: int | None
    ) -> None:
        try:
            await sleep_until_epoch_ms(
                self._clock, quiet_at if cold_at is None else min(quiet_at, cold_at)
            )
            if not self._ctx.tui_alive() or await self._open_state(kw) is None:
                outcome = CompactionOutcome(skip_reason="the stretch closed")
            elif await self._busy():
                outcome = CompactionOutcome(skip_reason="another turn is running")
            else:
                outcome = await sink.compact(expires_at=cold_at)
        except Exception as exc:
            self._report(exc)
            outcome = CompactionOutcome(skip_reason="Meridian could not complete the attempt")
        await self._finish_compact(kw, outcome)
        self._step_handled("compaction")

    async def _cancel_ping(self) -> None:
        task = self._ping_task
        self._ping_task = None
        if task is None:
            return
        task.cancel()
        with suppress(asyncio.CancelledError, Exception):
            await task

    async def _ping_safely(
        self, kw: Stretch, fire_at: int, cold_at: int, policy: IdlePolicyConfig
    ) -> None:
        try:
            await self._ping(kw, fire_at, cold_at, policy)
        except asyncio.CancelledError:
            raise
        except BaseException as exc:
            self._report(exc)
        self._step_handled("ping")

    async def _ping(
        self, kw: Stretch, fire_at: int, cold_at: int, policy: IdlePolicyConfig
    ) -> None:
        """One later prompt, one lead after a turn that ended in this stretch. A turn running
        then skips it without a slot: that turn's own end schedules the next."""

        await sleep_until_epoch_ms(self._clock, fire_at)
        if not self._ctx.tui_alive() or kw.ended:
            return
        if await self._busy():
            return
        # Something else may have closed the stretch (a new process, ``meridian idle return``):
        # only the store says so.
        if await self._open_state(kw) is None:
            await self._end_waiting(kw, None)
            return
        await self._send_next(kw, cold_at=cold_at, policy=policy)

    async def _open_state(self, kw: Stretch) -> IdleState | None:
        states = await asyncio.to_thread(
            self._service.status, harness=self._harness, session=self._ctx.harness_session_id
        )
        return states[0] if states and states[0].stretch == kw.stretch else None

    async def _retry_safely(
        self,
        kw: Stretch,
        retry_at: int,
        cold_at: int,
        policy: IdlePolicyConfig,
        attempt: int,
        last_refusal: str,
    ) -> None:
        try:
            await sleep_until_epoch_ms(self._clock, retry_at)
            if not self._ctx.tui_alive() or kw.ended:
                return
            if await self._open_state(kw) is None:
                await self._end_waiting(kw, None)
                return
            await self._send_next(
                kw,
                cold_at=cold_at,
                policy=policy,
                retry_attempt=attempt,
                last_refusal=last_refusal,
            )
        except asyncio.CancelledError:
            raise
        except BaseException as exc:
            self._report(exc)
        self._step_handled("ping")

    async def _send_next(
        self,
        kw: Stretch,
        *,
        cold_at: int,
        policy: IdlePolicyConfig,
        retry_attempt: int = 0,
        last_refusal: str | None = None,
    ) -> None:
        """Send the stretch's next prompt, an owed reminder else a ping, unless the cache is
        cold by ``cold_at``: then the stretch ends, since a prompt would only prefill again."""

        if kw.ended:
            return
        kind = kw.next_kind()
        if kind is None:
            if not kw.sent:
                await self._end_waiting(kw, _NO_PROMPTS)
            return
        if epoch_ms(self._clock) >= cold_at:
            await self._end_waiting(
                kw, "It is too late to send an idle prompt before the cache goes cold."
            )
            return
        # The slot is taken before the send and given back only when the sensor says nothing
        # was queued: a send cancelled mid-way (its inbox write still lands) stays spent, so
        # a stretch can lose a ping but never exceed its limit.
        kw.sent += 1
        if kind == "reminder":
            kw.reminder_owed = False
        outcome = await self._sink.send(
            kind,
            stop_offered=kw.limit > 0,
            expires_at=cold_at,
            compact_min_tokens=policy.compact_min_tokens,
        )
        if outcome.compact_skip_reason is not None:
            self._report_compaction(f"compaction not offered: {outcome.compact_skip_reason}")
        if not outcome.sent:
            kw.sent -= 1
            if kind == "reminder":
                kw.reminder_owed = True
            reason = outcome.refused_reason or "sensor refused prompt"
            delay_ms = _SEND_RETRY_DELAYS_MS[min(retry_attempt, len(_SEND_RETRY_DELAYS_MS) - 1)]
            retry_at = epoch_ms(self._clock) + delay_ms
            will_retry = outcome.retryable and retry_at < cold_at
            if reason != last_refusal or not will_retry:
                self._report_prompt_skipped(kind, reason, will_retry)
            if will_retry:
                if self._ping_task is not None and self._ping_task is not asyncio.current_task():
                    await self._cancel_ping()
                self._ping_task = asyncio.create_task(
                    self._retry_safely(kw, retry_at, cold_at, policy, retry_attempt + 1, reason)
                )
