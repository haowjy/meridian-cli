"""Unified launch-setting inheritance for ``--fork``, ``--fork-fresh``, and ``--from``."""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Literal

from meridian.lib.core.overrides import KNOWN_APPROVAL_VALUES, KNOWN_EFFORT_VALUES
from meridian.lib.core.permission_policy import KNOWN_SANDBOX_VALUES
from meridian.lib.core.types import HarnessId
from meridian.lib.launch.request import (
    InheritanceMeta,
    InheritedOverrides,
    InheritPath,
    present,
)

if TYPE_CHECKING:
    from meridian.lib.ops.reference import ResolvedSessionReference

InheritSurface = Literal["primary", "spawn"]

# Provenance levels that represent an explicit request (not a profile or config default).
_EXPLICIT_PROVENANCE: frozenset[str] = frozenset({"cli", "env", "inherited"})


@dataclass(frozen=True)
class LaunchFlags:
    """Explicit CLI flags needed before policy resolution."""

    agent: str | None = None
    agent_opt_out: bool = False
    harness: str | None = None
    task_dir: str | None = None
    work: str | None = None


@dataclass(frozen=True)
class SanitizedInheritedFields:
    """Validated inherited fields safe to pass into ``InheritedOverrides`` and Mars."""

    harness: str | None = None
    effort: str | None = None
    approval: str | None = None
    sandbox: str | None = None
    warnings: tuple[str, ...] = ()


def sanitize_inherited_fields(
    *,
    source_label: str,
    harness: str | None = None,
    effort: str | None = None,
    approval: str | None = None,
    sandbox: str | None = None,
) -> SanitizedInheritedFields:
    """Drop unknown inherited values with a warning before they reach Mars or ``RuntimeOverrides``.

    Used for both local snapshots (older/newer builds) and remote ``ContextRef`` settings.
    """
    warnings: list[str] = []

    clean_harness = present(harness)
    if clean_harness is not None:
        try:
            clean_harness = HarnessId(clean_harness).value
        except ValueError:
            warnings.append(
                f"Ignored unknown inherited harness '{clean_harness}' from {source_label}."
            )
            clean_harness = None

    clean_effort = present(effort)
    if clean_effort is not None and clean_effort not in KNOWN_EFFORT_VALUES:
        warnings.append(f"Ignored unknown inherited effort '{clean_effort}' from {source_label}.")
        clean_effort = None

    clean_approval = present(approval)
    if clean_approval is not None:
        if clean_approval not in KNOWN_APPROVAL_VALUES:
            warnings.append(
                f"Ignored unknown inherited approval '{clean_approval}' from {source_label}."
            )
            clean_approval = None
        elif clean_approval == "yolo":
            clean_approval = "never"
        elif clean_approval == "default":
            clean_approval = None

    clean_sandbox = present(sandbox)
    if clean_sandbox is not None and clean_sandbox not in KNOWN_SANDBOX_VALUES:
        warnings.append(f"Ignored unknown inherited sandbox '{clean_sandbox}' from {source_label}.")
        clean_sandbox = None

    return SanitizedInheritedFields(
        harness=clean_harness,
        effort=clean_effort,
        approval=clean_approval,
        sandbox=clean_sandbox,
        warnings=tuple(warnings),
    )


@dataclass(frozen=True)
class InheritedLaunch:
    """Resolved inherited defaults to feed into the normal launch policy resolver."""

    overrides: InheritedOverrides
    meta: InheritanceMeta = field(default_factory=InheritanceMeta)
    fork_harness: str | None = None
    task_dir: str | None = None
    work_id: str | None = None
    warnings: tuple[str, ...] = ()


def inherit_launch(
    source: ResolvedSessionReference,
    flags: LaunchFlags,
    path: InheritPath,
    *,
    project_root: Path,
    source_ref: str,
    surface: InheritSurface,
) -> InheritedLaunch:
    """Extract inherited launch defaults from *source* under *flags* for *path*.

    Defaults are what *source* explicitly requested (agent, requested model token,
    and effort/approval/sandbox where ``field_provenance`` marks them as flag/env/inherited;
    with no per-field record, agent and model only, plus fork's fixed harness and checkout).
    ``--from`` does not carry skills; ``--fork`` and ``--fork-fresh`` carry the source's
    resolved skill list in ``meta.fork_skills`` and ``policies.py`` applies it only when
    the resolved agent matches ``meta.source_agent``. Mars ranks ``overrides`` once via
    ``--inherited-*`` and ``--inherited-rank``.
    """

    norm_agent = present(flags.agent)
    norm_harness = present(flags.harness)
    norm_task_dir = present(flags.task_dir)
    norm_work = present(flags.work)

    source_label = (
        present(source_ref)
        or present(source.source_chat_id)
        or present(source.source_spawn_id)
        or source_ref
    )
    source_agent = present(source.source_agent)
    source_harness = present(source.harness)
    snapshot = source.source_launch_policy_snapshot
    provenance = snapshot.field_provenance if snapshot is not None else {}
    has_provenance = bool(provenance)

    agent_overridden = norm_agent is not None or flags.agent_opt_out
    warnings: list[str] = []

    # 1. Agent (existence and missing-agent fallback/error happen once in policies.py)
    inherited_agent = source_agent if (not agent_overridden and source_agent is not None) else None

    # 2. Harness: forks pin the source harness in fork_harness (never in overrides.harness);
    #    --from carries explicit harness and Mars excludes unrunnable/headless harnesses.
    fork_harness: str | None = None
    raw_inherited_harness: str | None = None
    if path in ("fork", "fork-fresh"):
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
    elif (
        has_provenance
        and provenance.get("harness_source") in _EXPLICIT_PROVENANCE
        and source_harness is not None
    ):
        raw_inherited_harness = source_harness

    # 3. Model
    source_model = (
        present(snapshot.model_selection_requested_token)
        or present(snapshot.model_selection_selected_token)
        or present(source.source_model)
        if snapshot is not None
        else present(source.source_model)
    )
    inherited_model: str | None = None
    if source_model is not None:
        harness_conflict = (
            norm_harness is not None
            and source_harness is not None
            and norm_harness != source_harness
        )
        should_inherit_model = not harness_conflict and (
            path == "fork"
            or not has_provenance
            or provenance.get("model_source") in _EXPLICIT_PROVENANCE
        )
        if should_inherit_model:
            inherited_model = source_model

    # 4. Skills: --from never carries skills; forks record the source's full resolved skill list
    #    and policies.py gates it on the resolved agent matching source_agent.
    fork_skills: tuple[str, ...] = ()
    if path in ("fork", "fork-fresh") and snapshot is not None and snapshot.skills:
        fork_skills = tuple(skill.strip() for skill in snapshot.skills if skill.strip())

    # 5. Effort, approval, sandbox (only when explicitly requested on source)
    raw_effort: str | None = None
    raw_approval: str | None = None
    raw_sandbox: str | None = None
    if has_provenance and snapshot is not None:
        policy = snapshot.execution_policy
        if provenance.get("effort_source") in _EXPLICIT_PROVENANCE:
            raw_effort = present(policy.effort)
        if provenance.get("approval_source") in _EXPLICIT_PROVENANCE:
            raw_approval = present(policy.approval)
        if provenance.get("sandbox_source") in _EXPLICIT_PROVENANCE:
            raw_sandbox = present(policy.sandbox)

    sanitized = sanitize_inherited_fields(
        source_label=source_label,
        harness=raw_inherited_harness,
        effort=raw_effort,
        approval=raw_approval,
        sandbox=raw_sandbox,
    )
    warnings.extend(sanitized.warnings)

    # 6. Task dir. Forks (primary and spawn) keep the source's checkout: their transcript is
    # full of that checkout's paths, and callers refuse a gone one with the relocate hint.
    # For --from, a primary takes the source's same-project dir (warning if gone) and a spawn
    # child works in its parent's task dir.
    inherited_task_dir: str | None = None
    source_cwd = present(source.source_execution_cwd)
    resolved_project_root = project_root.expanduser().resolve()
    if path != "from":
        if norm_task_dir is None and source_cwd is not None:
            inherited_task_dir = source_cwd
    elif (
        surface == "primary"
        and norm_task_dir is None
        and norm_work is None
        and source.source_same_project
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

    # 7. Work item (fork/fork-fresh carry source work; --from work is resolved in launch_inputs)
    work_id = norm_work
    if path in ("fork", "fork-fresh") and work_id is None:
        work_id = present(source.source_work_id)

    overrides = InheritedOverrides(
        agent=inherited_agent,
        harness=sanitized.harness,
        model=inherited_model,
        effort=sanitized.effort,
        approval=sanitized.approval,
        sandbox=sanitized.sandbox,
    )
    meta = InheritanceMeta(
        source_label=source_label,
        source_agent=source_agent,
        source_path=path,
        fork_skills=fork_skills,
        note_task_dir=note_task_dir,
    )

    return InheritedLaunch(
        overrides=overrides,
        meta=meta,
        fork_harness=fork_harness,
        task_dir=inherited_task_dir,
        work_id=work_id,
        warnings=tuple(warnings),
    )


__all__ = [
    "InheritPath",
    "InheritSurface",
    "InheritedLaunch",
    "LaunchFlags",
    "SanitizedInheritedFields",
    "inherit_launch",
    "sanitize_inherited_fields",
]
