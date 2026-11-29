from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

from meridian.lib.bootstrap import project_state, runtime_state
from meridian.lib.bootstrap.project_state import ProjectLayoutSnapshot
from meridian.lib.config.loader import load_config
from meridian.lib.config.models import MeridianConfig
from meridian.lib.core.caller_boundary import sandboxed_state_write_error
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.runtime import (
    RuntimeAuthoritySnapshot,
    resolve_project_authority,
    resolve_runtime_authority_for_read,
    resolve_runtime_authority_for_write,
)
from meridian.lib.state.project_identity import (
    ensure_project_identity,
    nearest_ancestor_project_marker,
    project_identity_was_created,
    record_project_root,
    resolve_project_identity,
)
from meridian.lib.state.runtime_root import runtime_override_root

if TYPE_CHECKING:
    from meridian.lib.spawn.lifecycle import SpawnLifecycleService
    from meridian.lib.spawn.service import SpawnApplicationService


@dataclass(frozen=True)
class ProjectReadContext:
    authority: RuntimeAuthoritySnapshot
    project_root: Path
    layout: ProjectLayoutSnapshot
    config: MeridianConfig | None
    notice: str | None


@dataclass(frozen=True)
class RuntimeReadContext(ProjectReadContext):
    runtime_root: Path | None


@dataclass(frozen=True)
class ProjectWriteContext(ProjectReadContext):
    project_dirs_ensured: bool = True


@dataclass(frozen=True)
class RuntimeWriteContext(RuntimeReadContext):
    project_dirs_ensured: bool = True
    runtime_dirs_ensured: bool = True


def _materialization_notice(authority: RuntimeAuthoritySnapshot) -> str | None:
    if authority.identity_tier != "adhoc" or not authority.identity_created:
        return None
    init = command_for_reader("meridian init", project=authority.project_root)
    notice = (
        f"meridian: {authority.project_root.as_posix()} has no meridian.toml; "
        f"state is kept for this path only. Run '{init}' to share it."
    )
    nearest_marker = nearest_ancestor_project_marker(authority.project_root)
    if nearest_marker is not None:
        notice += f" (nearest project: {nearest_marker.as_posix()})"
    return notice


def _record_committed_root(authority: RuntimeAuthoritySnapshot) -> None:
    # As a write's `ensure_project_identity` does, which a runtime override skips.
    if (
        authority.identity_tier == "committed"
        and authority.project_id is not None
        and runtime_override_root(authority.project_root) is None
    ):
        record_project_root(authority.project_root, authority.project_id)


def prepare_for_project_read(project_root: Path) -> ProjectReadContext:

    authority = resolve_project_authority(project_root)
    _record_committed_root(authority)
    return ProjectReadContext(
        authority=authority,
        project_root=authority.project_root,
        layout=project_state.resolve_layout(authority.project_root),
        config=load_config(authority.project_root, authority=authority),
        notice=None,
    )


def prepare_for_runtime_read(
    project_root: Path,
) -> RuntimeReadContext:

    authority = resolve_runtime_authority_for_read(project_root)
    _record_committed_root(authority)
    project_context = ProjectReadContext(
        authority=authority,
        project_root=authority.project_root,
        layout=project_state.resolve_layout(authority.project_root),
        config=load_config(authority.project_root, authority=authority),
        notice=None,
    )
    return RuntimeReadContext(
        authority=authority,
        project_root=project_context.project_root,
        layout=project_context.layout,
        config=project_context.config,
        notice=None,
        runtime_root=authority.runtime_root,
    )


def prepare_for_project_write(project_root: Path) -> ProjectWriteContext:

    authority = resolve_project_authority(project_root)
    prior = resolve_project_identity(authority.project_root)
    identity = ensure_project_identity(authority.project_root)
    authority = authority.model_copy(
        update={
            "project_id": identity.id,
            "identity_created": project_identity_was_created(prior, identity),
        }
    )
    project_state.ensure_project_dirs(authority.project_root)
    return ProjectWriteContext(
        authority=authority,
        project_root=authority.project_root,
        layout=project_state.resolve_layout(authority.project_root),
        config=load_config(authority.project_root, authority=authority),
        notice=_materialization_notice(authority),
    )


def prepare_for_runtime_write(
    project_root: Path,
) -> RuntimeWriteContext:

    authority = resolve_runtime_authority_for_write(project_root)
    try:
        project_state.ensure_project_dirs(authority.project_root)
        runtime_root = runtime_state.ensure_runtime_root(
            authority.project_root,
            authority=authority,
        )
        runtime_state.ensure_runtime_dirs(runtime_root)
    except OSError as error:
        if (explained := sandboxed_state_write_error(error)) is not None:
            raise explained from error
        raise
    return RuntimeWriteContext(
        authority=authority.model_copy(update={"runtime_root": runtime_root}),
        project_root=authority.project_root,
        layout=project_state.resolve_layout(authority.project_root),
        config=load_config(authority.project_root, authority=authority),
        notice=_materialization_notice(authority),
        runtime_root=runtime_root,
    )


def build_spawn_application_service(
    prepared: RuntimeWriteContext,
    *,
    lifecycle: SpawnLifecycleService | None = None,
) -> SpawnApplicationService:

    runtime_root = prepared.runtime_root
    if runtime_root is None:
        raise ValueError("Prepared runtime context is missing runtime root.")
    return build_spawn_application_service_from_roots(
        prepared.project_root,
        runtime_root,
        lifecycle=lifecycle,
    )


def build_spawn_lifecycle_service_from_roots(
    project_root: Path,
    runtime_root: Path,
    *,
    lifecycle: SpawnLifecycleService | None = None,
) -> SpawnLifecycleService:

    if lifecycle is not None:
        return lifecycle
    from meridian.lib.hooks.dispatch import get_hook_dispatcher
    from meridian.lib.spawn.lifecycle import SpawnLifecycleService

    dispatcher = get_hook_dispatcher(project_root, runtime_root)
    return SpawnLifecycleService(
        runtime_root, hooks=[dispatcher] if dispatcher is not None else None
    )


def build_spawn_application_service_from_roots(
    project_root: Path,
    runtime_root: Path,
    *,
    lifecycle: SpawnLifecycleService | None = None,
) -> SpawnApplicationService:

    from meridian.lib.spawn.service import SpawnApplicationService

    lifecycle_service = build_spawn_lifecycle_service_from_roots(
        project_root,
        runtime_root,
        lifecycle=lifecycle,
    )
    return SpawnApplicationService(runtime_root, lifecycle_service)
