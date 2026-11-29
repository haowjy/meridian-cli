from __future__ import annotations

from contextlib import AbstractContextManager
from dataclasses import dataclass
from typing import Annotated, Literal, get_args

from pydantic import BaseModel, BeforeValidator, ConfigDict

from meridian.lib.state.json_doc import mutate_model, read_model, write_model
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn_aggregate import (
    PublishedArtifactUnavailable,
    published_artifact_lock,
)
from meridian.lib.utils.json_shapes import is_object_sequence

ActivityState = Literal["starting", "idle", "turn_active", "waiting", "finalizing"]
TurnActivity = Literal["idle", "turn_active", "waiting"]
"""What a harness runtime reports: a turn edge, or a mid-turn wait on the person."""


def _positive_int_or_none(value: object) -> object:
    return value if isinstance(value, int) and not isinstance(value, bool) and value > 0 else None


def _int_or_none(value: object) -> object:
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _nonnegative_float_or_none(value: object) -> object:
    if isinstance(value, bool) or not isinstance(value, int | float):
        return None
    normalized = float(value)
    return normalized if normalized >= 0.0 else None


def _activity_or_none(value: object) -> object:
    if not isinstance(value, str):
        return None
    normalized = value.strip().lower()
    return normalized if normalized in get_args(ActivityState) else None


def _text_or_none(value: object) -> object:
    if not isinstance(value, str):
        return None
    return value.strip() or None


def _command_or_none(value: object) -> object:
    if not is_object_sequence(value):
        return None
    command: list[str] = []
    for token in value:
        if not isinstance(token, str) or not token.strip():
            return None
        command.append(token.strip())
    return tuple(command) or None


type _PositiveInt = Annotated[int | None, BeforeValidator(_positive_int_or_none)]
type _OptionalInt = Annotated[int | None, BeforeValidator(_int_or_none)]
type _NonnegativeFloat = Annotated[float | None, BeforeValidator(_nonnegative_float_or_none)]
type _OptionalActivity = Annotated[ActivityState | None, BeforeValidator(_activity_or_none)]
type _OptionalText = Annotated[str | None, BeforeValidator(_text_or_none)]
type _OptionalCommand = Annotated[tuple[str, ...] | None, BeforeValidator(_command_or_none)]


class PrimaryMetadata(BaseModel):
    """Canonical schema for primary_meta.json."""

    model_config = ConfigDict(frozen=True, strict=True, extra="ignore")

    managed_backend: bool
    launcher_pid: _PositiveInt = None
    launcher_birth_epoch: _NonnegativeFloat = None
    backend_pid: _PositiveInt = None
    backend_birth_epoch: _NonnegativeFloat = None
    tui_pid: _PositiveInt = None
    tui_birth_epoch: _NonnegativeFloat = None
    backend_port: _PositiveInt = None
    activity: _OptionalActivity = None
    harness_session_id: _OptionalText = None
    command: _OptionalCommand = None
    launch_cwd: _OptionalText = None
    started_at_epoch: _NonnegativeFloat = None
    ended_at_epoch: _NonnegativeFloat = None
    exit_code: _OptionalInt = None
    runtime_kind: _OptionalText = None
    runtime_path: _OptionalText = None
    runtime_version: _OptionalText = None
    session_dir: _OptionalText = None
    auth_policy: _OptionalText = None


@dataclass(frozen=True)
class PrimarySurfaceMetadata:
    """Projection for spawn list/show surfaces."""

    managed_backend: bool
    activity: str | None
    backend_pid: int | None
    tui_pid: int | None
    backend_port: int | None
    harness_session_id: str | None
    command: tuple[str, ...] | None
    launch_cwd: str | None
    started_at_epoch: float | None
    ended_at_epoch: float | None
    exit_code: int | None
    runtime_kind: str | None
    runtime_path: str | None
    runtime_version: str | None
    session_dir: str | None
    auth_policy: str | None


def read_primary_metadata(launch: LaunchPaths) -> PrimaryMetadata | None:

    return read_model(launch.primary_meta, PrimaryMetadata)


def write_primary_metadata(
    launch: LaunchPaths,
    metadata: PrimaryMetadata,
    *,
    guarded: bool = False,
) -> bool:
    """Atomic write via tmp+rename. ``guarded`` writes under the published-artifact
    lock and returns False once the published spawn is gone."""

    path = launch.primary_meta
    if not guarded:
        write_model(path, metadata)
        return True
    try:
        mutate_model(
            path,
            PrimaryMetadata,
            lambda _current: (metadata, None),
            lock=_artifact_lock(launch),
        )
    except PublishedArtifactUnavailable:
        return False
    return True


def _artifact_lock(launch: LaunchPaths) -> AbstractContextManager[None]:
    return published_artifact_lock(launch.runtime_root, launch.spawn_id)


def write_native_primary_metadata(launch: LaunchPaths, metadata: PrimaryMetadata) -> bool:
    """The native runner's write: every field from ``metadata`` except ``activity`` when it
    is ``None``. Then the activity a runtime reported stays, and a ``starting`` the runner
    wrote before the TUI existed ends (unknown until the runtime reports). Returns False once
    the published spawn is gone."""

    def merge(current: PrimaryMetadata | None) -> tuple[PrimaryMetadata, None]:
        if metadata.activity is not None or current is None:
            return metadata, None
        kept = None if current.activity == "starting" else current.activity
        return metadata.model_copy(update={"activity": kept}), None

    try:
        mutate_model(launch.primary_meta, PrimaryMetadata, merge, lock=_artifact_lock(launch))
    except PublishedArtifactUnavailable:
        return False
    return True


def record_turn_activity(launch: LaunchPaths, activity: TurnActivity) -> bool:
    """Set a native primary's ``activity`` from its runtime's turn edge; True when written.

    ``finalizing`` (the runner saw the TUI exit) wins over a report that arrives late. A
    primary with no file yet (its runner writes none) gets one holding only the activity."""

    def update(current: PrimaryMetadata | None) -> tuple[PrimaryMetadata | None, bool]:
        if current is None:
            return PrimaryMetadata(managed_backend=False, activity=activity), True
        if current.activity in {"finalizing", activity}:
            return None, False
        return current.model_copy(update={"activity": activity}), True

    try:
        _, written = mutate_model(
            launch.primary_meta, PrimaryMetadata, update, lock=_artifact_lock(launch)
        )
    except PublishedArtifactUnavailable:
        return False
    return written


def read_primary_surface_metadata(launch: LaunchPaths) -> PrimarySurfaceMetadata:

    metadata = read_primary_metadata(launch)
    if metadata is None:
        return PrimarySurfaceMetadata(
            managed_backend=False,
            activity=None,
            backend_pid=None,
            tui_pid=None,
            backend_port=None,
            harness_session_id=None,
            command=None,
            launch_cwd=None,
            started_at_epoch=None,
            ended_at_epoch=None,
            exit_code=None,
            runtime_kind=None,
            runtime_path=None,
            runtime_version=None,
            session_dir=None,
            auth_policy=None,
        )
    return PrimarySurfaceMetadata(
        managed_backend=metadata.managed_backend,
        activity=metadata.activity,
        backend_pid=metadata.backend_pid,
        tui_pid=metadata.tui_pid,
        backend_port=metadata.backend_port,
        harness_session_id=metadata.harness_session_id,
        command=metadata.command,
        launch_cwd=metadata.launch_cwd,
        started_at_epoch=metadata.started_at_epoch,
        ended_at_epoch=metadata.ended_at_epoch,
        exit_code=metadata.exit_code,
        runtime_kind=metadata.runtime_kind,
        runtime_path=metadata.runtime_path,
        runtime_version=metadata.runtime_version,
        session_dir=metadata.session_dir,
        auth_policy=metadata.auth_policy,
    )


def read_primary_harness_session_id(launch: LaunchPaths) -> str | None:

    metadata = read_primary_metadata(launch)
    if metadata is None:
        return None
    return metadata.harness_session_id


def is_managed_primary(launch: LaunchPaths) -> bool:

    metadata = read_primary_metadata(launch)
    return bool(metadata is not None and metadata.managed_backend)


__all__ = [
    "ActivityState",
    "PrimaryMetadata",
    "PrimarySurfaceMetadata",
    "TurnActivity",
    "is_managed_primary",
    "read_primary_harness_session_id",
    "read_primary_metadata",
    "read_primary_surface_metadata",
    "record_turn_activity",
    "write_native_primary_metadata",
    "write_primary_metadata",
]
