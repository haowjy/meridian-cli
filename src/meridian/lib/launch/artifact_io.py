from __future__ import annotations

import json
import os
from contextlib import suppress
from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal

import structlog

from meridian.lib.core.clock import Clock, RealClock
from meridian.lib.core.types import HarnessId
from meridian.lib.launch.composition import (
    ProjectionChannels,
    ReferenceRouting,
    build_inline_file_contributions,
    build_reference_routing,
)
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.state.atomic import append_text_line
from meridian.lib.state.native_identity import NativeIdentityError
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn_aggregate import mutate_published_spawn_artifact

if TYPE_CHECKING:
    from meridian.lib.launch.context import LaunchContext


logger = structlog.get_logger(__name__)


def append_runner_lifecycle_event(
    launch: LaunchPaths,
    *,
    clock: Clock,
    event: str,
    phase: str,
    **details: object,
) -> None:

    payload = {
        "event": event,
        "timestamp": clock.utc_now_iso(),
        "pid": os.getpid(),
        "phase": phase,
        **details,
    }
    try:
        mutate_published_spawn_artifact(
            launch.runtime_root,
            launch.spawn_id,
            lambda: append_text_line(
                launch.runner_lifecycle,
                json.dumps(payload, separators=(",", ":"), sort_keys=True) + "\n",
            ),
        )
    except Exception:
        logger.warning("Failed to append runner lifecycle evidence.", exc_info=True)


@dataclass(frozen=True)
class LifecycleLog:
    """Destination and clock for runner-owned lifecycle evidence."""

    launch: LaunchPaths
    clock: Clock

    @classmethod
    def for_launch(cls, launch: LaunchPaths, *, clock: Clock | None = None) -> LifecycleLog:
        return cls(launch, clock if clock is not None else RealClock())

    def __call__(self, *, event: str, phase: str, **details: object) -> None:
        append_runner_lifecycle_event(
            self.launch,
            clock=self.clock,
            event=event,
            phase=phase,
            **details,
        )


def record_identity_failure(
    error: NativeIdentityError,
    *,
    lifecycle: LifecycleLog,
    phase: str,
) -> None:
    lifecycle(event=error.failure_code, phase=phase, **error.lifecycle_fields())


ProjectionSurface = Literal["primary", "spawn"]


def _resolve_reference_routing(launch_context: LaunchContext) -> tuple[ReferenceRouting, ...]:
    projected = launch_context.projected_content
    if projected is not None:
        return projected.reference_routing

    reference_items = launch_context.binding.run_params.reference_items
    if not reference_items:
        return ()
    return build_reference_routing(reference_items)


def _fallback_projection_channels(
    *,
    launch_context: LaunchContext,
    reference_routing: tuple[ReferenceRouting, ...],
) -> ProjectionChannels:
    harness_id = launch_context.harness.id
    has_append_system_prompt = bool(
        (launch_context.binding.run_params.appended_system_prompt or "").strip()
    )
    has_native_injection = any(route.routing == "native-injection" for route in reference_routing)

    if harness_id == HarnessId.CLAUDE:
        if has_append_system_prompt:
            return ProjectionChannels(
                system_instruction="append-system-prompt",
                user_task_prompt="inline",
                task_context="inline",
            )
        return ProjectionChannels(
            system_instruction="inline",
            user_task_prompt="inline",
            task_context="inline",
        )

    return ProjectionChannels(
        system_instruction="inline",
        user_task_prompt="inline",
        task_context="native-injection" if has_native_injection else "inline",
    )


def _resolve_projection_channels(
    *,
    launch_context: LaunchContext,
    reference_routing: tuple[ReferenceRouting, ...],
) -> ProjectionChannels:
    projected = launch_context.projected_content
    if projected is not None:
        return projected.channels
    return _fallback_projection_channels(
        launch_context=launch_context,
        reference_routing=reference_routing,
    )


def _write_inline_file_reference_byte_accounting(
    *,
    launch: LaunchPaths,
    launch_context: LaunchContext,
    reference_routing: tuple[ReferenceRouting, ...],
) -> None:
    reference_items = launch_context.binding.run_params.reference_items
    if not reference_items:
        return
    contributions = build_inline_file_contributions(reference_items, reference_routing)
    if not contributions:
        return

    payload = {
        "total_inline_file_bytes": sum(contribution.byte_count for contribution in contributions),
        "inline_file_references_by_size": [
            contribution.to_dict() for contribution in contributions
        ],
    }
    atomic_write_text(
        launch.inline_reference_bytes,
        json.dumps(payload, indent=2) + "\n",
        permissions=PRIVATE_FILE_MODE,
    )


def write_projection_artifacts(
    *,
    launch: LaunchPaths,
    launch_context: LaunchContext,
    surface: ProjectionSurface,
) -> None:

    projected = launch_context.projected_content
    run_params = launch_context.binding.run_params
    # The appended prompt is what the harness receives (Claude reads this file
    # through --append-system-prompt-file). It extends the projected system
    # prompt with additions made after projection, such as the source-edit
    # directory instruction.
    system_prompt = (run_params.appended_system_prompt or "").strip()
    if projected is not None:
        starting_prompt = projected.user_turn_content.strip()
    else:
        user_turn = (run_params.user_turn_content or "").strip()
        starting_prompt = user_turn or run_params.prompt.strip()

    if system_prompt:
        atomic_write_text(launch.system_prompt, system_prompt, permissions=PRIVATE_FILE_MODE)
    if starting_prompt:
        atomic_write_text(launch.starting_prompt, starting_prompt, permissions=PRIVATE_FILE_MODE)
    with suppress(FileNotFoundError):
        launch.legacy_prompt.unlink()
    for path, content in launch_context.harness.launch_files(launch_context.binding.spec).items():
        atomic_write_text(path, content)

    reference_routing = _resolve_reference_routing(launch_context)
    if reference_routing:
        atomic_write_text(
            launch.references,
            json.dumps([route.to_dict() for route in reference_routing], indent=2) + "\n",
            permissions=PRIVATE_FILE_MODE,
        )
    _write_inline_file_reference_byte_accounting(
        launch=launch,
        launch_context=launch_context,
        reference_routing=reference_routing,
    )

    channels = _resolve_projection_channels(
        launch_context=launch_context,
        reference_routing=reference_routing,
    )
    manifest_payload: dict[str, object] = {
        "harness": launch_context.harness.id.value,
        "surface": surface,
        "channels": channels.to_dict(),
        "permission_report": [line.to_wire() for line in launch_context.enforcement_report()],
    }
    if launch_context.cache_env:
        manifest_payload["cache_env"] = dict(launch_context.cache_env)
    atomic_write_text(
        launch.projection_manifest,
        json.dumps(manifest_payload, indent=2) + "\n",
        permissions=PRIVATE_FILE_MODE,
    )
