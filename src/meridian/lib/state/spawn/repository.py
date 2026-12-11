"""Spawn state-file (v3, v4, v5) persistence helpers.

The helpers in this module persist one ``state.json`` per spawn under the
runtime spawns directory.
"""

from __future__ import annotations

import json
import os
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from enum import Enum, auto
from pathlib import Path
from typing import Any, Literal, Self, cast
from uuid import uuid4

from pydantic import (
    SerializerFunctionWrapHandler,
    ValidationError,
    model_serializer,
    model_validator,
)

from meridian.lib.core.domain import TERMINAL_SPAWN_STATUSES
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.locking import lock_file
from meridian.lib.state.history_changes import HistoryChanges, HistorySource
from meridian.lib.state.paths import LaunchPaths, launch_archive
from meridian.lib.state.spawn.model import SpawnRecord, SpawnStateFields
from meridian.lib.utils.json_shapes import json_object

MAX_STATE_VERSION = 5
OBSOLETE_BOUNDARY_FIELDS = frozenset(
    {"entry_chat_id", "exit_chat_id", "exit_identity", "trampoline_successor_id"}
)
V4_ONLY_FIELDS = ("launch", "prior_usage", "owed_launches")
OBSOLETE_SPAWN_REMEDY = (
    "run `uvx --from meridian-cli==0.29.15 meridian doctor` in this project; "
    "after upgrading run "
    "`meridian session index rebuild --metadata-only`"
)


class StoredSpawnState(SpawnStateFields):
    """On-disk ``state.json`` representation: v3, v4 (``launch``), or v5 (``launch_policy_hash``).

    The prompt body is stored separately in ``starting-prompt.md``; this model
    keeps only ``prompt_length`` metadata so state reads can stay lightweight.
    """

    v: Literal[3, 4, 5]
    prompt_length: int | None = None

    @model_validator(mode="after")
    def require_terminal_facts(self) -> Self:
        """Keep terminal status and its required facts one atomic persisted meaning."""

        if (self.status in TERMINAL_SPAWN_STATUSES) != (self.terminal is not None):
            raise ValueError("terminal status and terminal facts must appear together")
        if self.v == 3 and (self.launch is not None or self.launch_policy_hash is not None):
            raise ValueError("state v3 cannot carry launch or launch_policy_hash")
        if self.v == 4 and (self.launch is None or self.launch_policy_hash is not None):
            raise ValueError("state v4 requires launch and cannot carry launch_policy_hash")
        if self.v == 5 and self.launch_policy_hash is None:
            raise ValueError("state v5 requires launch_policy_hash")
        return self

    @model_serializer(mode="wrap")
    def _omit_absent_version_fields(self, handler: SerializerFunctionWrapHandler) -> dict[str, Any]:
        """Omit fields not present in the row's version so older readers don't see unknown keys."""
        data = cast("dict[str, Any]", handler(self))
        if self.launch is None:
            for name in V4_ONLY_FIELDS:
                data.pop(name, None)
            if isinstance(data.get("terminal"), dict):
                data["terminal"].pop("harness_cumulative", None)
        if self.launch_policy_hash is None:
            data.pop("launch_policy_hash", None)
        if self.launch_policy_snapshot is None:
            data.pop("launch_policy_snapshot", None)
        return data


@dataclass(frozen=True)
class SpawnStateQuarantineReport:
    """Observable report for a persisted row that cannot be interpreted."""

    spawn_id: str
    state_path: Path
    validation_errors: tuple[object, ...]
    obsolete: bool = False
    historical: bool = False
    # Set when a later build wrote the row (``v`` above the supported version): its state
    # version and the two chat fields as written. None for every other quarantine.
    newer_version: int | None = None
    chat_id: str | None = None
    current_chat_id: str | None = None

    @property
    def newer_chat_ids(self) -> frozenset[str]:
        """The chats a newer row names, for observer checks that need no order."""
        return frozenset(chat for chat in (self.chat_id, self.current_chat_id) if chat)


class SpawnStateQuarantined(ValueError):
    """Raised consistently by single-row and collection reads for invalid state."""

    def __init__(self, report: SpawnStateQuarantineReport) -> None:
        self.report = report
        super().__init__(f"Spawn state quarantined: {report.state_path}")


class SpawnStateObsolete(SpawnStateQuarantined):
    """An old row that needs the 0.29 repair before this build can read it."""

    def __init__(self, report: SpawnStateQuarantineReport) -> None:
        super().__init__(report)
        self.args = (f"{self}; {OBSOLETE_SPAWN_REMEDY}",)


class SpawnStateHistorical(SpawnStateQuarantined):
    """A retired historical archive row (``record_mode == 'historical'``)."""

    def __init__(self, report: SpawnStateQuarantineReport) -> None:
        super().__init__(report)
        self.args = (f"{self}; historical archive spawn records are no longer supported",)


class SpawnStateNewer(SpawnStateQuarantined):
    """A row a later build wrote: this build can neither read nor rewrite it."""

    def __init__(self, report: SpawnStateQuarantineReport) -> None:
        self.report = report
        ValueError.__init__(
            self,
            f"Spawn state {report.state_path} was written by a newer Meridian "
            f"(state v{report.newer_version}); use that build to inspect or continue it",
        )


class QuarantinedChatIdStatus(Enum):
    """Non-value outcomes from a quarantined row's lenient chat-id read."""

    UNREADABLE = auto()
    NO_CHAT_ID = auto()


type QuarantinedChatIdRead = str | QuarantinedChatIdStatus


def read_quarantined_chat_id(report: SpawnStateQuarantineReport) -> QuarantinedChatIdRead:
    """Leniently read a quarantined row's top-level current chat identity."""

    try:
        payload = json_object(json.loads(report.state_path.read_text(encoding="utf-8")))
    except (OSError, ValueError):
        return QuarantinedChatIdStatus.UNREADABLE
    if payload is None:
        return QuarantinedChatIdStatus.UNREADABLE
    current_chat_id = payload.get("current_chat_id")
    return (
        current_chat_id if isinstance(current_chat_id, str) else QuarantinedChatIdStatus.NO_CHAT_ID
    )


@dataclass(frozen=True)
class Decline:
    """A locked mutator's decision to preserve the current state."""

    reason: str


@dataclass(frozen=True)
class Applied:
    """A locked mutation that persisted one atomic before/after transition."""

    before: SpawnRecord
    after: SpawnRecord


@dataclass(frozen=True)
class Declined:
    """A locked mutation that preserved its authoritative snapshot."""

    snapshot: SpawnRecord
    reason: str


@dataclass(frozen=True)
class Missing:
    """The spawn did not exist when the mutation lock was held."""


type LockedMutationResult = Applied | Declined | Missing


def _spawn_dir(spawns_dir: Path, spawn_id: str) -> Path:
    return spawns_dir / spawn_id


def _state_path(spawns_dir: Path, spawn_id: str) -> Path:
    return _spawn_dir(spawns_dir, spawn_id) / "state.json"


def spawn_lock_path(spawns_dir: Path, spawn_id: str) -> Path:
    """Return the stable external-writer lock for one published spawn."""
    return spawns_dir.parent / "locks" / "spawns" / f"{spawn_id}.lock"


def record_to_stored_state(
    record: SpawnRecord,
) -> StoredSpawnState:
    """Convert a spawn projection to on-disk state without prompt body.

    ``v`` follows ``launch``: older builds read v3 and quarantine v4, so only a writer
    that holds the launch lock (proving no older runner is alive) ever sets ``launch``,
    and a row without one stays v3 and carries none of the v4 fields.
    """

    version = 5 if record.launch_policy_hash is not None else 4 if record.launch is not None else 3
    return StoredSpawnState.model_validate(
        {
            **record.model_dump(exclude={"prompt"}),
            "v": version,
            "prompt_length": len(record.prompt) if record.prompt is not None else None,
        }
    )


def stored_state_to_record(
    stored: StoredSpawnState,
    prompt: str | None = None,
) -> SpawnRecord:
    """Convert on-disk state to a ``SpawnRecord`` projection."""

    return SpawnRecord.model_validate(
        {**stored.model_dump(exclude={"v", "prompt_length"}), "prompt": prompt}
    )


def read_launch_archive(runtime_root: Path, spawn_id: str, n: int) -> SpawnRecord | None:
    """Launch ``n``'s finished row as archived by the holder that started launch ``n+1``."""

    try:
        text = launch_archive(runtime_root, spawn_id, n).read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    return stored_state_to_record(StoredSpawnState.model_validate_json(text))


def read_prompt(launch: LaunchPaths) -> str | None:
    """Read a launch's starting prompt body, if present."""

    try:
        return launch.starting_prompt.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None


def _str_or_none(value: object) -> str | None:
    return value if isinstance(value, str) else None


def _read_stored_state(spawns_dir: Path, spawn_id: str) -> StoredSpawnState | None:
    path = _state_path(spawns_dir, spawn_id)
    try:
        try:
            parsed: object = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(parsed, dict):
                raise ValueError("spawn state root must be an object")
            raw = cast("dict[str, Any]", parsed)
            version = raw.get("v")
            if (
                isinstance(version, int)
                and not isinstance(version, bool)
                and version > MAX_STATE_VERSION
            ):
                raise SpawnStateNewer(
                    SpawnStateQuarantineReport(
                        spawn_id=spawn_id,
                        state_path=path,
                        validation_errors=(
                            {"type": "newer_format", "loc": ("v",), "msg": f"state v{version}"},
                        ),
                        newer_version=version,
                        chat_id=_str_or_none(raw.get("chat_id")),
                        current_chat_id=_str_or_none(raw.get("current_chat_id")),
                    )
                )
            if raw.get("v", 2) == 2 or OBSOLETE_BOUNDARY_FIELDS.intersection(raw):
                raise SpawnStateObsolete(
                    SpawnStateQuarantineReport(
                        spawn_id=spawn_id, state_path=path, validation_errors=(), obsolete=True
                    )
                )
            if raw.get("record_mode") == "historical":
                raise SpawnStateHistorical(
                    SpawnStateQuarantineReport(
                        spawn_id=spawn_id,
                        state_path=path,
                        validation_errors=(
                            {
                                "type": "retired_format",
                                "loc": ("record_mode",),
                                "msg": "Historical archive spawn records are no longer supported",
                            },
                        ),
                        historical=True,
                    )
                )
            stored = StoredSpawnState.model_validate(raw)
            if stored.id != spawn_id:
                raise SpawnStateQuarantined(
                    SpawnStateQuarantineReport(
                        spawn_id=spawn_id,
                        state_path=path,
                        validation_errors=(
                            {
                                "type": "identity_mismatch",
                                "loc": ("id",),
                                "msg": "Spawn state ID does not match its directory",
                            },
                        ),
                    )
                )
            return stored
        except SpawnStateQuarantined:
            raise
        except ValueError as exc:
            if isinstance(exc, ValidationError):
                errors: tuple[object, ...] = tuple(exc.errors(include_url=False))
            else:
                errors = (
                    {
                        "type": "json_invalid",
                        "loc": (),
                        "msg": str(exc),
                    },
                )
            report = SpawnStateQuarantineReport(
                spawn_id=spawn_id,
                state_path=path,
                validation_errors=errors,
            )
            raise SpawnStateQuarantined(report) from exc
    except FileNotFoundError:
        return None


def read_state(
    spawns_dir: Path,
    spawn_id: str,
    *,
    include_prompt: bool = True,
) -> SpawnRecord | None:
    """Read ``spawns/<id>/state.json`` and reconstruct a spawn record.

    List and filter paths should pass ``include_prompt=False`` so large
    ``starting-prompt.md`` bodies are not read unless a caller needs them.
    """

    stored = _read_stored_state(spawns_dir, spawn_id)
    if stored is None:
        return None
    prompt = read_prompt(LaunchPaths.for_row(spawns_dir.parent, stored)) if include_prompt else None
    return stored_state_to_record(stored, prompt=prompt)


def _write_state(spawns_dir: Path, record: SpawnRecord) -> None:
    """Persist a record whose current-state transition was decided by the caller."""

    stored = record_to_stored_state(record)
    atomic_write_text(
        _state_path(spawns_dir, record.id),
        stored.model_dump_json(indent=2) + "\n",
        permissions=PRIVATE_FILE_MODE,
    )


def write_state_locked(
    spawns_dir: Path,
    spawn_id: str,
    mutator: Callable[[SpawnRecord], SpawnRecord | Decline],
    *,
    allow_terminal_overwrite: bool = False,
) -> LockedMutationResult:
    """Re-read, mutate, and persist one spawn under its stable per-spawn lock.

    Lock reentrancy is forbidden because a nested mutation could commit from a
    second snapshot and then be clobbered by the outer mutation's stale result.
    """

    changes = HistoryChanges(spawns_dir.parent)
    with (
        lock_file(changes.mutation_lock, mode="shared"),
        lock_file(spawn_lock_path(spawns_dir, spawn_id), reentrant=False),
    ):
        current = read_state(spawns_dir, spawn_id)
        if current is None:
            return Missing()
        updated = mutator(current)
        if isinstance(updated, Decline):
            return Declined(snapshot=current, reason=updated.reason)
        if updated.id != spawn_id:
            raise ValueError("Locked state mutator must not change spawn id")
        if (updated.history_id, updated.state_revision) != (
            current.history_id,
            current.state_revision,
        ):
            raise ValueError("Locked state mutator must not change history identity or revision")
        if current.status in TERMINAL_SPAWN_STATUSES and not allow_terminal_overwrite:
            raise ValueError(f"Refusing to overwrite terminal spawn state: {spawn_id}")
        updated = updated.model_copy(
            update={
                "history_id": current.history_id or uuid4(),
                "state_revision": current.state_revision + 1,
            }
        )
        changes.mark(HistorySource(kind="spawn", key=spawn_id))
        _write_state(spawns_dir, updated)
        return Applied(before=current, after=updated)


def is_safe_spawn_dir_name(name: str) -> bool:
    separators = {"/", "\\", os.sep}
    if os.altsep is not None:
        separators.add(os.altsep)
    return (
        bool(name)
        and not name.startswith(".")
        and not any(separator in name for separator in separators)
    )


def iter_spawn_ids(spawns_dir: Path) -> Iterator[str]:
    """Yield child directory names that contain a ``state.json`` file."""
    try:
        entries = os.scandir(spawns_dir)
    except FileNotFoundError:
        return

    with entries:
        for entry in entries:
            if entry.is_dir() and _state_path(spawns_dir, entry.name).is_file():
                yield entry.name


def scan_spawn_ids(spawns_dir: Path) -> list[str]:
    """Return sorted child directory names that contain a ``state.json`` file."""

    return sorted(iter_spawn_ids(spawns_dir))


__all__ = [
    "OBSOLETE_SPAWN_REMEDY",
    "Applied",
    "Decline",
    "Declined",
    "LockedMutationResult",
    "Missing",
    "QuarantinedChatIdRead",
    "QuarantinedChatIdStatus",
    "SpawnStateNewer",
    "SpawnStateObsolete",
    "SpawnStateQuarantineReport",
    "SpawnStateQuarantined",
    "StoredSpawnState",
    "is_safe_spawn_dir_name",
    "iter_spawn_ids",
    "read_prompt",
    "read_quarantined_chat_id",
    "read_state",
    "record_to_stored_state",
    "scan_spawn_ids",
    "spawn_lock_path",
    "stored_state_to_record",
    "write_state_locked",
]
