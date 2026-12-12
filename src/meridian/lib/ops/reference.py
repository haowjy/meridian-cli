from __future__ import annotations

from dataclasses import dataclass, replace
from pathlib import Path
from typing import Literal
from uuid import UUID

from meridian.lib.core.context_ref import ContextRef, SpawnContextRef
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.harness.plugin_hosted import native_store
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.harness.session_detection import infer_harness_from_untracked_session_ref
from meridian.lib.launch.inherit import FromSource, source_launch_settings
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.locate import Located, SpawnHit, Untracked, chat_spawn, locate
from meridian.lib.ops.reference_recovery import (
    RecoveryResult,
    recover_harness_session_id,
)
from meridian.lib.ops.runtime import resolve_runtime_root_for_read
from meridian.lib.state import session_identity, session_store, spawn_store
from meridian.lib.state.caller import same_runtime_root
from meridian.lib.state.native_identity import NativeSessionUnavailable
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.project_identity import matches_committed_project_id
from meridian.lib.state.spawn.model import SpawnRecord


@dataclass(frozen=True)
class ResolvedSessionReference:
    """Result of resolving a user-provided session/spawn reference."""

    harness_session_id: str | None
    harness: str | None
    source_chat_id: str | None
    source_model: str | None
    source_agent: str | None
    source_work_id: str | None
    tracked: bool
    source_goal: str | None = None
    source_history_id: UUID | None = None
    source_spawn_id: str | None = None
    source_control_root: str | None = None
    source_execution_cwd: str | None = None
    source_native_store: str | None = None
    source_launch_policy_snapshot: LaunchPolicySnapshot | None = None
    source_same_project: bool = True
    warning: str | None = None
    recovery: RecoveryResult | None = None

    @property
    def missing_harness_session_id(self) -> bool:
        """True when a tracked reference lacks a complete recorded native key."""

        return self.tracked and self.authoritative_harness_session_id is None

    @property
    def effective_harness_session_id(self) -> str | None:
        """Return the harness session id, preferring recorded over recovered."""

        return self.harness_session_id or (
            self.recovery.harness_session_id if self.recovery is not None else None
        )

    @property
    def authoritative_harness_session_id(self) -> str | None:
        """A tracked ID is usable only as part of its complete recorded native key."""
        if self.tracked and not (
            _normalize_optional(self.harness)
            and _normalize_optional(self.source_native_store)
            and _normalize_optional(self.harness_session_id)
        ):
            return None
        return self.harness_session_id if self.tracked else self.effective_harness_session_id


def _normalize_optional(value: str | None) -> str | None:
    if value is None:
        return None
    normalized = value.strip()
    return normalized or None


def _resolve_untracked_reference(
    project_root: Path,
    ref: str,
    harness_hint: str | None = None,
) -> ResolvedSessionReference:
    registry = get_default_harness_registry()
    inferred_harness = harness_hint or infer_harness_from_untracked_session_ref(
        project_root,
        ref,
        registry=registry,
    )
    return ResolvedSessionReference(
        harness_session_id=ref,
        harness=str(inferred_harness) if inferred_harness is not None else None,
        source_chat_id=None,
        source_model=None,
        source_agent=None,
        source_work_id=None,
        tracked=False,
        warning=(
            f"Session '{ref}' is not tracked yet; resuming with the provided harness session id."
        ),
    )


def _build_tracked_reference(
    *,
    harness_session_id: str | None,
    stored_harness: str | None,
    source_chat_id: str | None,
    source_model: str | None,
    source_agent: str | None,
    source_work_id: str | None,
    source_history_id: UUID | None = None,
    source_spawn_id: str | None = None,
    source_control_root: str | None = None,
    source_execution_cwd: str | None = None,
    source_native_store: str | None = None,
    source_launch_policy_snapshot: LaunchPolicySnapshot | None = None,
    source_goal: str | None = None,
    source_same_project: bool = True,
) -> ResolvedSessionReference:
    return ResolvedSessionReference(
        harness_session_id=harness_session_id,
        harness=stored_harness,
        source_chat_id=source_chat_id,
        source_model=source_model,
        source_agent=source_agent,
        source_work_id=source_work_id,
        source_history_id=source_history_id,
        source_spawn_id=source_spawn_id,
        source_control_root=source_control_root,
        source_execution_cwd=source_execution_cwd,
        # A plugin-hosted harness records no store: its own layout names it.
        source_native_store=source_native_store
        or (native_store(stored_harness) if stored_harness else None),
        source_launch_policy_snapshot=source_launch_policy_snapshot,
        source_goal=source_goal,
        source_same_project=source_same_project,
        tracked=True,
    )


def _resolve_spawn_reference(
    runtime_root: Path,
    row: SpawnRecord,
    project_root: Path,
    *,
    allow_sessionless: bool = False,
    strict_policy: bool = True,
    same_project: bool = True,
) -> ResolvedSessionReference:
    ref = row.id

    # One selection, one resolution path: the continue target's session record
    # owns settings/work whether a hook, a verified exit or the entry chose it.
    target_chat_id = row.continue_chat_id
    target = session_store.chat_record(runtime_root, target_chat_id) if (target_chat_id) else None
    if target is not None:
        selected = _reference_from_session(
            runtime_root,
            target,
            project_root,
            target.harness_session_id,
            spawn_id=target.spawn_id,
            strict_policy=strict_policy,
            same_project=same_project,
        )
        return replace(selected, source_spawn_id=row.id, source_goal=row.goal)
    if not allow_sessionless and target_chat_id is None and (row.has_no_session_of_its_own):
        raise ValueError(
            f"{ref} never started a session; nothing to continue, use --fork or a new spawn"
        )
    if not allow_sessionless and target_chat_id != row.chat_id:
        # A missing selected chat never falls back to an older conversation.
        raise NativeSessionUnavailable(ref, "unbound")

    # Legacy rows (or sessionless spawns under `--from`) resolve from the row.
    harness_session_id = _normalize_optional(row.harness_session_id)
    source_execution_cwd = _normalize_optional(getattr(row, "task_cwd", None)) or row.execution_cwd
    source_control_root = (
        _normalize_optional(getattr(row, "control_root", None)) or project_root.as_posix()
    )
    if source_execution_cwd is None and row.harness == "claude" and row.kind == "child":
        # Legacy Claude child spawns executed from the spawn log directory.
        source_execution_cwd = LaunchPaths.for_row(runtime_root, row).dir.as_posix()
    elif source_execution_cwd is None:
        source_execution_cwd = project_root.as_posix()
    bound_session = session_identity.get_session_record_for_spawn(runtime_root, row.id)
    return _build_tracked_reference(
        harness_session_id=harness_session_id,
        stored_harness=_normalize_optional(row.harness),
        source_chat_id=_normalize_optional(row.entry_chat_id),
        source_model=_normalize_optional(row.model),
        source_agent=_normalize_optional(row.agent),
        source_work_id=_normalize_optional(row.work_id),
        source_history_id=row.history_id,
        source_spawn_id=row.id,
        source_control_root=source_control_root,
        source_execution_cwd=source_execution_cwd,
        source_native_store=bound_session.native_store if bound_session else None,
        source_launch_policy_snapshot=spawn_store.get_spawn_launch_policy_snapshot(
            runtime_root, row, strict=strict_policy
        ),
        source_goal=row.goal,
        source_same_project=same_project,
    )


def _reference_from_session(
    runtime_root: Path,
    session: session_store.SessionRecord,
    project_root: Path,
    harness_session_id: str | None,
    *,
    spawn_id: str | None,
    strict_policy: bool = True,
    same_project: bool = True,
) -> ResolvedSessionReference:
    linked = spawn_store.get_spawn(runtime_root, spawn_id) if spawn_id is not None else None
    source_history_id = session.history_id
    if (
        source_history_id is None
        and linked is not None
        and linked.chat_id == session.chat_id
        and (linked.session_instance_id in {None, session.session_instance_id})
    ):
        source_history_id = linked.history_id
    stored_harness = _normalize_optional(session.harness)
    return _build_tracked_reference(
        harness_session_id=harness_session_id,
        stored_harness=stored_harness,
        source_chat_id=session.chat_id,
        source_history_id=source_history_id,
        source_spawn_id=_normalize_optional(spawn_id),
        source_model=_normalize_optional(session.model),
        source_agent=_normalize_optional(session.agent),
        source_work_id=_normalize_optional(session.active_work_id),
        source_control_root=(
            _normalize_optional(getattr(session, "control_root", None)) or project_root.as_posix()
        ),
        source_execution_cwd=(
            _normalize_optional(getattr(session, "task_cwd", None))
            or session.execution_cwd
            or project_root.as_posix()
        ),
        source_native_store=session.native_store,
        source_launch_policy_snapshot=session_store.get_session_launch_policy_snapshot(
            runtime_root,
            session,
            strict=strict_policy,
        ),
        source_goal=linked.goal if linked is not None else None,
        source_same_project=same_project,
    )


def reference_from_located(
    located: Located,
    project_root: Path,
    *,
    ref: str = "",
    runtime_root: Path | None = None,
    harness_hint: str | None = None,
    launching: Literal["fork", "continue", "from"] | None = None,
) -> ResolvedSessionReference:
    """Build a ``ResolvedSessionReference`` from an already-located session or spawn."""

    root = located.runtime_root
    own = runtime_root or resolve_runtime_root_for_read(project_root)
    same_project = own is not None and same_runtime_root(root, own)
    if launching in ("fork", "continue") and not same_project:
        raise ValueError(_other_project_message(ref, launching, located.project_root))
    allow_sessionless = launching == "from"
    strict_policy = launching != "from"
    # Where the source's own project lives, for the paths its rows don't record.
    source_project = located.project_root or project_root
    if isinstance(located, SpawnHit):
        result = _resolve_spawn_reference(
            root,
            located.spawn,
            source_project,
            allow_sessionless=allow_sessionless,
            strict_policy=strict_policy,
            same_project=same_project,
        )
        if (
            not allow_sessionless
            and result.missing_harness_session_id
            and _normalize_optional(result.harness_session_id) is None
        ):
            recovery = recover_harness_session_id(root, located.spawn)
            if recovery is not None:
                return replace(result, recovery=recovery)
        return result
    chat = located.chat
    if located.ref.kind == "native" and harness_hint is None:
        inferred = infer_harness_from_untracked_session_ref(project_root, located.ref.value)
        if inferred is not None and chat.harness and str(inferred) != chat.harness:
            raise ValueError(
                "Native session reference is ambiguous across harnesses; specify --harness."
            )
    owner = chat_spawn(located)
    return _reference_from_session(
        root,
        chat,
        source_project,
        _normalize_optional(chat.harness_session_id),
        spawn_id=str(owner) if owner is not None else None,
        strict_policy=strict_policy,
        same_project=same_project,
    )


def resolve_session_reference(
    project_root: Path,
    ref: str,
    *,
    runtime_root: Path | None = None,
    harness_hint: str | None = None,
    launching: Literal["fork", "continue", "from"] | None = None,
) -> ResolvedSessionReference:
    """Resolve a reference to the session to resume, with its source metadata.

    A spawn ref (or selector) resumes that spawn's continue chat; a chat ref or native
    ID resumes that chat. A native ID with no record resumes untracked.

    ``launching`` names a command: ``fork`` and ``continue`` create or reopen state in the
    invoking project and so refuse a source from another project; ``from`` allows cross-project
    and sessionless sources and records ``source_same_project``.
    """

    harness_hint = _normalize_optional(harness_hint)
    located = locate(project_root, ref, runtime_root=runtime_root, harness=harness_hint)
    if isinstance(located, Untracked):
        return _resolve_untracked_reference(project_root, located.native_id, harness_hint)
    return reference_from_located(
        located,
        project_root,
        ref=ref,
        runtime_root=runtime_root,
        harness_hint=harness_hint,
        launching=launching,
    )


def resolve_from_source(
    project_root: Path,
    ref: str,
    context_ref: ContextRef,
    *,
    runtime_root: Path | None = None,
) -> FromSource | None:
    """Resolve a local or remote ``--from`` source into the shared ``FromSource`` projection.

    Returns ``None`` for a remote source whose machine sent no ``launch_settings`` (an older
    Meridian build, or a reply that could not extract settings).
    """

    if context_ref.machine is None:
        resolved = resolve_session_reference(
            project_root,
            ref,
            runtime_root=runtime_root,
            launching="from",
        )
        return FromSource(
            settings=source_launch_settings(resolved),
            same_project=resolved.source_same_project,
            source_chat_id=resolved.source_chat_id,
            source_spawn_id=resolved.source_spawn_id,
            execution_cwd=resolved.source_execution_cwd,
            harness=resolved.harness,
        )
    if context_ref.launch_settings is None:
        return None
    same_project = matches_committed_project_id(project_root, context_ref.project_id)
    spawn_id = (
        context_ref.spawn_id
        if isinstance(context_ref, SpawnContextRef)
        else context_ref.primary_spawn_id
    )
    return FromSource(
        settings=context_ref.launch_settings,
        same_project=same_project,
        source_chat_id=context_ref.chat_id,
        source_spawn_id=spawn_id,
        execution_cwd=None,
        harness=_normalize_optional(context_ref.harness),
    )


def _other_project_message(
    ref: str, launching: Literal["fork", "continue"], project_root: Path | None
) -> str:
    where = f"the project at {project_root}" if project_root is not None else "another project"
    if launching == "fork":
        return (
            f"{ref} is in {where}. A fork copies the harness's own session, and harnesses "
            "keep sessions per directory, so run the fork there"
            + (
                ": " + command_for_reader(f"meridian ... --fork {ref}", project=project_root)
                if project_root
                else "."
            )
        )
    return f"{ref} is in {where}; a session is continued in its own project" + (
        f" (-C {project_root})." if project_root else "."
    )


__all__ = [
    "ResolvedSessionReference",
    "reference_from_located",
    "resolve_from_source",
    "resolve_session_reference",
]
