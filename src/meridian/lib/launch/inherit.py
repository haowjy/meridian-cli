"""Unified launch-setting inheritance for ``--fork``, ``--fork-fresh``, and ``--from``."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.core.context_ref import ContextRef, SourceLaunchSettings
from meridian.lib.core.overrides import KNOWN_APPROVAL_VALUES, KNOWN_EFFORT_VALUES
from meridian.lib.core.permission_policy import KNOWN_SANDBOX_VALUES
from meridian.lib.core.types import HarnessId
from meridian.lib.launch.fork import resolve_fork_fresh
from meridian.lib.launch.request import InheritedOverrides, InheritPath, SessionRequest, present
from meridian.lib.state.native_identity import NativeSessionUnavailable
from meridian.lib.state.project_identity import matches_committed_project_id

if TYPE_CHECKING:
    from meridian.lib.ops.reference import ResolvedSessionReference

# Provenance levels that represent an explicit request (not a profile or config default).
_EXPLICIT_PROVENANCE: frozenset[str] = frozenset({"cli", "env", "inherited"})

# Values an older or newer build may have recorded that this one can't pass on.
_KNOWN_VALUES: dict[str, frozenset[str]] = {
    "harness": frozenset(harness.value for harness in HarnessId),
    "effort": KNOWN_EFFORT_VALUES,
    "approval": KNOWN_APPROVAL_VALUES,
    "sandbox": KNOWN_SANDBOX_VALUES,
}


class GoneHarnessDirectoryError(ValueError):
    """The harness's own record of a session's directory no longer exists."""

    def __init__(
        self,
        message: str,
        *,
        chat_id: str,
        project_root: Path,
        refused: bool,
    ) -> None:
        super().__init__(message)
        self.chat_id = chat_id
        self.project_root = project_root
        self.refused = refused


class GoneTaskDirError(ValueError):
    """A forked session's recorded checkout no longer exists."""


@dataclass(frozen=True)
class InheritSource:
    """One projection of a source session for ``--from``, ``--fork-fresh``, or ``--fork``.

    ``settings`` holds the provenance-filtered choices (plus any-model/agent on ``--fork``);
    the remaining fields are the fork-only pins (``fork_harness``, ``skills``, ``work_id``)
    and the source's ``execution_cwd`` (fork checkout or local ``--from`` task dir).
    """

    path: InheritPath
    source_label: str
    settings: SourceLaunchSettings
    fork_harness: str | None = None
    skills: tuple[str, ...] = ()
    execution_cwd: str | None = None
    work_id: str | None = None


@dataclass(frozen=True)
class InheritedLaunch:
    """Resolved inherited defaults to feed into the normal launch policy resolver."""

    overrides: InheritedOverrides
    fork_harness: str | None = None
    task_dir: str | None = None
    work_id: str | None = None
    warnings: tuple[str, ...] = ()


@dataclass(frozen=True)
class ResolvedForkLaunch:
    """Resolved ``--fork`` / ``--fork-fresh`` launch shared by primary and spawn surfaces."""

    resolved: ResolvedSessionReference
    overrides: InheritedOverrides
    harness: str
    task_dir: str | None
    work_id: str | None
    session: SessionRequest
    warnings: tuple[str, ...] = ()


def source_launch_settings(
    source: ResolvedSessionReference, *, pin_identity: bool = False
) -> SourceLaunchSettings:
    """Project the explicit launch settings *source* carries.

    The one reading of a source's ``field_provenance``: local ``--from``, forks and the
    ``spawn context`` reply another machine reads all go through it, so the wire carries
    values, never provenance. Missing provenance means nothing was chosen explicitly.
    *pin_identity* (``--fork``) carries the source's agent and model whatever chose them.
    """

    snapshot = source.source_launch_policy_snapshot
    provenance = snapshot.field_provenance if snapshot is not None else {}

    def explicit(field: str) -> bool:
        return provenance.get(f"{field}_source") in _EXPLICIT_PROVENANCE

    model = (
        (
            present(snapshot.model_selection_requested_token)
            or present(snapshot.model_selection_selected_token)
        )
        if snapshot is not None
        else None
    ) or present(source.source_model)
    policy = snapshot.execution_policy if snapshot is not None else None
    agent_explicit = explicit("agent")
    return SourceLaunchSettings(
        agent=present(source.source_agent) if pin_identity or agent_explicit else None,
        agent_opt_out=(
            bool(snapshot.agent_opt_out)
            if snapshot is not None and (pin_identity or agent_explicit)
            else False
        ),
        harness=present(source.harness) if explicit("harness") else None,
        model=model if pin_identity or explicit("model") else None,
        effort=present(policy.effort) if policy is not None and explicit("effort") else None,
        approval=present(policy.approval) if policy is not None and explicit("approval") else None,
        sandbox=present(policy.sandbox) if policy is not None and explicit("sandbox") else None,
    )


def inherit_launch(
    source: InheritSource,
    *,
    explicit_harness: str | None = None,
) -> InheritedLaunch:
    """Validate and filter *source* into inherited launch defaults.

    Mars ranks the settings once via ``--inherited-*`` and ``--inherited-rank``;
    ``resolution.py`` and ``cwd.py`` own task-dir and work-item precedence.
    """

    norm_harness = present(explicit_harness)
    source_label = present(source.source_label) or source.source_label
    settings = source.settings
    warnings: list[str] = []

    # Forks pin the source harness (the transcript lives there) in fork_harness, never in
    # overrides.harness; --from carries an explicit harness as a default Mars may skip.
    fork_harness: str | None = None
    if source.fork_harness is not None:
        if norm_harness is not None and norm_harness != source.fork_harness:
            raise ValueError(
                "Cannot fork across harnesses: "
                f"source is '{source.fork_harness}', target is '{norm_harness}'."
            )
        fork_harness = source.fork_harness if norm_harness is None else None

    source_agent = present(settings.agent)
    ranked = {
        "harness": present(settings.harness) if source.path == "from" else None,
        "effort": present(settings.effort),
        "approval": present(settings.approval),
        "sandbox": present(settings.sandbox),
    }
    for name, value in ranked.items():
        if value is not None and value not in _KNOWN_VALUES[name]:
            warnings.append(f"Ignored unknown inherited {name} '{value}' from {source_label}.")
            ranked[name] = None

    overrides = InheritedOverrides(
        path=source.path,
        agent=source_agent,
        agent_opt_out=settings.agent_opt_out and source_agent is None,
        model=present(settings.model),
        skills=source.skills,
        source_label=source_label,
        **ranked,
    )
    return InheritedLaunch(
        overrides=overrides,
        fork_harness=fork_harness,
        task_dir=present(source.execution_cwd),
        work_id=present(source.work_id),
        warnings=tuple(warnings),
    )


def check_harness_directory_gone(
    project_root: Path,
    chat_id: str | None,
    harness_id: str | None,
    ref: str,
    *,
    runtime_root: Path | None = None,
) -> None:
    """Refuse when the harness's own record of *chat_id*'s directory no longer exists."""

    if chat_id is None or harness_id is None:
        return
    from meridian.lib.ops.relocate_gate import needs_relocate, refused_relocation, relocate_hint
    from meridian.lib.state.history_index import indexed_chat_generations
    from meridian.lib.state.paths import resolve_project_runtime_root

    resolved_runtime = runtime_root or resolve_project_runtime_root(project_root)
    generations = indexed_chat_generations(resolved_runtime, chat_id)
    gone = needs_relocate(generations)
    if gone is None:
        return
    hint = relocate_hint(runtime_root=resolved_runtime, chat_id=chat_id, target=project_root)
    raise GoneHarnessDirectoryError(
        f"{ref}: {harness_id} records the directory {gone}, which no longer exists."
        + (f"\n{hint}" if hint else ""),
        chat_id=chat_id,
        project_root=project_root,
        refused=refused_relocation(resolved_runtime, generations, target=project_root) is not None,
    )


def resolve_from_launch(
    project_root: Path,
    ref: str,
    context_ref: ContextRef,
    *,
    runtime_root: Path | None = None,
) -> InheritedLaunch | None:
    """Resolve a ``--from`` source into inherited launch defaults, or ``None`` if cross-project."""

    label = present(ref) or ref
    if context_ref.machine is None:
        from meridian.lib.ops.reference import resolve_session_reference

        resolved = resolve_session_reference(
            project_root, ref, runtime_root=runtime_root, launching="from"
        )
        if not resolved.source_same_project:
            return None
        source = InheritSource(
            path="from",
            source_label=label,
            settings=source_launch_settings(resolved),
            execution_cwd=present(resolved.source_execution_cwd),
        )
        return inherit_launch(source)
    if context_ref.launch_settings is None or not matches_committed_project_id(
        project_root, context_ref.project_id
    ):
        return None
    # A path on the other machine is never a task directory here.
    source = InheritSource(
        path="from",
        source_label=label,
        settings=context_ref.launch_settings,
    )
    return inherit_launch(source)


def resolve_fork_launch(
    project_root: Path,
    source_ref: str,
    *,
    runtime_root: Path | None = None,
    fork_fresh: bool = False,
    agent: str | None = None,
    agent_opt_out: bool = False,
    model: str | None = None,
    skills: tuple[str, ...] = (),
    explicit_harness: str | None = None,
    explicit_task_dir: str | None = None,
    explicit_work_id: str | None = None,
    launch_anyway: bool = False,
) -> ResolvedForkLaunch:
    """Resolve ``--fork`` / ``--fork-fresh`` identically for primary and spawn surfaces."""

    from meridian.lib.ops.reference import resolve_session_reference
    from meridian.lib.ops.relocate_gate import relocate_hint
    from meridian.lib.state.paths import resolve_project_runtime_root

    resolved = resolve_session_reference(
        project_root, source_ref, runtime_root=runtime_root, launching="fork"
    )
    if resolved.missing_harness_session_id:
        raise NativeSessionUnavailable(source_ref, "unbound")

    fork_is_fresh, fork_fresh_note = resolve_fork_fresh(
        fork_fresh=fork_fresh,
        agent=agent,
        agent_opt_out=agent_opt_out,
        model=model,
        skills=skills,
    )
    fork_path: InheritPath = "fork-fresh" if fork_is_fresh else "fork"
    snapshot = resolved.source_launch_policy_snapshot
    fork_skills = tuple(
        skill.strip() for skill in (snapshot.skills if snapshot else ()) if skill.strip()
    )
    source = InheritSource(
        path=fork_path,
        source_label=present(source_ref) or source_ref,
        settings=source_launch_settings(resolved, pin_identity=fork_path == "fork"),
        fork_harness=present(resolved.harness),
        skills=fork_skills,
        execution_cwd=present(resolved.source_execution_cwd),
        work_id=present(resolved.source_work_id),
    )
    inherited = inherit_launch(source, explicit_harness=explicit_harness)

    pinned_harness = present(explicit_harness) or inherited.fork_harness
    if pinned_harness is None:
        missing_session_ref = resolved.authoritative_harness_session_id or source_ref
        raise ValueError(
            f"Session '{missing_session_ref}' "
            "not recognized by any harness. "
            "Use --harness to specify which harness owns this session."
        )

    norm_task_dir = present(explicit_task_dir)
    fork_task_dir = inherited.task_dir if norm_task_dir is None else None
    if not launch_anyway and norm_task_dir is None:
        check_harness_directory_gone(
            project_root,
            resolved.source_chat_id,
            pinned_harness,
            source_ref,
            runtime_root=runtime_root,
        )
        if fork_task_dir is not None and not Path(fork_task_dir).is_dir():
            resolved_runtime = runtime_root or resolve_project_runtime_root(project_root)
            hint = (
                relocate_hint(
                    runtime_root=resolved_runtime,
                    chat_id=resolved.source_chat_id,
                    target=project_root,
                )
                if resolved.source_chat_id is not None
                else None
            )
            message = f"task_dir does not exist: {fork_task_dir}"
            raise GoneTaskDirError(f"{message}\n{hint}" if hint else message)

    overrides = inherited.overrides
    if fork_task_dir is not None:
        resolved_fork_dir = Path(fork_task_dir).expanduser().resolve()
        if resolved_fork_dir != project_root.expanduser().resolve():
            overrides = overrides.model_copy(update={"task_dir": resolved_fork_dir.as_posix()})

    warnings = tuple(w for w in (fork_fresh_note, resolved.warning, *inherited.warnings) if w)
    session = SessionRequest(
        requested_harness_session_id=resolved.authoritative_harness_session_id,
        continue_harness=pinned_harness,
        continue_fork=True,
        forked_from_chat_id=resolved.source_chat_id,
        forked_from_history_id=resolved.source_history_id,
        source_control_root=resolved.source_control_root,
        source_execution_cwd=resolved.source_execution_cwd,
        source_native_store=resolved.source_native_store,
        continue_source_tracked=resolved.tracked,
        continue_source_ref=source_ref,
    )
    return ResolvedForkLaunch(
        resolved=resolved,
        overrides=overrides,
        harness=pinned_harness,
        task_dir=fork_task_dir,
        work_id=present(explicit_work_id) or inherited.work_id,
        session=session,
        warnings=warnings,
    )


__all__ = [
    "GoneHarnessDirectoryError",
    "GoneTaskDirError",
    "InheritPath",
    "InheritSource",
    "InheritedLaunch",
    "ResolvedForkLaunch",
    "check_harness_directory_gone",
    "inherit_launch",
    "resolve_fork_launch",
    "resolve_from_launch",
    "source_launch_settings",
]
