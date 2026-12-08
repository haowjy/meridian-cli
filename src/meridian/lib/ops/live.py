"""`meridian live`: the running primary sessions on this machine, in every project."""

from __future__ import annotations

import os
from collections.abc import Mapping, Sequence
from datetime import UTC, datetime
from typing import NamedTuple

from pydantic import BaseModel, ConfigDict, model_serializer

from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, ALL_SPAWN_STATUSES
from meridian.lib.core.formatting import tabular
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import machine_label
from meridian.lib.ops.runtime import resolve_roots_for_read
from meridian.lib.ops.spawn.models import SpawnListEntry, SpawnListInput, SpawnListOutput
from meridian.lib.ops.spawn.read import spawn_list_sync
from meridian.lib.platform.mux import attach_command
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.primary_meta import read_primary_surface_metadata
from meridian.lib.state.spawn_status import read_derived


class LiveInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    details: bool = False


class PrimaryLaunch(NamedTuple):
    """What `--details` adds about a primary's launch; text only, so not in the JSON rows."""

    harness: str
    cwd: str


class LiveOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    listing: SpawnListOutput
    details: bool = False
    launches: dict[str, PrimaryLaunch] = {}
    """``--details``' launch facts by spawn ID."""

    @model_serializer(mode="plain")
    def _serialize(self) -> object:
        # The same rows as `spawn list --global --primary --json`.
        return self.listing.model_dump()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        rows = [entry for entry in self.listing.spawns if entry.primary is not None]
        if not rows:
            return f"No live primary sessions on {machine_label()}."
        reachable = sum(1 for entry in rows if entry.primary and entry.primary.reachable)
        counts = [f"{reachable} reachable"]
        if len(rows) > reachable:
            counts.append(f"{len(rows) - reachable} no route")
        title = f"LIVE PRIMARIES ({machine_label()} · {', '.join(counts)})"
        table = [["CHAT", "PROJECT", "AGENT", "WORK", "STATE", "CHILDREN", "TERM"]]
        table.extend(_row(entry) for entry in rows)
        lines = [title, "", tabular(table)]
        if self.details:
            lines.extend(["", *_details(rows, self.launches)])
        lines.extend(
            [
                "",
                'Message: meridian message <chat_id> "..."  (add --wake for a COLD session)',
            ]
        )
        if not self.details:
            lines.append("More: --details (spawn, harness, cwd, attach command)")
        if reachable == 0:
            # A sandbox with a private /tmp hides every control socket, and a sandbox Meridian
            # did not record (or one recorded as unconstrained) can't be detected.
            lines.append(
                "No route to any of them: most likely this runs in a sandbox whose own /tmp "
                "hides their message sockets. Run `meridian live` through the `meridian` MCP "
                "tool, or from a terminal."
            )
        return "\n".join(lines)


def _agent(entry: SpawnListEntry) -> str:
    if entry.agent and entry.model:
        return f"{entry.agent} ({entry.model})"
    return entry.agent or entry.model or "-"


def _age(since: str) -> str:
    start = datetime.fromisoformat(since.replace("Z", "+00:00"))
    seconds = max(0, int((datetime.now(UTC) - start).total_seconds()))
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


def _state(entry: SpawnListEntry) -> str:
    primary = entry.primary
    assert primary is not None
    if not primary.reachable:
        state = "no route"
    elif entry.idle is not None:
        state = f"idle {_age(entry.idle.since)}"
        if entry.idle.warm_until is not None:
            warm = datetime.fromisoformat(entry.idle.warm_until.replace("Z", "+00:00"))
            state += " (warm)" if datetime.now(UTC) < warm else " (COLD)"
    else:
        # A primary whose harness reports no turn edges shows as running.
        state = _ACTIVITY.get(entry.activity or "", entry.activity or "running")
    return f"{state} (you)" if primary.is_caller else state


def _row(entry: SpawnListEntry) -> list[str]:
    primary = entry.primary
    assert primary is not None
    term = primary.mux_terminal
    return [
        primary.chat_id or entry.spawn_id,
        entry.located.project_name if entry.located else "-",
        _agent(entry),
        entry.work_id or "-",
        _state(entry),
        f"{primary.active_children} active" if primary.active_children else "-",
        (term.label if term is not None else "") or "-",
    ]


def _details(rows: list[SpawnListEntry], launches: Mapping[str, PrimaryLaunch]) -> list[str]:
    """One block per primary, each value whole on its line so it copies cleanly."""

    blocks: list[str] = []
    for entry in rows:
        primary = entry.primary
        assert primary is not None
        term = primary.mux_terminal
        attach = attach_command(term, os.environ) if term is not None else None
        launch = launches.get(entry.spawn_id)
        blocks.append(
            "\n".join(
                [
                    primary.chat_id or entry.spawn_id,
                    f"  spawn:   {entry.spawn_id}",
                    f"  harness: {(launch.harness if launch else '') or '-'}",
                    f"  cwd:     {(launch.cwd if launch else '') or '-'}",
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
        launches=_launches(listing.spawns) if payload.details else {},
    )


def _launches(entries: Sequence[SpawnListEntry]) -> dict[str, PrimaryLaunch]:
    """Each listed primary's harness and launch directory, read from its own project."""

    launches: dict[str, PrimaryLaunch] = {}
    for entry in entries:
        project_root = entry.located.project_root if entry.located else None
        roots = resolve_roots_for_read(project_root) if project_root else None
        row = read_derived(roots.runtime_root, entry.spawn_id) if roots else None
        if roots is None or row is None:
            continue
        metadata = read_primary_surface_metadata(LaunchPaths.for_row(roots.runtime_root, row))
        launches[entry.spawn_id] = PrimaryLaunch(
            harness=row.harness or "",
            cwd=metadata.launch_cwd or row.execution_cwd or row.task_cwd or "",
        )
    return launches


__all__ = ["LiveInput", "LiveOutput", "live_sync"]
