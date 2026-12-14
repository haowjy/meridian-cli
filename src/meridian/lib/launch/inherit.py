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
    """A same-project ``--from`` source, local or remote: what it carries and where it ran."""

    settings: SourceLaunchSettings
    harness: str | None = None
    execution_cwd: str | None = None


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
    source: ResolvedSessionReference | FromSource,
    flags: LaunchFlags,
    path: InheritPath,
    *,
    project_root: Path,
    source_ref: str,
    surface: InheritSurface,
) -> InheritedLaunch:
    """Extract inherited launch defaults from *source* under *flags* for *path*.

    ``--from`` takes a same-project ``FromSource`` (callers pass none for another project)
    and never carries skills; ``--fork`` and ``--fork-fresh`` take the resolved source and
    carry its resolved skill list, which ``policies.py`` loads only when the agent it
    resolves is the source's. Mars ranks the settings once via ``--inherited-*`` and
    ``--inherited-rank``.
    """

    norm_harness = present(flags.harness)
    norm_task_dir = present(flags.task_dir)
    norm_work = present(flags.work)
    source_label = present(source_ref) or source_ref
    warnings: list[str] = []

    if isinstance(source, FromSource):
        settings = source.settings
        source_harness = present(source.harness) or present(settings.harness)
        source_cwd = present(source.execution_cwd)
        fork_skills: tuple[str, ...] = ()
        work_id = norm_work
    else:
        settings = source_launch_settings(source, pin_identity=path == "fork")
        source_harness = present(source.harness)
        source_cwd = present(source.source_execution_cwd)
        snapshot = source.source_launch_policy_snapshot
        fork_skills = tuple(
            skill.strip() for skill in (snapshot.skills if snapshot else ()) if skill.strip()
        )
        work_id = norm_work or present(source.source_work_id)

    harness_conflict = (
        norm_harness is not None and source_harness is not None and norm_harness != source_harness
    )
    # Forks pin the source harness (the transcript lives there) in fork_harness, never in
    # overrides.harness; --from carries an explicit harness as a default Mars may skip.
    fork_harness: str | None = None
    if path != "from":
        if harness_conflict:
            raise ValueError(
                "Cannot fork across harnesses: "
                f"source is '{source_harness}', target is '{norm_harness}'."
            )
        fork_harness = source_harness if norm_harness is None else None

    source_agent = present(settings.agent)
    ranked = {
        "harness": present(settings.harness) if path == "from" else None,
        "effort": present(settings.effort),
        "approval": present(settings.approval),
        "sandbox": present(settings.sandbox),
    }
    for name, value in ranked.items():
        if value is not None and value not in _KNOWN_VALUES[name]:
            warnings.append(f"Ignored unknown inherited {name} '{value}' from {source_label}.")
            ranked[name] = None

    # Task dir. Forks (primary and spawn) keep the source's checkout: their transcript is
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

    overrides = InheritedOverrides(
        path=path,
        agent=source_agent,
        agent_opt_out=settings.agent_opt_out and source_agent is None,
        model=present(settings.model),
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
