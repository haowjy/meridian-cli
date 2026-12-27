"""Asyncio prompt timer, retry loop, and compaction driver for ``PromptSink`` sidecars (agy)."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable
from contextlib import suppress
from typing import Literal

from meridian.lib.core.clock import Clock
from meridian.lib.harness.idle_types import (
    CompactionOutcome,
    CompactSink,
    IdleEvent,
    PromptSink,
    SidecarContext,
)
from meridian.lib.idle import keepwarm as keepwarm_policy
from meridian.lib.idle.keepwarm import COMPACT_QUIET_MS
from meridian.lib.idle.service import ArmResult, FireResult, IdleService
from meridian.lib.idle.timeline import epoch_ms, sleep_until_epoch_ms
from meridian.lib.state.idle_store import IdleState, PromptKind

# Backoff delays when a sensor refuses a prompt (e.g. watcher starting), capped before cold_at.
_SEND_RETRY_DELAYS_MS = (15_000, 30_000, 60_000)


class Keepwarm:
    """Drives timed prompts and idle compaction for a ``PromptSink`` sidecar.

    All policy decisions (what to send, slot budgets, reply choices, deadlines) live in
    ``IdleService`` and ``keepwarm.py``; this class owns only the asyncio tasks and retries.
    """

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
        self._stretch: int | None = None
        self._ping_task: asyncio.Task[None] | None = None
        self._pending_compaction: asyncio.Task[None] | None = None
        self._compact_finished = False

    async def recover(self) -> None:
        """Restore active stretch and any pending prompt timer after an MCP server reattach."""

        idle_state, kw = await asyncio.to_thread(
            lambda: (
                self._service.store.read(self._harness, self._ctx.harness_session_id),
                self._service.keepwarm_store.read(self._harness, self._ctx.harness_session_id),
            )
        )
        if (
            idle_state is None
            or not idle_state.stretch_open
            or kw is None
            or kw.stretch != idle_state.stretch
        ):
            return
        stretch = idle_state.stretch
        self._stretch = stretch
        if not kw.warned or kw.ended or kw.pending_prompt is not None or kw.cold_at_ms is None:
            return
        due_kind = keepwarm_policy.next_kind(kw)
        if due_kind is None:
            return
        fire_at = (
            kw.next_prompt_at_ms if kw.next_prompt_at_ms is not None else epoch_ms(self._clock)
        )
        await self._cancel_ping()
        self._ping_task = asyncio.create_task(
            self._delayed_send(
                stretch,
                due_kind,
                fire_at,
                kw.cold_at_ms,
                check_busy=True,
            )
        )

    async def on_warn(self, arm: ArmResult, fired: FireResult) -> None:
        """The warning acted: follow core's prompt decision."""

        if arm.stretch is None:
            return
        self._stretch = arm.stretch
        if (
            fired.prompt_action == "send"
            and fired.prompt_kind is not None
            and fired.prompt_cold_at is not None
        ):
            await self._send_next(arm.stretch, kind=fired.prompt_kind, cold_at=fired.prompt_cold_at)

    async def on_turn_end(self, event: IdleEvent, result: ArmResult) -> None:
        """Apply core's prompt decision from an ``arm`` result."""

        if result.stretch is None:
            await self.close(
                reason="the user returned" if event.implies_return else "the stretch closed"
            )
            return
        await self._cancel_compact(
            "the user returned" if event.implies_return else "another turn ended",
        )
        if self._stretch != result.stretch:
            await self._cancel_ping()
            self._stretch = result.stretch
        if (
            not event.implies_return
            and result.prompt_action == "compact"
            and isinstance(self._sink, CompactSink)
        ):
            await self._cancel_ping()
            now = epoch_ms(self._clock)
            self._compact_finished = False
            self._pending_compaction = asyncio.create_task(
                self._compact(
                    self._sink,
                    result.stretch,
                    now + COMPACT_QUIET_MS,
                    result.compact_deadline_ms,
                )
            )
            return
        await self._cancel_ping()
        if (
            not event.implies_return
            and result.prompt_action == "schedule"
            and result.next_prompt_at is not None
            and result.prompt_cold_at is not None
            and result.prompt_kind is not None
        ):
            self._ping_task = asyncio.create_task(
                self._delayed_send(
                    result.stretch,
                    result.prompt_kind,
                    result.next_prompt_at,
                    result.prompt_cold_at,
                    check_busy=True,
                )
            )

    async def on_compaction(self) -> None:
        """Auto-compaction ended the stretch's prompts: cancel any pending timer."""

        await self._cancel_ping()

    async def close(self, *, reason: str = "the session closed") -> None:
        """A return or teardown: cancel pending work and forget the stretch."""

        await self._cancel_ping()
        await self._cancel_compact(reason)
        self._stretch = None

    async def _cancel_compact(self, reason: str) -> None:
        task = self._pending_compaction
        self._pending_compaction = None
        if task is None or task.done():
            return
        if self._compact_finished:
            await task
            return
        task.cancel()
        with suppress(asyncio.CancelledError):
            await task
        self._finish_compact(CompactionOutcome(skip_reason=reason))

    def _finish_compact(self, outcome: CompactionOutcome) -> None:
        self._compact_finished = True
        if outcome.skip_reason is None:
            self._report_compaction("compacted")
        else:
            self._report_compaction(f"compaction skipped: {outcome.skip_reason}")

    async def _compact(
        self, sink: CompactSink, stretch: int, quiet_at: int, cold_at: int | None
    ) -> None:
        try:
            await sleep_until_epoch_ms(
                self._clock, quiet_at if cold_at is None else min(quiet_at, cold_at)
            )
            if not self._ctx.tui_alive() or await self._open_state(stretch) is None:
                outcome = CompactionOutcome(skip_reason="the stretch closed")
            elif await self._busy():
                outcome = CompactionOutcome(skip_reason="another turn is running")
            else:
                outcome = await sink.compact(expires_at=cold_at)
        except Exception as exc:
            self._report(exc)
            outcome = CompactionOutcome(skip_reason="Meridian could not complete the attempt")
        self._finish_compact(outcome)
        self._step_handled("compaction")

    async def _cancel_ping(self) -> None:
        task = self._ping_task
        self._ping_task = None
        if task is None:
            return
        task.cancel()
        with suppress(asyncio.CancelledError, Exception):
            await task

    async def _delayed_send(
        self,
        stretch: int,
        kind: PromptKind,
        fire_at: int,
        cold_at: int,
        *,
        check_busy: bool,
        retry_attempt: int = 0,
        last_refusal: str | None = None,
    ) -> None:
        """Sleep until ``fire_at``, verify the stretch is still open, then send or retry."""

        try:
            await sleep_until_epoch_ms(self._clock, fire_at)
            if (
                self._ctx.tui_alive()
                and self._stretch == stretch
                and not (check_busy and await self._busy())
                and await self._open_state(stretch) is not None
            ):
                await self._send_next(
                    stretch,
                    kind=kind,
                    cold_at=cold_at,
                    retry_attempt=retry_attempt,
                    last_refusal=last_refusal,
                )
        except asyncio.CancelledError:
            raise
        except BaseException as exc:
            self._report(exc)
        self._step_handled("ping")

    async def _open_state(self, stretch: int) -> IdleState | None:
        states = await asyncio.to_thread(
            self._service.status,
            harness=self._harness,
            session=self._ctx.harness_session_id,
        )
        return states[0] if states and states[0].stretch == stretch else None

    async def _send_next(
        self,
        stretch: int,
        *,
        kind: PromptKind,
        cold_at: int,
        retry_attempt: int = 0,
        last_refusal: str | None = None,
    ) -> None:
        """Check sensor facts, claim the prompt slot from core, then deliver."""

        facts = await self._sink.prompt_facts(kind)
        if facts.refusal is not None:
            reason = facts.refusal.reason or "sensor refused prompt"
            delay_ms = _SEND_RETRY_DELAYS_MS[min(retry_attempt, len(_SEND_RETRY_DELAYS_MS) - 1)]
            retry_at = epoch_ms(self._clock) + delay_ms
            will_retry = facts.refusal.retryable and retry_at < cold_at
            if reason != last_refusal or not will_retry:
                self._report_prompt_skipped(kind, reason, will_retry)
            if will_retry:
                if self._ping_task is not None and self._ping_task is not asyncio.current_task():
                    await self._cancel_ping()
                self._ping_task = asyncio.create_task(
                    self._delayed_send(
                        stretch,
                        kind,
                        retry_at,
                        cold_at,
                        check_busy=False,
                        retry_attempt=retry_attempt + 1,
                        last_refusal=reason,
                    )
                )
            return

        claimed = await asyncio.to_thread(
            self._service.claim_prompt,
            harness=self._harness,
            session=self._ctx.harness_session_id,
            stretch=stretch,
            context_tokens=facts.context_tokens,
            can_compact=facts.can_compact,
            compact_unavailable_reason=facts.compact_unavailable_reason,
        )
        if claimed.compact_skip_reason is not None:
            self._report_compaction(f"compaction not offered: {claimed.compact_skip_reason}")
        if claimed.action != "send":
            if claimed.reason is not None:
                self._report_prompt_skipped(kind, claimed.reason, False)
            return
        assert claimed.nonce is not None and claimed.text is not None
        outcome = await self._sink.send(
            nonce=claimed.nonce,
            text=claimed.text,
            expires_at=cold_at,
        )
        if outcome.refusal is not None:
            self._report_prompt_skipped(claimed.kind or kind, outcome.refusal.reason, False)


__all__ = ["Keepwarm"]
