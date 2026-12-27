"""`meridian live`: the running primary sessions of this project, or of every project here."""

from __future__ import annotations

import os
from datetime import UTC, datetime

from pydantic import BaseModel, ConfigDict, model_serializer

from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, ALL_SPAWN_STATUSES
from meridian.lib.core.formatting import tabular
from meridian.lib.core.refs import project_is_named
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader, is_machine_call, machine_label
from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
from meridian.lib.ops.spawn.display import PrimaryStatus, agent_label, primary_status
from meridian.lib.ops.spawn.models import SpawnListEntry, SpawnListInput, SpawnListOutput
from meridian.lib.ops.spawn.read import spawn_list_sync
from meridian.lib.platform.mux import attach_command
from meridian.lib.state.project_identity import ProjectNames


class LiveInput(BaseModel):
    model_config = ConfigDict(frozen=True)

    details: bool = False
    all_projects: bool = False


class LiveOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    listing: SpawnListOutput
    project_name: str | None = None
    """The one project listed; ``None`` for every project on the machine."""
    details: bool = False

    @model_serializer(mode="plain")
    def _serialize(self) -> object:
        # The same rows as `spawn list --primary --view active --json`.
        return self.listing.model_dump()

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        scope = machine_label()
        every_project: list[str] = []
        if self.project_name is not None:
            scope = f"{self.project_name} on {scope}"
            every_project = [f"Every project: {command_for_reader('meridian live --global')}"]
        rows = [entry for entry in self.listing.spawns if entry.primary is not None]
        if not rows:
            return "\n".join([f"No live primary sessions in {scope}.", *every_project])
        now = datetime.now(UTC)
        statuses = [(entry, primary_status(entry, now)) for entry in rows]
        reachable = sum(1 for _, status in statuses if status.reachable)
        counts = [f"{reachable} reachable"]
        if len(rows) > reachable:
            counts.append(f"{len(rows) - reachable} no route")
        title = f"LIVE PRIMARIES ({scope} · {', '.join(counts)})"
        table = [["CHAT", "PROJECT", "AGENT", "WORK", "STATE", "CHILDREN", "TERM"]]
        table.extend(_row(entry, status) for entry, status in statuses)
        # Narrow terminals lose TERM, CHILDREN, then AGENT; AGENT and WORK clip.
        lines = [title, "", tabular(table, free_text=(2, 3), drop=(6, 5, 2), header=True)]
        if self.details:
            lines.extend(["", *_details(rows)])
        lines.extend(
            [
                "",
                'Message: meridian message <chat_id> "..."  (add --wake if it is held)',
            ]
        )
        if not self.details:
            lines.append("More: --details (spawn, agent, harness, cwd, attach)")
        lines.extend(every_project)
        if reachable == 0:
            # A sandbox that blocks the control socket directory hides every socket, and a
            # sandbox Meridian did not record (or one recorded as unconstrained) can't be detected.
            lines.append(
                "No route to any of them: most likely this runs in a sandbox that blocks "
                "access to their message sockets. Run `meridian live` through the `meridian` "
                "MCP tool, or from a terminal."
            )
        return "\n".join(lines)


def _row(entry: SpawnListEntry, status: PrimaryStatus) -> list[str]:
    primary = entry.primary
    assert primary is not None
    term = primary.mux_terminal
    return [
        entry.chat_id or entry.spawn_id,
        entry.located.project_name if entry.located else "-",
        agent_label(entry),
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
                    entry.chat_id or entry.spawn_id,
                    f"  spawn:   {entry.spawn_id}",
                    f"  agent:   {agent_label(entry)}",
                    f"  harness: {primary.harness or '-'}",
                    f"  cwd:     {primary.cwd or '-'}",
                    f"  attach:  {attach or '-'}",
                ]
            )
        )
    return blocks


def _current_project() -> str | None:
    """The display name of the project this command runs in; ``None`` outside one.

    Any folder can become a project, so a folder is one once it is named (``-C``,
    ``--project``), has a project file, or holds Meridian state. A command another machine
    sent starts in that machine's home, which is no project its caller named.
    """

    named = project_is_named()
    if is_machine_call() and not named:
        return None
    authority = resolve_runtime_authority_for_read()
    if not named and authority.identity_tier == "adhoc" and authority.runtime_root is None:
        return None
    return ProjectNames().of(authority.project_id, authority.project_root)


def live_sync(payload: LiveInput) -> LiveOutput:
    project_name = None if payload.all_projects else _current_project()
    listing = spawn_list_sync(
        SpawnListInput(
            statuses=tuple(s for s in ALL_SPAWN_STATUSES if s in ACTIVE_SPAWN_STATUSES),
            primary=True,
            limit=None,
            all_projects=project_name is None,
        )
    )
    return LiveOutput(listing=listing, project_name=project_name, details=payload.details)


__all__ = ["LiveInput", "LiveOutput", "live_sync"]
