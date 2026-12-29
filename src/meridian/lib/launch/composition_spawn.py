"""Spawn launch composition: prepare once, bind per spawn_id/env pass."""

from __future__ import annotations

from collections.abc import Mapping
from pathlib import Path

from meridian.lib.autosync.clones import require_outside_clone
from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.catalog.model_aliases import MarsResultCache
from meridian.lib.config.project_paths import ProjectConfigPaths
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.launch.context import (
    LaunchContext,
    PreparedLaunchSurface,
    RuntimeBindings,
    bind_launch_context,
    compile_prepared_policy_surface,
    prepare_launch_surface,
)
from meridian.lib.launch.request import LaunchRuntime, SpawnRequest
from meridian.lib.ops.default_agent import spawn_default_agent
from meridian.lib.ops.mars import try_mars_agent_inventory


def compose_spawn_launch_surface(
    *,
    request: SpawnRequest,
    runtime: LaunchRuntime,
    harness_registry: HarnessRegistry,
    dry_run: bool,
    sync_mars: bool,
    runtime_work_id: str | None = None,
    cache: MarsResultCache | None = None,
) -> PreparedLaunchSurface:
    """*sync_mars*: sync first when the project's ``.mars/machine.lock`` host row is stale. A
    preview composed read-only (*dry_run*) for a real launch still syncs: a foreground spawn
    launches with the surface the preview composed."""

    resolved_config_root = Path(runtime.resolved_config_root).expanduser().resolve()
    resolved_requested_task_cwd = (
        Path(runtime.resolved_requested_task_cwd).expanduser().resolve()
        if runtime.resolved_requested_task_cwd is not None
        else Path(runtime.resolved_control_root).expanduser().resolve()
    )
    require_outside_clone(resolved_requested_task_cwd)
    project_paths = ProjectConfigPaths(
        project_root=resolved_config_root,
        execution_cwd=resolved_requested_task_cwd,
    )
    catalog = CatalogSession(project_paths.project_root, cache=cache)
    mars_agents = try_mars_agent_inventory(project_paths.project_root, sync_if_stale=sync_mars)
    prepared_policy = compile_prepared_policy_surface(
        request=request,
        runtime=runtime,
        project_root=project_paths.project_root,
        harness_registry=harness_registry,
        catalog=catalog,
        default_agent=lambda: spawn_default_agent(runtime.resolved_runtime_overrides.agent),
        mars_agents=mars_agents,
        dry_run=dry_run,
    )
    return prepare_launch_surface(
        request=request,
        runtime=runtime,
        prepared_policy=prepared_policy,
        mars_agents=mars_agents,
    )


def bind_spawn_launch_context(
    *,
    prepared: PreparedLaunchSurface,
    bindings: RuntimeBindings,
    runtime: LaunchRuntime,
    harness_registry: HarnessRegistry,
    plan_overrides: Mapping[str, str] | None = None,
) -> LaunchContext:

    resolved_config_root = Path(runtime.resolved_config_root).expanduser().resolve()
    merged_bindings = RuntimeBindings(
        launch=bindings.launch,
        runtime_work_id=bindings.runtime_work_id,
        chat_id=bindings.chat_id,
        precreated=bindings.precreated,
        plan_overrides=dict(plan_overrides or bindings.plan_overrides),
        dry_run=bindings.dry_run,
    )
    return bind_launch_context(
        prepared=prepared,
        bindings=merged_bindings,
        runtime=runtime,
        project_root=resolved_config_root,
        harness_registry=harness_registry,
    )


__all__ = [
    "bind_spawn_launch_context",
    "compose_spawn_launch_surface",
]
