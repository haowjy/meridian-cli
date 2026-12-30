from __future__ import annotations

import sys
from pathlib import Path
from typing import TYPE_CHECKING, Any

from meridian.lib.launch.launch_types import summarize_composition_warnings
from meridian.lib.state.paths import LaunchPaths, resolve_project_paths

if TYPE_CHECKING:
    from meridian.lib.harness.registry import HarnessRegistry
    from meridian.lib.launch.command import (
        normalize_system_prompt_passthrough_args,
    )
    from meridian.lib.launch.context import (
        PreparedLaunchSurface,
        PreparedPolicySurface,
        RuntimeBindings,
        bind_launch_context,
        compile_prepared_policy_surface,
        prepare_launch_surface,
    )
    from meridian.lib.launch.continue_launch import ContinueHold
    from meridian.lib.launch.policies import (
        ResolvedLaunchPolicy,
        ResolvedPolicies,
        SurfacePolicyInput,
        resolve_launch_policy,
    )
    from meridian.lib.launch.process.runner import ProcessOutcome, run_harness_process
    from meridian.lib.launch.resolve import (
        ResolvedSkills,
    )
    from meridian.lib.launch.types import (
        LaunchRequest,
        LaunchResult,
        SessionIntent,
        SessionMode,
        build_primary_prompt,
    )


def _explicit_work_id_for_launch(request: LaunchRequest) -> str | None:
    """Resolve a primary's ``--work``; ``current`` names the session's item."""

    from meridian.lib.ops.work_attachment import resolve_current_work_alias

    return resolve_current_work_alias(request.work_id, usage="meridian --work <work_id>")


def _resolve_work_id_for_launch(project_root: Path, request: LaunchRequest) -> str | None:
    """Materialize a primary's explicit ``--work`` before entering the launch layer."""

    from meridian.lib.ops.work_attachment import materialize_launch_work_id

    project_local_root = resolve_project_paths(project_root).root_dir
    return materialize_launch_work_id(
        project_local_root,
        explicit_work_id=_explicit_work_id_for_launch(request),
    )


def _preview_work_id_for_launch(
    request: LaunchRequest,
    *,
    context_work_id: str | None,
) -> str | None:
    """Normalize explicit or inherited work for dry-run preview without creating it."""

    from meridian.lib.ops.work_attachment import preview_launch_work_id

    return preview_launch_work_id(
        explicit_work_id=_explicit_work_id_for_launch(request),
        context_work_id=context_work_id,
    )


def launch_primary(
    *,
    project_root: Path,
    request: LaunchRequest,
    harness_registry: HarnessRegistry,
    hold: ContinueHold | None = None,
) -> LaunchResult:
    """Launch the primary agent process and wait for exit.

    ``hold``: the finished spawn this launch reopens, its lock held; the runner commits
    the next launch to it instead of creating a spawn.
    """

    from meridian.lib.autosync.clones import clone_launch_warning, enclosing_clone
    from meridian.lib.catalog.catalog_session import CatalogSession
    from meridian.lib.config.project_root import resolve_project_root_resolution
    from meridian.lib.context.runtime import resolve_runtime_context
    from meridian.lib.harness.plugin_hosted import is_plugin_hosted
    from meridian.lib.ops.runtime import resolve_runtime_root_for_read

    from .context import (
        RuntimeBindings,
        bind_launch_context,
        compile_prepared_policy_surface,
        prepare_launch_surface,
    )
    from .cwd import inheritable_task_dir
    from .plan import build_primary_launch_runtime, build_primary_spawn_request
    from .process.runner import run_harness_process
    from .types import LaunchResult

    resolved_project_root = resolve_project_root_resolution(project_root).project_root
    explicit_work_id = _explicit_work_id_for_launch(request)
    runtime_root_for_context = resolve_runtime_root_for_read(resolved_project_root)
    runtime_context = resolve_runtime_context(
        project_root=resolved_project_root,
        runtime_root=runtime_root_for_context,
    )
    inherit_ambient_work = request.session_mode.value != "resume"
    inherited_task_dir = (
        None
        if request.session_mode.value == "resume"
        else inheritable_task_dir(
            resolved_project_root,
            str(runtime_context.spawn_id) if runtime_context.spawn_id is not None else None,
        )
    )
    ambient_work_id = (
        None
        if explicit_work_id is not None or not inherit_ambient_work
        else runtime_context.work_id
    )
    resolved_project_paths = resolve_project_paths(resolved_project_root)
    project_state_dir = resolved_project_paths.root_dir
    from meridian.lib.launch.resolution import resolve_launch_inputs

    launch_resolution = resolve_launch_inputs(
        authority_root=resolved_project_root,
        project_state_dir=project_state_dir,
        context_refs=request.context_refs,
        reference_files=request.reference_files,
        reference_copies=request.reference_copies,
        explicit_task_dir=request.task_dir,
        explicit_work_id=explicit_work_id,
        inherited_task_dir=inherited_task_dir,
        from_task_dir=request.from_task_dir,
        from_source_label=request.inherited_overrides.source_label,
        ambient_work_id=ambient_work_id,
        caller_cwd=Path.cwd(),
    )
    launch_task_dir = launch_resolution.task_cwd_resolution.task_cwd
    launch_clone = enclosing_clone(launch_task_dir)
    if launch_clone is not None:
        print(clone_launch_warning(launch_task_dir, launch_clone), file=sys.stderr)
    preview_work_id = _preview_work_id_for_launch(
        request,
        context_work_id=launch_resolution.context_work_id,
    )

    from meridian.lib.config.loader import load_config_with_sources
    from meridian.lib.ops.default_agent import default_agent
    from meridian.lib.ops.mars import try_mars_agent_inventory

    loaded_config = load_config_with_sources(resolved_project_root)
    runtime = build_primary_launch_runtime(
        project_root=resolved_project_root,
        execution_cwd=resolved_project_root,
        config=loaded_config.config,
        dry_run=request.dry_run,
    )
    # Before anything asks for the default agent: this may run the sync that records it.
    mars_agents = try_mars_agent_inventory(
        resolved_project_root,
        sync_if_stale=not request.dry_run and not request.host_sync_handled,
    )
    if request.include_bootstrap_documents and mars_agents is not None:
        from meridian.lib.catalog.bootstrap import BootstrapRegistry

        request = request.model_copy(
            update={
                "supplemental_prompt_documents": (
                    *request.supplemental_prompt_documents,
                    *BootstrapRegistry(mars_agents.root.store).load_all(),
                )
            }
        )
    resolved_work_id = preview_work_id

    runtime = runtime.model_copy(update=launch_resolution.runtime_updates)
    effective_work_id = resolved_work_id or launch_resolution.effective_work_id
    request_updates = dict(launch_resolution.request_updates)
    request_updates["work_id_hint"] = effective_work_id
    spawn_request = build_primary_spawn_request(request=request)
    if launch_resolution.inherited_from_task_dir is not None:
        request_updates["inherited_overrides"] = spawn_request.inherited_overrides.model_copy(
            update={"task_dir": launch_resolution.inherited_from_task_dir.as_posix()}
        )
    request_updates["warning"] = (
        "\n".join(
            warning
            for warning in (
                spawn_request.warning,
                launch_resolution.task_cwd_resolution.warning,
                *launch_resolution.warnings,
            )
            if warning
        )
        or None
    )
    spawn_request = spawn_request.model_copy(update=request_updates)
    prepared_policy = compile_prepared_policy_surface(
        request=spawn_request,
        runtime=runtime,
        project_root=resolved_project_root,
        harness_registry=harness_registry,
        catalog=CatalogSession(resolved_project_root),
        default_agent=lambda: default_agent(loaded_config, resolved_project_root),
        mars_agents=mars_agents,
        dry_run=request.dry_run,
    )
    if not request.dry_run:
        resolved_work_id = _resolve_work_id_for_launch(resolved_project_root, request)
        effective_work_id = resolved_work_id or launch_resolution.effective_work_id
    prepared = prepare_launch_surface(
        request=spawn_request,
        runtime=runtime,
        prepared_policy=prepared_policy,
        mars_agents=mars_agents,
    )
    preview_context = bind_launch_context(
        prepared=prepared,
        bindings=RuntimeBindings(
            launch=LaunchPaths.preview(Path(runtime.runtime_root)),
            runtime_work_id=effective_work_id,
            dry_run=True,
        ),
        runtime=runtime,
        project_root=resolved_project_root,
        harness_registry=harness_registry,
    )
    warning = summarize_composition_warnings(preview_context.warnings)

    from meridian.lib.harness.bundle import get_launch_ports, project_managed_primary_preview
    from meridian.lib.launch.plugin_primary import refuse_unreachable_options, require_terminal

    plugin_ports = get_launch_ports(preview_context.harness.id).plugin_primary
    if plugin_ports is not None:
        refuse_unreachable_options(
            str(preview_context.harness.id),
            {
                "-f": bool(request.reference_files),
                "--skills": bool(request.skills),
                "--goal": request.goal is not None,
                "--network": request.network_overrides.mode is not None,
                "--network-allow": bool(request.network_overrides.allow),
                "--network-deny": bool(request.network_overrides.deny),
                "--autocompact": request.execution_policy.autocompact is not None,
                "--autocompact-pct": request.execution_policy.autocompact_pct is not None,
                "--timeout": request.execution_policy.timeout is not None,
                "--approval confirm": request.execution_policy.approval == "confirm",
            },
            request.passthrough_args,
            plugin_ports,
        )

    chosen_default = prepared_policy.resolved_policy.default_agent
    if request.dry_run:
        launch_plan = project_managed_primary_preview(
            preview_context.harness.id,
            preview_context.binding.spec,
            project_root=resolved_project_root,
        )
        if launch_plan is not None:
            launch_plan = launch_plan.model_copy(update={"requested_model": request.model})
        plugin_held = is_plugin_hosted(preview_context.harness.id)
        return LaunchResult(
            launch_plan=launch_plan,
            plugin_hosted_harness=preview_context.harness.id if plugin_held else None,
            command=() if launch_plan is not None else preview_context.binding.argv,
            permission_report=preview_context.enforcement_report(),
            exit_code=0,
            default_agent=chosen_default,
            continue_ref=None,
            continue_chat_id=None,
            warning=warning,
            terminal_surface_mode=(
                None
                if plugin_held
                else preview_context.harness.contract.capabilities.terminal_surface_mode.value
            ),
            command_cwd=preview_context.binding.child_cwd if plugin_held else None,
            append_instructions=(
                prepared.content.composed_content.append_instructions or None
                if prepared.content.composed_content is not None
                else None
            ),
            user_settings=preview_context.user_settings if plugin_held else (),
            command_env=(
                {
                    **{
                        key: preview_context.binding.environment.final_env[key]
                        for key in ("MERIDIAN_SESSION_ROLE", "_MERIDIAN_HARNESS")
                    },
                    **preview_context.harness.project_launch_env(
                        spec=preview_context.binding.spec,
                        system_prompt_path=LaunchPaths.preview(
                            Path(runtime.runtime_root)
                        ).system_prompt,
                        env=preview_context.binding.environment.final_env,
                        primary_mode=prepared.spawn_access.primary,
                    ),
                }
                if plugin_held
                else {}
            ),
        )

    if plugin_ports is not None:
        require_terminal(str(preview_context.harness.id))
        if warning:
            for line in dict.fromkeys(warning.splitlines()):
                if line:
                    print(f"warning: {line}", file=sys.stderr)
            warning = None

    if chosen_default is not None and chosen_default.source != "builtin":
        print(f"Agent: {chosen_default.describe()}", file=sys.stderr)

    outcome = run_harness_process(
        preview_context,
        harness_registry,
        prepared=prepared,
        hold=hold,
    )
    continue_ref = outcome.resolved_harness_session_id.strip() or None
    merged_warning = "\n".join(item for item in (warning, outcome.warning) if item) or None

    return LaunchResult(
        plugin_hosted_harness=(preview_context.harness.id if plugin_ports is not None else None),
        command=outcome.command,
        exit_code=outcome.exit_code,
        default_agent=chosen_default,
        continue_ref=continue_ref,
        continue_chat_id=outcome.chat_id,
        primary_spawn_id=outcome.primary_spawn_id,
        warning=merged_warning,
        turn_observed=outcome.turn_observed,
        launcher_diagnostics_path=outcome.launcher_diagnostics_path,
    )


def __getattr__(name: str) -> Any:
    """Lazily load launch exports to avoid import-time cycles."""

    mapping: dict[str, tuple[str, str]] = {
        "LaunchRequest": (".types", "LaunchRequest"),
        "LaunchResult": (".types", "LaunchResult"),
        "ProcessOutcome": (".process", "ProcessOutcome"),
        "PreparedLaunchSurface": (".context", "PreparedLaunchSurface"),
        "PreparedPolicySurface": (".context", "PreparedPolicySurface"),
        "ResolvedLaunchPolicy": (".policies", "ResolvedLaunchPolicy"),
        "ResolvedPolicies": (".policies", "ResolvedPolicies"),
        "SurfacePolicyInput": (".policies", "SurfacePolicyInput"),
        "ResolvedSkills": (".resolve", "ResolvedSkills"),
        "RuntimeBindings": (".context", "RuntimeBindings"),
        "SessionIntent": (".types", "SessionIntent"),
        "SessionMode": (".types", "SessionMode"),
        "bind_launch_context": (".context", "bind_launch_context"),
        "compile_prepared_policy_surface": (".context", "compile_prepared_policy_surface"),
        "build_primary_prompt": (".types", "build_primary_prompt"),
        "normalize_system_prompt_passthrough_args": (
            ".command",
            "normalize_system_prompt_passthrough_args",
        ),
        "prepare_launch_surface": (".context", "prepare_launch_surface"),
        "resolve_launch_policy": (".policies", "resolve_launch_policy"),
        "run_harness_process": (".process", "run_harness_process"),
    }
    try:
        module_name, attr_name = mapping[name]
    except KeyError as exc:
        raise AttributeError(name) from exc

    from importlib import import_module

    module = import_module(module_name, __name__)
    value = getattr(module, attr_name)
    globals()[name] = value
    return value


__all__ = [
    "LaunchRequest",
    "LaunchResult",
    "PreparedLaunchSurface",
    "PreparedPolicySurface",
    "ProcessOutcome",
    "ResolvedLaunchPolicy",
    "ResolvedPolicies",
    "ResolvedSkills",
    "RuntimeBindings",
    "SessionIntent",
    "SessionMode",
    "SurfacePolicyInput",
    "bind_launch_context",
    "build_primary_prompt",
    "compile_prepared_policy_surface",
    "launch_primary",
    "normalize_system_prompt_passthrough_args",
    "prepare_launch_surface",
    "resolve_launch_policy",
    "run_harness_process",
]
