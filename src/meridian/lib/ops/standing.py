"""`meridian standing`: the standing orders that apply to the caller, then its work item.

Standing files are hand-written and read, never written, by Meridian. Two roots share one
layout (`project.md`, `agents/<agent>.md`): the shared root is the context named
`standing`, the local root this project's context home on this machine. The user doc is
`docs/work.md`, "Standing orders".
"""

from __future__ import annotations

from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.formatting import kv_block
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader, machine_label
from meridian.lib.ops.work_dashboard import NO_WORK_ITEM_TEXT, WorkShowOutput, work_show_for
from meridian.lib.state.spawn.model import SpawnRecord

STANDING_CONTEXT = "standing"


class StandingFile(BaseModel):
    model_config = ConfigDict(frozen=True)

    scope: Literal["project", "agent"]
    store: Literal["shared", "local"]
    path: str
    text: str


class StandingOutput(BaseModel):
    model_config = ConfigDict(frozen=True)

    project: str
    project_id: str | None
    agent: str | None
    # Whether the caller's launch lets it start spawns; None with no caller or no answer.
    may_spawn: bool | None = None
    standing: tuple[StandingFile, ...] = ()
    warnings: tuple[str, ...] = ()
    work: WorkShowOutput | None = None

    def to_cli_output(
        self,
        *,
        format: str,
        explicit_format: str | None,
        agent_mode: bool,
    ) -> object:
        _ = explicit_format
        _ = agent_mode
        if format != "json":
            return self
        work = self.work
        return {
            "project": self.project,
            "project_id": self.project_id,
            "agent": self.agent,
            "may_spawn": self.may_spawn,
            "standing": [file.model_dump() for file in self.standing],
            "warnings": list(self.warnings),
            "work": None
            if work is None
            else {
                "name": work.name,
                "status": work.status,
                "goal": work.goal,
                "description": work.description,
                "created_at": work.created_at,
                "work_dir": work.work_dir,
                "task_dir": work.task_dir,
                "spawn_counts": work.spawn_counts,
            },
        }

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        work_name = self.work.name if self.work is not None else "none"
        blocks = [f"Standing: {self.project} · agent {self.agent or 'none'} · work {work_name}"]
        for file in self.standing:
            who = "project" if file.scope == "project" else self.agent
            where = "shared" if file.store == "shared" else machine_label()
            blocks.append(f"--- {who} ({where}): {file.path} ---\n{file.text.rstrip()}")
        blocks.append(NO_WORK_ITEM_TEXT if self.work is None else _work_block(self.work))
        if self.may_spawn:
            command = command_for_reader("meridian spawn subagents")
            blocks.append(
                f"Agents to delegate to, with their models and when to use each: {command}"
            )
        return "\n\n".join(blocks)


def _work_block(work: WorkShowOutput) -> str:
    rows = work.key_values()
    if work.spawn_counts:
        active = sum(
            count for status, count in work.spawn_counts.items() if is_active_spawn_status(status)
        )
        finished = sum(work.spawn_counts.values()) - active
        rows.append(
            ("Spawns", f"{active} active, {finished} finished: {work.spawn_list_command()}")
        )
    return kv_block(rows)


def _is_one_component(name: str) -> bool:
    return name not in ("", ".", "..") and Path(name).name == name


def _read_standing(
    roots: list[tuple[Literal["shared", "local"], Path]],
    agent: str | None,
) -> tuple[tuple[StandingFile, ...], tuple[str, ...]]:
    files: list[StandingFile] = []
    warnings: list[str] = []
    candidates: list[tuple[Literal["project", "agent"], Literal["shared", "local"], Path]] = []
    for store, root in roots:
        candidates.append(("project", store, root / "project.md"))
        if agent is not None and _is_one_component(agent):
            candidates.append(("agent", store, root / "agents" / f"{agent}.md"))
    for scope, store, path in candidates:
        try:
            text = path.read_bytes().decode("utf-8", errors="replace")
        except FileNotFoundError:
            continue
        except OSError as exc:
            warnings.append(f"standing file {path} skipped: {exc.strerror or exc}")
            continue
        if text.strip():
            files.append(StandingFile(scope=scope, store=store, path=path.as_posix(), text=text))
    return tuple(files), tuple(warnings)


def _caller(project_root: Path, runtime_root: Path) -> tuple[str | None, bool | None]:
    """The caller's agent profile name and whether its launch may spawn."""

    from meridian.lib.state import spawn_store
    from meridian.lib.state.caller import caller_in
    from meridian.lib.state.spawn.repository import SpawnStateQuarantined

    spawn_id = caller_in(runtime_root)
    if spawn_id is None:
        return None, None
    try:
        row = spawn_store.get_spawn(runtime_root, spawn_id)
    except SpawnStateQuarantined:
        row = None
    agent = ((row.agent or "").strip() or None) if row is not None else None
    return agent, _may_spawn(project_root, row)


def _may_spawn(project_root: Path, row: SpawnRecord | None) -> bool | None:
    from meridian.lib.core.caller_boundary import launcher_boundary

    # The launch recorded its own answer (`SpawnAccess.may_spawn`) in the caller boundary;
    # only a launch by an older build, which left it out, needs the profile read again.
    boundary = launcher_boundary()
    if boundary is not None and boundary.has_spawn_capability is not None:
        return boundary.has_spawn_capability
    if row is None:
        return None
    from meridian.lib.catalog.agent import parse_agent_profile
    from meridian.lib.launch.policies import resolve_spawn_access
    from meridian.lib.ops.mars import mars_resolve_agent

    profile = None
    if row.agent:
        try:
            profile = parse_agent_profile(mars_resolve_agent(project_root, row.agent))
        except (OSError, ValueError):
            return None
    return resolve_spawn_access(profile, kind=row.kind).may_spawn


def standing_sync() -> StandingOutput:
    from meridian.lib.config.context_config import ContextConfig
    from meridian.lib.context.resolver import resolve_context_paths
    from meridian.lib.ops.runtime import ResolvedRoots, resolve_runtime_authority_for_read
    from meridian.lib.ops.work_attachment import resolve_active_work_id
    from meridian.lib.state.paths import load_context_config
    from meridian.lib.state.project_identity import (
        ProjectNames,
        resolve_project_identity,
        state_id,
    )
    from meridian.lib.state.user_paths import get_context_home

    authority = resolve_runtime_authority_for_read()
    project_root = authority.project_root
    runtime_root = authority.runtime_root

    identity = resolve_project_identity(project_root)
    context_config = load_context_config(project_root) or ContextConfig()
    contexts = resolve_context_paths(project_root, context_config, identity=identity)
    roots: list[tuple[Literal["shared", "local"], Path]] = []
    shared = contexts.extra.get(STANDING_CONTEXT)
    local_id = state_id(identity)
    local = get_context_home(local_id) / "standing" if local_id is not None else None
    if shared is not None and not (local is not None and shared[0].resolve() == local.resolve()):
        roots.append(("shared", shared[0]))
    if local is not None:
        roots.append(("local", local))

    agent, may_spawn = (
        _caller(project_root, runtime_root) if runtime_root is not None else (None, None)
    )
    standing, warnings = _read_standing(roots, agent)

    work: WorkShowOutput | None = None
    if runtime_root is not None:
        work_id = resolve_active_work_id(project_root, runtime_root)
        if work_id is not None:
            work = work_show_for(
                ResolvedRoots(
                    project_root=project_root,
                    project_state_dir=authority.project_state_dir,
                    runtime_root=runtime_root,
                    execution_cwd=authority.execution_cwd,
                ),
                work_id,
                include_sessions=False,
            )
            if work.warning:
                warnings = (*warnings, work.warning)

    return StandingOutput(
        project=ProjectNames().of(authority.project_id, project_root),
        project_id=authority.project_id,
        agent=agent,
        may_spawn=may_spawn,
        standing=standing,
        warnings=warnings,
        work=work,
    )


__all__ = ["StandingFile", "StandingOutput", "standing_sync"]
