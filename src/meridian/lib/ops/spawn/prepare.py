import os
from dataclasses import dataclass
from pathlib import Path

import structlog

from meridian.lib.config.loader import load_config
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.diagnostics import capture_library_diagnostics
from meridian.lib.harness.registry import HarnessRegistry, get_default_harness_registry
from meridian.lib.launch.composition_spawn import (
    bind_spawn_launch_context,
    compose_spawn_launch_surface,
)
from meridian.lib.launch.context import LaunchContext, PreparedLaunchSurface, RuntimeBindings
from meridian.lib.launch.cwd import inheritable_task_dir
from meridian.lib.launch.inherit import LaunchFlags, inherit_launch
from meridian.lib.launch.plan import build_spawn_mars_runtime
from meridian.lib.launch.reference import parse_template_assignments
from meridian.lib.launch.request import (
    LaunchArgvIntent,
    LaunchRuntime,
    SpawnRequest,
    is_exact_continue_session,
)
from meridian.lib.launch.resolution import resolve_launch_inputs
from meridian.lib.launch.resolve import parse_duration_seconds
from meridian.lib.ops.reference import resolve_session_reference
from meridian.lib.ops.spawn.context_ref import resolve_context_ref
from meridian.lib.ops.work_attachment import resolve_current_work_alias
from meridian.lib.state.paths import LaunchPaths, resolve_project_paths
from meridian.lib.state.user_paths import get_dry_run_preview_root

from ..runtime import (
    OperationRuntime,
    build_runtime,
    resolve_runtime_authority_for_read,
)
from .models import SpawnCreateInput
from .query import read_stored_spawn_row

logger = structlog.get_logger(__name__)


def _parse_env_assignments(raw: tuple[str, ...]) -> dict[str, str]:
    parsed: dict[str, str] = {}
    for item in raw:
        if "=" not in item:
            raise ValueError(f"Invalid --env value {item!r}: expected KEY=VALUE format.")
        key, _, value = item.partition("=")
        key = key.strip()
        if not key:
            raise ValueError(f"Invalid --env value {item!r}: KEY is empty.")
        parsed[key] = value
    return parsed


def _resolve_spawn_env(payload: SpawnCreateInput) -> dict[str, str]:
    cli_env = _parse_env_assignments(payload.env)
    if cli_env:
        return cli_env
    if payload.launch_policy_snapshot is not None:
        return dict(payload.launch_policy_snapshot.env)
    return {}


def _is_exact_continue(payload: SpawnCreateInput) -> bool:
    return is_exact_continue_session(payload.session)


@dataclass(frozen=True)
class SpawnCreateArtifacts:
    """Resolved spawn request plus expensive prepared surface for bind-only execute."""

    request: SpawnRequest
    prepared: PreparedLaunchSurface
    preview_runtime: LaunchRuntime
    plan_overrides: dict[str, str]


def validate_create_input(payload: SpawnCreateInput) -> tuple[SpawnCreateInput, str | None]:
    """Validate spawn input without leaking library warnings to stderr."""

    with capture_library_diagnostics():
        if not payload.prompt.strip() and not payload.files:
            raise ValueError("prompt required: pass -p/--prompt or --prompt-file")
        return payload, None


def build_create_payload(
    payload: SpawnCreateInput,
    *,
    runtime: OperationRuntime | None = None,
    preflight_warning: str | None = None,
    ctx: RuntimeContext | None = None,
    models_readonly: bool = False,
) -> SpawnCreateArtifacts:

    with capture_library_diagnostics():
        if runtime is not None:
            if runtime.authority.runtime_root is None:
                raise ValueError("Operation runtime is missing runtime authority root.")
            project_root = runtime.project_root
            runtime_root = runtime.authority.runtime_root
            config = runtime.config
            harness_registry = runtime.harness_registry
        elif payload.dry_run:
            authority = resolve_runtime_authority_for_read(payload.project_root)
            project_root = authority.project_root
            runtime_root = authority.runtime_root
            config = load_config(project_root, authority=authority)
            harness_registry = get_default_harness_registry()
        else:
            runtime_bundle = build_runtime(payload.project_root)
            if runtime_bundle.authority.runtime_root is None:
                raise ValueError("Built operation runtime is missing runtime authority root.")
            project_root = runtime_bundle.project_root
            runtime_root = runtime_bundle.authority.runtime_root
            config = runtime_bundle.config
            harness_registry = runtime_bundle.harness_registry

        resolved_context = (
            ctx
            if ctx is not None
            else RuntimeContext.from_environment(
                project_root=project_root,
                runtime_root=runtime_root,
            )
        )
        # `--work current` names the session's item; any other value passes through,
        # including a new name this spawn creates.
        explicit_work_id = resolve_current_work_alias(
            payload.work, usage="meridian spawn --work <work_id>"
        )
        inherit_ambient_work = not _is_exact_continue(payload)
        ambient_work_id = (
            (resolved_context.work_id or "").strip() or None if inherit_ambient_work else None
        )
        project_state_dir = resolve_project_paths(project_root).root_dir
        spawn_id = str(resolved_context.spawn_id) if resolved_context.spawn_id is not None else None
        is_fresh_spawn = not _is_exact_continue(payload) and not payload.session.continue_fork
        spawner_row = (
            read_stored_spawn_row(project_root, spawn_id, runtime_root=runtime_root)
            if is_fresh_spawn and spawn_id is not None and runtime_root is not None
            else None
        )
        spawner_model = (
            ((spawner_row.model or "").strip() or None) if spawner_row is not None else None
        )
        inherited_for_child = (
            None
            if _is_exact_continue(payload) or (payload.task_dir or "").strip()
            else inheritable_task_dir(project_root, spawn_id)
        )
        # The one place a spawn's ``--from`` is resolved; launch only carries the refs.
        context_refs = tuple(resolve_context_ref(project_root, ref) for ref in payload.context_from)
        inherited_overrides = payload.inherited_overrides
        effective_skills = payload.skills
        effective_skills_inherited = payload.skills_inherited
        inherited_warnings: list[str] = []
        if context_refs and context_refs[0].machine is None:
            from_ref_str = payload.context_from[0]
            from_source = resolve_session_reference(
                project_root,
                from_ref_str,
                runtime_root=runtime_root,
                launching="from",
            )
            inherited = inherit_launch(
                from_source,
                LaunchFlags(
                    agent=payload.agent,
                    agent_opt_out=payload.agent_opt_out,
                    harness=payload.harness,
                    model=payload.model,
                    effort=payload.effort,
                    skills=payload.skills,
                    approval=payload.approval,
                    sandbox=payload.sandbox,
                    task_dir=payload.task_dir,
                    work=explicit_work_id,
                ),
                "from",
                project_root=project_root,
                source_ref=from_ref_str,
                surface="spawn",
                deny_headless_harnesses=config.deny_headless_harnesses,
            )
            inherited_overrides = inherited.overrides
            if not effective_skills and inherited.skills:
                effective_skills = inherited.skills
                effective_skills_inherited = inherited.skills_inherited
            inherited_warnings.extend(inherited.warnings)
            if inherited.note:
                inherited_warnings.append(inherited.note)
        from meridian.lib.machines.caller import carried_reference_files

        copies = carried_reference_files()
        launch_resolution = resolve_launch_inputs(
            authority_root=project_root,
            project_state_dir=project_state_dir,
            context_refs=context_refs,
            reference_files=tuple(str(path) for path in payload.files),
            reference_copies={path: copies[path] for path in payload.files if path in copies},
            explicit_task_dir=payload.task_dir,
            explicit_work_id=explicit_work_id,
            inherited_task_dir=inherited_for_child,
            ambient_work_id=ambient_work_id,
            caller_cwd=payload.caller_cwd,
        )
        parsed_template_vars = parse_template_assignments(payload.template_vars)
        resolved_work_id_hint = launch_resolution.effective_work_id

        raw_request = SpawnRequest(
            prompt=payload.prompt,
            model=payload.model or None,
            spawner_model=spawner_model,
            harness=payload.harness,
            agent=payload.agent,
            agent_opt_out=payload.agent_opt_out,
            skills=effective_skills,
            skills_inherited=effective_skills_inherited,
            extra_args=payload.passthrough_args,
            network_overrides=payload.network,
            execution_policy=ResolvedExecutionPolicy(
                sandbox=payload.sandbox,
                approval=payload.approval,
                autocompact=payload.autocompact,
                autocompact_pct=payload.autocompact_pct,
                effort=payload.effort,
                timeout=payload.timeout,
                resident_rearm_budget=payload.resident_rearm_budget,
            ),
            inherited_overrides=inherited_overrides,
            session=payload.session.model_copy(
                update={
                    "requested_harness_session_id": (
                        (payload.session.requested_harness_session_id or "").strip() or None
                    ),
                }
            ),
            context_refs=launch_resolution.context_refs,
            reference_files=tuple(path.as_posix() for path in launch_resolution.reference_files),
            reference_copies=launch_resolution.reference_copies,
            template_vars=parsed_template_vars,
            goal=payload.goal,
            work_id_hint=resolved_work_id_hint,
            inherited_context_work_id=launch_resolution.context_work_id,
            warning="\n".join(
                warning
                for warning in (
                    preflight_warning.strip() if preflight_warning is not None else None,
                    *inherited_warnings,
                    launch_resolution.task_cwd_resolution.warning,
                    *launch_resolution.warnings,
                )
                if warning
            )
            or None,
            authority_root=launch_resolution.directory_context.authority_root.as_posix(),
            task_cwd=launch_resolution.directory_context.logical_task_cwd.as_posix(),
            reference_anchor=launch_resolution.directory_context.reference_anchor.as_posix(),
            task_cwd_source=launch_resolution.directory_context.task_cwd_source,
            task_cwd_work_item=launch_resolution.directory_context.work_item,
            launch_policy_snapshot=payload.launch_policy_snapshot,
            pi_task_ping_interval_seconds=parse_duration_seconds(payload.task_ping_interval),
            pi_task_ping_reset_on_activity=payload.task_ping_reset_on_activity,
            env=_resolve_spawn_env(payload),
            ignore_direnv=payload.ignore_direnv,
        )

        if runtime is not None:
            if runtime_root is None:
                raise ValueError("Operation runtime is missing runtime authority root.")
            preview_root = runtime_root
            mars_runtime_source = runtime
        else:
            resolved_authority = resolve_runtime_authority_for_read(project_root)
            preview_root = runtime_root or get_dry_run_preview_root(
                user_home=resolved_authority.user_home
            )
            mars_runtime_source = OperationRuntime(
                project_root=project_root,
                authority=resolved_authority,
                config=config,
                harness_registry=harness_registry,
            )
        composition_dry_run = payload.dry_run
        preview_runtime = build_spawn_mars_runtime(
            runtime=mars_runtime_source,
            runtime_root=preview_root,
            control_root=project_root,
            execution_cwd=launch_resolution.directory_context.logical_task_cwd.as_posix(),
            argv_intent=(
                LaunchArgvIntent.REQUIRED if composition_dry_run else LaunchArgvIntent.SPEC_ONLY
            ),
        )
        logger.debug(
            "spawn_launcher_phase",
            phase="composition",
            launcher_pid=os.getpid(),
        )
        prepared_surface = compose_spawn_launch_surface(
            request=raw_request,
            runtime=preview_runtime,
            harness_registry=harness_registry,
            dry_run=composition_dry_run or models_readonly,
        )
        logger.debug(
            "spawn_launcher_phase",
            phase="composition_complete",
            launcher_pid=os.getpid(),
        )
        plan_overrides = dict(config.env)
        plan_overrides.update(raw_request.env)
        return SpawnCreateArtifacts(
            request=prepared_surface.request,
            prepared=prepared_surface,
            preview_runtime=preview_runtime,
            plan_overrides=plan_overrides,
        )


def bind_create_payload_preview(
    artifacts: SpawnCreateArtifacts,
    *,
    harness_registry: HarnessRegistry,
    preview_context: LaunchContext | None = None,
) -> SpawnCreateArtifacts:
    """Bind a prepared dry-run only after policy checks have accepted it."""

    with capture_library_diagnostics():
        preview_context = preview_context or bind_create_payload_context(
            artifacts,
            harness_registry=harness_registry,
        )
        resolved_request = preview_context.resolved_request.model_copy(
            update={
                "cli_command": preview_context.binding.argv,
                "permission_report": preview_context.enforcement_report(),
            }
        )
        return SpawnCreateArtifacts(
            request=resolved_request,
            prepared=artifacts.prepared,
            preview_runtime=artifacts.preview_runtime,
            plan_overrides=artifacts.plan_overrides,
        )


def bind_create_payload_context(
    artifacts: SpawnCreateArtifacts,
    *,
    harness_registry: HarnessRegistry,
) -> LaunchContext:
    """Bind the pure preview used to validate a resolved child boundary."""

    return bind_spawn_launch_context(
        prepared=artifacts.prepared,
        bindings=RuntimeBindings(
            launch=LaunchPaths.preview(Path(artifacts.preview_runtime.runtime_root)),
            dry_run=True,
            plan_overrides=artifacts.plan_overrides,
        ),
        runtime=artifacts.preview_runtime,
        harness_registry=harness_registry,
    )


__all__ = [
    "SpawnCreateArtifacts",
    "bind_create_payload_context",
    "bind_create_payload_preview",
    "build_create_payload",
    "validate_create_input",
]
