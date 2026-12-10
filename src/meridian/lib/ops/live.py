"""`meridian live`: the running primary sessions on this machine, in every project."""

from __future__ import annotations

import os
from datetime import UTC, datetime
from typing import Literal

from pydantic import BaseModel, ConfigDict, model_serializer

from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, ALL_SPAWN_STATUSES
from meridian.lib.core.formatting import tabular
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import machine_label
from meridian.lib.ops.spawn.models import SpawnListEntry, SpawnListInput, SpawnListOutput
from meridian.lib.ops.spawn.read import spawn_list_sync
from meridian.lib.platform.mux import attach_command


class LiveInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    details: bool = False


class LiveOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    listing: SpawnListOutput
    details: bool = False

    @model_serializer(mode="plain")
    def _serialize(self) -> object:
        # The same rows as `spawn list --global --primary --json`.
        return self.listing.model_dump()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        rows = [entry for entry in self.listing.spawns if entry.primary is not None]
        if not rows:
            return f"No live primary sessions on {machine_label()}."
        now = datetime.now(UTC)
        statuses = [(entry, primary_status(entry, now)) for entry in rows]
        reachable = sum(1 for _, status in statuses if status.reachable)
        counts = [f"{reachable} reachable"]
        if len(rows) > reachable:
            counts.append(f"{len(rows) - reachable} no route")
        title = f"LIVE PRIMARIES ({machine_label()} · {', '.join(counts)})"
        table = [["CHAT", "PROJECT", "AGENT", "WORK", "STATE", "CHILDREN", "TERM"]]
        table.extend(_row(entry, status) for entry, status in statuses)
        # Narrow terminals lose TERM, CHILDREN, then AGENT; AGENT and WORK clip.
        lines = [title, "", tabular(table, free_text=(2, 3), drop=(6, 5, 2), header=True)]
        if self.details:
            lines.extend(["", *_details(rows)])
        lines.extend(
            [
                "",
                'Message: meridian message <chat_id> "..."  (--wake if COLD)',
            ]
        )
        if not self.details:
            lines.append("More: --details (spawn, agent, harness, cwd, attach)")
        if reachable == 0:
            # A sandbox that blocks the control socket directory hides every socket, and a
            # sandbox Meridian did not record (or one recorded as unconstrained) can't be detected.
            lines.append(
                "No route to any of them: most likely this runs in a sandbox that blocks "
                "access to their message sockets. Run `meridian live` through the `meridian` "
                "MCP tool, or from a terminal."
            )
        return "\n".join(lines)


def _agent(entry: SpawnListEntry) -> str:
    if entry.agent and entry.model:
        return f"{entry.agent} ({entry.model})"
    return entry.agent or entry.model or "-"


def _age(since: str, now: datetime) -> str:
    start = datetime.fromisoformat(since.replace("Z", "+00:00"))
    seconds = max(0, int((now - start).total_seconds()))
    if seconds < 60:
        return f"{seconds}s"
    if seconds < 3600:
        return f"{seconds // 60}m"
    if seconds < 86400:
        return f"{seconds // 3600}h"
    return f"{seconds // 86400}d"


_ACTIVITY = {
    "unknown": "running",
    "turn_active": "working",
    "waiting": "waiting on you",
    "starting": "starting",
    "finalizing": "stopping",
}


PrimaryState = Literal["waiting", "working", "idle"]


class PrimaryStatus(BaseModel):
    """What a live primary is doing, decided once for `meridian live` and the dashboard."""

    model_config = ConfigDict(frozen=True)

    state: PrimaryState
    """Its own turn: ``working`` is mid-turn (or a harness that reports no turn edges);
    spawns running under an idle primary leave it ``idle``."""
    warm: bool
    """Idle, and a message still reaches its prompt cache."""
    reachable: bool
    """Whether `meridian message` can reach the session's control socket."""
    words: str


def primary_status(entry: SpawnListEntry, now: datetime) -> PrimaryStatus:
    primary = entry.primary
    assert primary is not None
    state: PrimaryState
    warm = False
    if entry.idle is not None:
        state, words = "idle", f"idle {_age(entry.idle.since, now)}"
        if entry.idle.warm_until is not None:
            warm = now < datetime.fromisoformat(entry.idle.warm_until.replace("Z", "+00:00"))
            words += " (warm)" if warm else " (COLD)"
    else:
        # A harness's `waiting` (a question, a permission prompt) is the only activity that
        # needs the person; `spawn_idle` reports no idle stretch for it.
        if entry.activity == "waiting":
            state = "waiting"
        elif entry.activity == "idle":
            state = "idle"
        else:
            state = "working"
        words = _ACTIVITY.get(entry.activity or "", entry.activity or "running")
    if primary.is_caller:
        words += " (you)"
    if not primary.reachable:
        words += ", no route"
    return PrimaryStatus(state=state, warm=warm, reachable=primary.reachable, words=words)


def _row(entry: SpawnListEntry, status: PrimaryStatus) -> list[str]:
    primary = entry.primary
    assert primary is not None
    term = primary.mux_terminal
    return [
        primary.chat_id or entry.spawn_id,
        entry.located.project_name if entry.located else "-",
        _agent(entry),
        entry.work_id or "-",
        status.words,
        f"{primary.active_children} active" if primary.active_children else "-",
        (term.label if term is not None else "") or "-",
    ]


def _details(rows: list[SpawnListEntry]) -> list[str]:
    """One block per primary, each value whole on its line so it copies cleanly."""

    blocks: list[str] = []
    for entry in rows:
        primary = entry.primary
        assert primary is not None
        term = primary.mux_terminal
        attach = attach_command(term, os.environ) if term is not None else None
        blocks.append(
            "\n".join(
                [
                    primary.chat_id or entry.spawn_id,
                    f"  spawn:   {entry.spawn_id}",
                    f"  agent:   {_agent(entry)}",
                    f"  harness: {primary.harness or '-'}",
                    f"  cwd:     {primary.cwd or '-'}",
                    f"  attach:  {attach or '-'}",
                ]
            )
        )
    return blocks


def live_sync(payload: LiveInput) -> LiveOutput:
    listing = spawn_list_sync(
        SpawnListInput(
            statuses=tuple(s for s in ALL_SPAWN_STATUSES if s in ACTIVE_SPAWN_STATUSES),
            primary=True,
            limit=None,
            all_projects=True,
        )
    )
    return LiveOutput(
        listing=listing,
        details=payload.details,
    )


__all__ = [
    "LiveInput",
    "LiveOutput",
    "PrimaryState",
    "PrimaryStatus",
    "live_sync",
    "primary_status",
]
