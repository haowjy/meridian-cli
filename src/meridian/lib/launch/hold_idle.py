"""Idle notices for a primary row a process holds, as ``agy``'s MCP server holds one.

The held row has no Meridian-run harness process, so the hosting process runs the idle
sidecar on its own loop, for the row's lifetime, with a sensor its harness provides.
"""

from __future__ import annotations

import asyncio
from collections.abc import Callable

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.harness.idle_types import (
    DetectIdleTtl,
    FormatIdlePrompt,
    IdleSensor,
    SidecarContext,
)
from meridian.lib.idle import sidecar
from meridian.lib.idle.service import IdleService, close_on_launch
from meridian.lib.idle.timeline import epoch_ms


async def run_hold_idle(
    make_sensor: Callable[[str | None], IdleSensor],
    ctx: SidecarContext,
    *,
    reattach: bool = False,
    clock: Clock | None = None,
    detect_ttl: DetectIdleTtl | None = None,
    format_idle_prompt: FormatIdlePrompt | None = None,
) -> None:
    """Close the session's previous stretch on reopen, then drive idle policy until cancelled.

    Adopting a session in a new TUI process is reopening it, which ends the stretch the
    previous process left open; reattaching inside the same running TUI (``reattach``, e.g.
    an MCP server restart or a retried hold) preserves the open stretch and pending prompt.
    The sensor gets the turn the stored stretch last saw, read before the sidecar's first
    arm replaces it.
    """

    harness = str(ctx.harness_id)
    resolved_clock = clock if clock is not None else RealClock()
    service = await asyncio.to_thread(
        IdleService,
        env=ctx.env,
        interactive=True,
        now_ms=lambda: epoch_ms(resolved_clock),
        detect_ttl=detect_ttl,
        format_idle_prompt=format_idle_prompt,
    )
    state = await asyncio.to_thread(service.store.read, harness, ctx.harness_session_id)
    if not reattach:
        await asyncio.to_thread(
            close_on_launch, harness=harness, session=ctx.harness_session_id, env=ctx.env
        )
    sensor = make_sensor(state.last_turn_id if state is not None else None)
    await sidecar.run(sensor, ctx, service=service, clock=resolved_clock, reattach=reattach)


__all__ = ["run_hold_idle"]
