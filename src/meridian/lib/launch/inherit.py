"""Unified launch-setting inheritance for ``--fork``, ``--fork-fresh``, and ``--from``."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal

from meridian.lib.core.context_ref import SourceLaunchSettings
from meridian.lib.core.overrides import KNOWN_APPROVAL_VALUES, KNOWN_EFFORT_VALUES
from meridian.lib.core.permission_policy import KNOWN_SANDBOX_VALUES
from meridian.lib.core.types import HarnessId
from meridian.lib.launch.request import InheritedOverrides, InheritPath, present

if TYPE_CHECKING:
    from meridian.lib.ops.reference import ResolvedSessionReference

InheritSurface = Literal["primary", "spawn"]

# Provenance levels that represent an explicit request (not a profile or config default).
_EXPLICIT_PROVENANCE: frozenset[str] = frozenset({"cli", "env", "inherited"})


@dataclass(frozen=True)
class LaunchFlags:
    """Explicit CLI flags needed before policy resolution."""

    harness: str | None = None
    task_dir: str | None = None
    work: str | None = None


@dataclass(frozen=True)
class FromSource:
    """Projected ``--from`` source (local or remote), with no snapshot dependency."""

    settings: SourceLaunchSettings
    same_project: bool
    source_chat_id: str | None = None
    source_spawn_id: str | None = None
    execution_cwd: str | None = None
    harness: str | None = None


# Values an older or newer build may have recorded that this one can't pass on.
_KNOWN_VALUES: dict[str, frozenset[str]] = {
    "harness": frozenset(harness.value for harness in HarnessId),
    "effort": KNOWN_EFFORT_VALUES,
    "approval": KNOWN_APPROVAL_VALUES,
    "sandbox": KNOWN_SANDBOX_VALUES,
}


@dataclass(frozen=True)
class InheritedLaunch:
    """Resolved inherited defaults to feed into the normal launch policy resolver."""

    overrides: InheritedOverrides
    fork_harness: str | None = None
    task_dir: str | None = None
    work_id: str | None = None
    warnings: tuple[str, ...] = ()


def source_launch_settings(source: ResolvedSessionReference) -> SourceLaunchSettings:
    """Project the explicit launch settings ``--from`` carries from *source*.

    Used by both local ``--from`` and the remote ``spawn context`` reply so the wire
    payload carries only explicit values (no ``field_provenance``) and both paths agree.
    """

    source_agent = present(source.source_agent)
    snapshot = source.source_launch_policy_snapshot
    source_agent_opt_out = bool(snapshot.agent_opt_out) if snapshot is not None else False
    if source_agent is not None:
        source_agent_opt_out = False
    source_harness = present(source.harness)
    provenance = snapshot.field_provenance if snapshot is not None else {}
    has_provenance = bool(provenance)

    explicit_harness = (
        source_harness
        if has_provenance and provenance.get("harness_source") in _EXPLICIT_PROVENANCE
        else None
    )
    source_model = (
        present(snapshot.model_selection_requested_token)
        or present(snapshot.model_selection_selected_token)
        or present(source.source_model)
        if snapshot is not None
        else present(source.source_model)
    )
    explicit_model = (
        source_model
        if source_model is not None
        and (not has_provenance or provenance.get("model_source") in _EXPLICIT_PROVENANCE)
        else None
    )

    explicit_effort: str | None = None
    explicit_approval: str | None = None
    explicit_sandbox: str | None = None
    if has_provenance and snapshot is not None:
        policy = snapshot.execution_policy
        if provenance.get("effort_source") in _EXPLICIT_PROVENANCE:
            explicit_effort = present(policy.effort)
        if provenance.get("approval_source") in _EXPLICIT_PROVENANCE:
            raw_approval = present(policy.approval)
            if raw_approval != "default":
                explicit_approval = raw_approval
        if provenance.get("sandbox_source") in _EXPLICIT_PROVENANCE:
            explicit_sandbox = present(policy.sandbox)

    return SourceLaunchSettings(
        agent=source_agent,
        agent_opt_out=source_agent_opt_out,
        harness=explicit_harness,
        model=explicit_model,
        effort=explicit_effort,
        approval=explicit_approval,
        sandbox=explicit_sandbox,
    )


def inherit_launch(
    source: ResolvedSessionReference | FromSource,
    flags: LaunchFlags,
    path: InheritPath,
    *,
    project_root: Path,
    source_ref: str,
    surface: InheritSurface,
) -> InheritedLaunch:
    """Extract inherited launch defaults from *source* under *flags* for *path*.

    Defaults are what *source* explicitly requested (agent or ``-a ""`` opt-out, requested
    model token, and explicit harness/effort/approval/sandbox; with no per-field record,
    agent and model only, plus fork's fixed harness and checkout). ``--from`` carries
    settings only when *source* is in the same project (local or remote) and never carries
    skills; ``--fork`` and ``--fork-fresh`` carry the source's resolved skill list, which
    ``policies.py`` loads only when the agent it resolves is the source's. Mars ranks the
    settings once via ``--inherited-*`` and ``--inherited-rank``.
    """

    norm_harness = present(flags.harness)
    norm_task_dir = present(flags.task_dir)
    norm_work = present(flags.work)

    if isinstance(source, FromSource):
        if path != "from":
            raise ValueError("FromSource is only valid for path='from'.")
        if not source.same_project:
            return InheritedLaunch(
                overrides=InheritedOverrides(),
                task_dir=None,
                work_id=norm_work,
            )
        from_source = source
    elif path == "from":
        if not source.source_same_project:
            return InheritedLaunch(
                overrides=InheritedOverrides(),
                task_dir=None,
                work_id=norm_work,
            )
        from_source = FromSource(
            settings=source_launch_settings(source),
            same_project=True,
            source_chat_id=source.source_chat_id,
            source_spawn_id=source.source_spawn_id,
            execution_cwd=source.source_execution_cwd,
            harness=source.harness,
        )
    else:
        from_source = None

    source_label = (
        present(source_ref)
        or present(source.source_chat_id)
        or present(source.source_spawn_id)
        or source_ref
    )
    warnings: list[str] = []
    fork_harness: str | None = None
    fork_skills: tuple[str, ...] = ()

    if from_source is not None:
        settings = from_source.settings
        source_agent = present(settings.agent)
        source_agent_opt_out = bool(settings.agent_opt_out) and source_agent is None
        raw_inherited_harness = present(settings.harness)
        source_harness = present(from_source.harness) or raw_inherited_harness
        harness_conflict = (
            norm_harness is not None
            and source_harness is not None
            and norm_harness != source_harness
        )
        inherited_model = None if harness_conflict else present(settings.model)
        raw_effort = present(settings.effort)
        raw_approval = present(settings.approval)
        raw_sandbox = present(settings.sandbox)
        source_cwd = present(from_source.execution_cwd)
    else:
        assert not isinstance(source, FromSource)
        source_agent = present(source.source_agent)
        snapshot = source.source_launch_policy_snapshot
        source_agent_opt_out = (
            bool(snapshot.agent_opt_out) if snapshot is not None else False
        ) and source_agent is None
        source_harness = present(source.harness)
        provenance = snapshot.field_provenance if snapshot is not None else {}
        has_provenance = bool(provenance)

        # 1. Harness: forks pin the source harness in fork_harness (never in overrides.harness).
        raw_inherited_harness = None
        if (
            norm_harness is not None
            and source_harness is not None
            and norm_harness != source_harness
        ):
            raise ValueError(
                "Cannot fork across harnesses: "
                f"source is '{source_harness}', target is '{norm_harness}'."
            )
        if norm_harness is None and source_harness is not None:
            fork_harness = source_harness

        # 2. Model
        source_model = (
            present(snapshot.model_selection_requested_token)
            or present(snapshot.model_selection_selected_token)
            or present(source.source_model)
            if snapshot is not None
            else present(source.source_model)
        )
        inherited_model = None
        if source_model is not None:
            should_inherit_model = (
                path == "fork"
                or not has_provenance
                or provenance.get("model_source") in _EXPLICIT_PROVENANCE
            )
            if should_inherit_model:
                inherited_model = source_model

        # 3. Skills: forks record the source's full resolved skill list.
        if snapshot is not None and snapshot.skills:
            fork_skills = tuple(skill.strip() for skill in snapshot.skills if skill.strip())

        # 4. Effort, approval, sandbox (only when explicitly requested on source)
        raw_effort = None
        raw_approval = None
        raw_sandbox = None
        if has_provenance and snapshot is not None:
            policy = snapshot.execution_policy
            if provenance.get("effort_source") in _EXPLICIT_PROVENANCE:
                raw_effort = present(policy.effort)
            if provenance.get("approval_source") in _EXPLICIT_PROVENANCE:
                raw_approval = present(policy.approval)
            if provenance.get("sandbox_source") in _EXPLICIT_PROVENANCE:
                raw_sandbox = present(policy.sandbox)
        source_cwd = present(source.source_execution_cwd)

    ranked = {
        "harness": raw_inherited_harness,
        "effort": raw_effort,
        "approval": raw_approval,
        "sandbox": raw_sandbox,
    }
    for name, value in ranked.items():
        if value is not None and value not in _KNOWN_VALUES[name]:
            warnings.append(f"Ignored unknown inherited {name} '{value}' from {source_label}.")
            ranked[name] = None
    if ranked["approval"] == "default":
        ranked["approval"] = None

    # 5. Task dir. Forks (primary and spawn) keep the source's checkout: their transcript is
    # full of that checkout's paths, and callers refuse a gone one with the relocate hint.
    # For --from, a primary takes the source's same-project dir (warning if gone) and a spawn
    # child works in its parent's task dir.
    inherited_task_dir: str | None = None
    resolved_project_root = project_root.expanduser().resolve()
    if path != "from":
        if norm_task_dir is None and source_cwd is not None:
            inherited_task_dir = source_cwd
    elif (
        surface == "primary"
        and norm_task_dir is None
        and norm_work is None
        and source_cwd is not None
    ):
        candidate = Path(source_cwd).expanduser().resolve()
        if candidate.is_dir():
            if candidate != resolved_project_root:
                inherited_task_dir = candidate.as_posix()
        else:
            warnings.append(
                f"--{path} {source_label}: task directory '{source_cwd}' no longer exists; "
                "using default."
            )

    note_task_dir: str | None = None
    if inherited_task_dir is not None:
        resolved_inherited = Path(inherited_task_dir).expanduser().resolve()
        if resolved_inherited != resolved_project_root:
            note_task_dir = resolved_inherited.as_posix()

    # 6. Work item (fork/fork-fresh carry source work; --from work is resolved in launch_inputs)
    work_id = norm_work
    if path in ("fork", "fork-fresh") and work_id is None:
        assert not isinstance(source, FromSource)
        work_id = present(source.source_work_id)

    overrides = InheritedOverrides(
        path=path,
        agent=source_agent,
        agent_opt_out=source_agent_opt_out,
        model=inherited_model,
        skills=fork_skills,
        source_label=source_label,
        task_dir=note_task_dir,
        **ranked,
    )

    return InheritedLaunch(
        overrides=overrides,
        fork_harness=fork_harness,
        task_dir=inherited_task_dir,
        work_id=work_id,
        warnings=tuple(warnings),
    )


__all__ = [
    "FromSource",
    "InheritPath",
    "InheritSurface",
    "InheritedLaunch",
    "LaunchFlags",
    "inherit_launch",
    "source_launch_settings",
]
