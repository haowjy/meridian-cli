"""`meridian standing [REF]`: the standing orders that apply to a session, then its work item.

With no reference the session is the caller. A reference names another session through
``locate_run``; it answers what that session would see now, read from its own project and
chat, never from the caller's environment.

Standing files are hand-written and read, never written, by Meridian. Two roots share one
layout (`project.md`, `agents/<agent>.md`): the shared root is the context named
`standing`, the local root this project's context home on this machine. The user doc is
`docs/work.md`, "Standing orders".
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.formatting import kv_block
from meridian.lib.core.types import SpawnId
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader, machine_label
from meridian.lib.ops.work_dashboard import NO_WORK_ITEM_TEXT, WorkShowOutput, work_show_for

if TYPE_CHECKING:
    from meridian.lib.ops.runtime import RuntimeAuthoritySnapshot

STANDING_CONTEXT = "standing"
# For a named session the start advice would attach the reader's chat, not that session's.
_NO_WORK_ITEM_NAMED_TEXT = "No work item attached"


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
    # Whether the caller's launch lets it start spawns; None with no caller or no answer,
    # and for any session but the caller.
    may_spawn: bool | None = None
    standing: tuple[StandingFile, ...] = ()
    warnings: tuple[str, ...] = ()
    work: WorkShowOutput | None = None
    spawn_id: str | None = None
    # The chat the work item was read from.
    chat_id: str | None = None
    # A reference named the session; only the text says so.
    named: bool = False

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
            "spawn_id": self.spawn_id,
            "chat_id": self.chat_id,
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
        whose = ""
        if self.named:
            whose = f" for {self.spawn_id}" + (f" ({self.chat_id})" if self.chat_id else "")
        blocks = [
            f"Standing{whose}: {self.project} · agent {self.agent or 'none'} · work {work_name}"
        ]
        for file in self.standing:
            who = "project" if file.scope == "project" else self.agent
            where = "shared" if file.store == "shared" else machine_label()
            blocks.append(f"--- {who} ({where}): {file.path} ---\n{file.text.rstrip()}")
        if self.work is not None:
            blocks.append(_work_block(self.work))
        else:
            blocks.append(_NO_WORK_ITEM_NAMED_TEXT if self.named else NO_WORK_ITEM_TEXT)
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
            raw = path.read_bytes()
        except FileNotFoundError:
            continue
        except OSError as exc:
            warnings.append(f"standing file {path} skipped: {exc.strerror or exc}")
            continue
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            text = raw.decode("utf-8", errors="replace")
            warnings.append(f"standing file {path} has bytes that are not UTF-8; shown replaced")
        if text.strip():
            files.append(StandingFile(scope=scope, store=store, path=path.as_posix(), text=text))
    return tuple(files), tuple(warnings)


@dataclass(frozen=True)
class _Subject:
    """The session `standing` answers for, and where it lives."""

    authority: RuntimeAuthoritySnapshot  # of the session's project
    runtime_root: Path | None  # where its rows are
    spawn_id: SpawnId | None
    chat_id: str | None  # the chat a reference named, before the row is read
    named: bool


def _caller_subject() -> _Subject:
    from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
    from meridian.lib.state.caller import caller_in

    authority = resolve_runtime_authority_for_read()
    runtime_root = authority.runtime_root
    spawn_id = caller_in(runtime_root) if runtime_root is not None else None
    return _Subject(authority, runtime_root, spawn_id, None, named=False)


def _named_subject(ref: str) -> _Subject:
    from meridian.lib.ops.locate import locate_run, require_project_dir
    from meridian.lib.ops.runtime import resolve_runtime_authority_for_read
    from meridian.lib.state.caller import same_runtime_root

    here = resolve_runtime_authority_for_read()
    target = locate_run(here.project_root, ref, runtime_root=here.runtime_root)
    if here.runtime_root is not None and same_runtime_root(target.runtime_root, here.runtime_root):
        authority = here
    else:
        other = require_project_dir(target.project_root, ref)
        authority = resolve_runtime_authority_for_read(other, execution_cwd=other)
    # The located root, never the other authority's: a `_MERIDIAN_RUNTIME_DIR` override in
    # this environment belongs to the caller's project.
    return _Subject(authority, target.runtime_root, target.spawn_id, target.chat_id, named=True)


def _standing_roots(
    authority: RuntimeAuthoritySnapshot,
) -> list[tuple[Literal["shared", "local"], Path]]:
    from meridian.lib.config.context_config import ContextConfig
    from meridian.lib.context.resolver import resolve_context_paths
    from meridian.lib.state.paths import load_context_config
    from meridian.lib.state.project_identity import resolve_project_identity, state_id
    from meridian.lib.state.user_paths import get_context_home

    project_root = authority.project_root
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
    return roots


def standing_sync(ref: str | None = None) -> StandingOutput:
    from meridian.lib.context.resolved import ResolvedContext
    from meridian.lib.core.caller_boundary import launcher_boundary
    from meridian.lib.ops.runtime import ResolvedRoots
    from meridian.lib.state import spawn_store
    from meridian.lib.state.caller import caller_in
    from meridian.lib.state.project_identity import ProjectNames
    from meridian.lib.state.spawn.repository import SpawnStateQuarantined

    subject = _caller_subject() if ref is None else _named_subject(ref)
    authority = subject.authority
    project_root = authority.project_root
    runtime_root = subject.runtime_root
    spawn_id = subject.spawn_id
    chat_id = subject.chat_id

    row = None
    if runtime_root is not None and spawn_id is not None:
        try:
            row = spawn_store.get_spawn(runtime_root, spawn_id)
        except SpawnStateQuarantined:
            # The caller still gets its orders with no agent; a named session's damaged
            # or newer-build row is the answer to the question asked.
            if subject.named:
                raise
            row = None
    agent = ((row.agent or "").strip() or None) if row is not None else None
    if subject.named and chat_id is None and row is not None:
        chat_id = (row.continue_chat_id or "").strip() or None

    may_spawn: bool | None = None
    if spawn_id is not None and spawn_id == caller_in(runtime_root):
        # The launch records its answer (`SpawnAccess.may_spawn`); a launch by an older
        # build left it out, and then there is no answer.
        boundary = launcher_boundary()
        may_spawn = boundary.has_spawn_capability if boundary is not None else None

    standing, warnings = _read_standing(_standing_roots(authority), agent)

    # The caller reads its own chat and environment, as every work command does. A named
    # session reads only the chat it names: the empty environment keeps the caller's spawn
    # out, and an explicit chat ignores the caller's MERIDIAN_ACTIVE_WORK_*.
    work_id: str | None = None
    if runtime_root is not None and (not subject.named or chat_id is not None):
        resolved = ResolvedContext.from_environment(
            explicit_chat_id=chat_id,
            explicit_project_root=project_root,
            explicit_runtime_root=runtime_root,
            environ={} if subject.named else None,
        )
        chat_id = resolved.chat_id.strip() or None
        work_id = (resolved.work_id or "").strip() or None

    work: WorkShowOutput | None = None
    if runtime_root is not None and work_id is not None:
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
        spawn_id=spawn_id,
        chat_id=chat_id,
        named=subject.named,
    )


__all__ = ["StandingFile", "StandingOutput", "standing_sync"]
