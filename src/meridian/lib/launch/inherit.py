"""Unified launch-setting inheritance for ``--fork``, ``--fork-fresh``, and ``--from``."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

from meridian.lib.catalog.agent import profile_load_skills
from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
from meridian.lib.harness.plugin_hosted import is_plugin_hosted
from meridian.lib.launch.fork import require_replayed_agent
from meridian.lib.launch.request import InheritedOverrides
from meridian.lib.ops.mars import (
    MarsAgentLaunchDefaults,
    mars_agent_launch_defaults,
    mars_resolve_agent,
)

if TYPE_CHECKING:
    from meridian.lib.ops.reference import ResolvedSessionReference

InheritPath = Literal["fork", "fork-fresh", "from"]
InheritSurface = Literal["primary", "spawn"]

# Provenance levels that represent an explicit request (not a profile or config default).
_EXPLICIT_PROVENANCE: frozenset[str] = frozenset({"cli", "env", "inherited"})


def _present(value: str | None) -> str | None:
    if value is None:
        return None
    normalized = value.strip()
    return normalized or None


def _source_requested_skills(source: ResolvedSessionReference) -> tuple[str, ...]:
    """Return only the ad-hoc ``--skills`` requested on *source*, excluding profile skills."""

    snapshot = source.source_launch_policy_snapshot
    if snapshot is None or not snapshot.skills:
        return ()
    profile_skills: set[str] = set()
    if isinstance(snapshot.agent_profile, dict):
        # The recorded profile text, not its parsed fields: snapshots written between
        # the profile's `skills` and `load_skills` fields carry neither.
        raw_content = snapshot.agent_profile.get("raw_content")
        if isinstance(raw_content, str):
            profile_skills.update(profile_load_skills(raw_content))
        raw_profile = snapshot.agent_profile.get("load_skills")
        if isinstance(raw_profile, (list, tuple)):
            raw_items = cast("Sequence[object]", raw_profile)
            profile_skills.update(str(item).strip() for item in raw_items if str(item).strip())
    return tuple(
        skill.strip()
        for skill in snapshot.skills
        if skill.strip() and skill.strip() not in profile_skills
    )


@dataclass(frozen=True)
class LaunchFlags:
    """Explicit CLI flags passed on the invoking launch command."""

    agent: str | None = None
    agent_opt_out: bool = False
    harness: str | None = None
    model: str | None = None
    effort: str | None = None
    skills: tuple[str, ...] = ()
    approval: str | None = None
    sandbox: str | None = None
    task_dir: str | None = None
    work: str | None = None


@dataclass(frozen=True)
class InheritedLaunch:
    """Resolved inherited defaults to feed into the normal launch policy resolver."""

    overrides: InheritedOverrides
    task_dir: str | None
    work_id: str | None
    warnings: tuple[str, ...] = ()
    note: str | None = None


def inherit_launch(
    source: ResolvedSessionReference,
    flags: LaunchFlags,
    path: InheritPath,
    *,
    project_root: Path,
    source_ref: str,
    surface: InheritSurface,
    deny_headless_harnesses: Sequence[str] = (),
) -> InheritedLaunch:
    """Resolve inherited launch defaults from *source* under *flags* for *path*.

    Defaults are what *source* explicitly requested (agent, requested model token,
    ``--skills``, and effort/approval/sandbox where ``field_provenance`` marks them as
    flag/env/inherited). Explicit *flags* overlay them and drop conflicting inherited
    values. Inherited values are returned in ``overrides`` so policy resolution records
    them with ``inherited`` provenance rather than ``cli``.
    """

    norm_agent = _present(flags.agent)
    norm_harness = _present(flags.harness)
    norm_model = _present(flags.model)
    norm_effort = _present(flags.effort)
    norm_skills = tuple(skill.strip() for skill in flags.skills if skill.strip())
    # A passed `--approval default` is a choice too: it stops the source's approval.
    norm_approval = _present(flags.approval)
    norm_sandbox = _present(flags.sandbox)
    norm_task_dir = _present(flags.task_dir)
    norm_work = _present(flags.work)

    source_label = (
        _present(source_ref)
        or _present(source.source_chat_id)
        or _present(source.source_spawn_id)
        or source_ref
    )
    source_agent = _present(source.source_agent)
    source_harness = _present(source.harness)
    snapshot = source.source_launch_policy_snapshot
    provenance = snapshot.field_provenance if snapshot is not None else {}
    has_provenance = bool(provenance)

    agent_overridden = norm_agent is not None or flags.agent_opt_out
    warnings: list[str] = []
    inherited_items: list[str] = []

    # When -a names a different agent, its profile (including Mars [agents.NAME] overlays) sits
    # above --from defaults: drop any field Mars declares for it so the normal resolver applies it.
    new_profile: MarsAgentLaunchDefaults | None = None
    if norm_agent is not None and (
        source_agent is None or norm_agent.casefold() != source_agent.casefold()
    ):
        try:
            new_profile = mars_agent_launch_defaults(
                project_root,
                norm_agent,
                exclude_harnesses=deny_headless_harnesses if surface == "spawn" else (),
            )
        except (MarsAgentNotFoundError, ValueError, OSError):
            new_profile = None
    profile_has_model = new_profile is not None and new_profile.has_model
    profile_harness = new_profile.harness if new_profile is not None else None

    # 1. Agent
    inherited_agent: str | None = None
    agent_fell_back = False
    if not agent_overridden and source_agent is not None:
        if path == "fork":
            require_replayed_agent(
                project_root=project_root,
                agent=source_agent,
                source_ref=source_ref,
                command="meridian" if surface == "primary" else "meridian spawn",
            )
            inherited_agent = source_agent
            inherited_items.append(f"agent {inherited_agent}")
        else:
            try:
                mars_resolve_agent(project_root, source_agent)
            except MarsAgentNotFoundError:
                warnings.append(
                    f"--{path} {source_label}: agent profile '{source_agent}' is not available "
                    "here; falling back to default agent."
                )
                agent_fell_back = True
            else:
                inherited_agent = source_agent
                inherited_items.append(f"agent {inherited_agent}")

    # 2. Harness
    inherited_harness: str | None = None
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
            inherited_harness = source_harness
    elif (
        norm_harness is None
        and norm_model is None
        and profile_harness is None
        and not profile_has_model
        and has_provenance
        and provenance.get("harness_source") in _EXPLICIT_PROVENANCE
        and source_harness is not None
    ):
        denied_headless = set(deny_headless_harnesses)
        if not (
            surface == "spawn"
            and (is_plugin_hosted(source_harness) or source_harness in denied_headless)
        ):
            inherited_harness = source_harness
            inherited_items.append(f"harness {inherited_harness}")

    # 3. Model (skipped when a new -a profile declares its own model or another harness)
    source_model = (
        _present(snapshot.model_selection_requested_token)
        or _present(snapshot.model_selection_selected_token)
        or _present(source.source_model)
        if snapshot is not None
        else _present(source.source_model)
    )
    inherited_model: str | None = None
    if norm_model is None and not profile_has_model and source_model is not None:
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
            if (
                path == "from"
                and profile_harness is not None
                and source_harness is not None
                and profile_harness != source_harness
            ):
                warnings.append(
                    f"--{path} {source_label}: skipped inherited model '{source_model}' "
                    f"(from harness '{source_harness}'): agent '{norm_agent}' uses "
                    f"harness '{profile_harness}'."
                )
            else:
                inherited_model = source_model
                inherited_items.append(f"model {inherited_model}")

    # 4. Requested --skills (never re-pin profile skills; additive with a new agent's profile)
    inherited_skills: tuple[str, ...] = ()
    if not norm_skills and not agent_fell_back:
        if has_provenance:
            inherited_skills = _source_requested_skills(source)
            if inherited_skills:
                inherited_items.append(f"skills {', '.join(inherited_skills)}")
        elif path == "fork":
            inherited_skills = source.source_skills

    # 5. Effort, approval, sandbox (only when explicitly requested on source)
    inherited_effort: str | None = None
    inherited_approval: str | None = None
    inherited_sandbox: str | None = None
    if has_provenance and snapshot is not None:
        policy = snapshot.execution_policy
        if (
            norm_effort is None
            and not (new_profile is not None and new_profile.has_effort)
            and provenance.get("effort_source") in _EXPLICIT_PROVENANCE
            and (src_effort := _present(policy.effort)) is not None
        ):
            inherited_effort = src_effort
            inherited_items.append(f"effort {inherited_effort}")
        if (
            norm_approval is None
            and not (new_profile is not None and new_profile.has_approval)
            and provenance.get("approval_source") in _EXPLICIT_PROVENANCE
            and (src_approval := _present(policy.approval)) is not None
            and src_approval != "default"
        ):
            inherited_approval = src_approval
            inherited_items.append(f"approval {inherited_approval}")
        if (
            norm_sandbox is None
            and not (new_profile is not None and new_profile.has_sandbox)
            and provenance.get("sandbox_source") in _EXPLICIT_PROVENANCE
            and (src_sandbox := _present(policy.sandbox)) is not None
        ):
            inherited_sandbox = src_sandbox
            inherited_items.append(f"sandbox {inherited_sandbox}")

    # 6. Task dir. A forked child keeps the source's checkout: its transcript is full of
    # that checkout's paths, so in its parent's task dir it would edit one tree and run
    # commands in another. The caller refuses a gone one with the relocate hint. A
    # `spawn --from` child works in its parent's task dir; a new primary takes the source's.
    inherited_task_dir: str | None = None
    source_cwd = _present(source.source_execution_cwd)
    if surface == "spawn" and path != "from":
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
            if candidate != project_root.expanduser().resolve():
                inherited_task_dir = candidate.as_posix()
                inherited_items.append(f"task-dir {inherited_task_dir}")
        else:
            warnings.append(
                f"--{path} {source_label}: task directory '{source_cwd}' no longer exists; "
                "using default."
            )

    # 7. Work item (fork/fork-fresh carry source work; --from work is resolved in launch_inputs)
    work_id = norm_work
    if path in ("fork", "fork-fresh") and work_id is None:
        work_id = _present(source.source_work_id)

    note = (
        f"Inherited from {source_label}: {', '.join(inherited_items)}."
        if path == "from" and inherited_items
        else None
    )
    return InheritedLaunch(
        overrides=InheritedOverrides(
            agent=inherited_agent,
            harness=inherited_harness,
            model=inherited_model,
            effort=inherited_effort,
            approval=inherited_approval,
            sandbox=inherited_sandbox,
            skills=inherited_skills,
        ),
        task_dir=inherited_task_dir,
        work_id=work_id,
        warnings=tuple(warnings),
        note=note,
    )


__all__ = [
    "InheritPath",
    "InheritSurface",
    "InheritedLaunch",
    "LaunchFlags",
    "inherit_launch",
]
