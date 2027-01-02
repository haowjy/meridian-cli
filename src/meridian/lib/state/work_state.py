"""Work-item models, metadata codec, and directory location primitives.

Directory location is the sole authority for whether a work item is archived.
This neutral module is shared by the pure read store and mutation repository.
"""

from __future__ import annotations

import re
from datetime import UTC, datetime
from pathlib import Path, PurePath
from typing import Literal, cast

import structlog
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    ValidationError,
    field_serializer,
    field_validator,
)

from meridian.lib.core.logging import warn_once
from meridian.lib.state.paths import (
    ProjectPaths,
    resolve_project_paths,
    resolve_project_paths_for_write,
)
from meridian.lib.utils.json_shapes import json_object, loads_json_object

MAX_SLUG_LENGTH = 64
STATUS_FILENAME = "__status.json"
WORK_STATE_VERSION = 1
SUPPORTED_WORK_STATE_VERSIONS = frozenset({WORK_STATE_VERSION})
REQUIRES_NEWER_MERIDIAN_STATUS = "requires-newer-meridian"
_NON_ALNUM_HYPHEN = re.compile(r"[^a-z0-9-]+")
_WHITESPACE_OR_UNDERSCORE = re.compile(r"[\s_]+")
_REPEATED_HYPHENS = re.compile(r"-+")
logger = structlog.get_logger(__name__)


class UnsupportedWorkStateVersion(ValueError):
    """Raised when a mutation would overwrite work metadata from a newer build."""


def _warn_newer_work_state(path: str, version: int) -> None:
    warn_once(
        ("work-state-newer", path),
        lambda: logger.warning(
            "Work item metadata was written by a newer Meridian build; "
            "upgrade Meridian to read it.",
            path=path,
            version=version,
            supported_versions=sorted(SUPPORTED_WORK_STATE_VERSIONS),
        ),
    )


def _warn_unknown_work_state_fields(path: str, fields: tuple[str, ...]) -> None:
    warn_once(
        ("work-state-unknown-fields", path),
        lambda: logger.warning(
            "Keeping unknown work item metadata fields.",
            path=path,
            fields=fields,
        ),
    )


def warn_missing_work_item(work_id: str, *, chat_id: str = "") -> None:
    """Say once that the item a session names is no item any more."""

    warn_once(
        ("missing-work-item", work_id),
        lambda: logger.warning(
            "A session names a work item that no longer exists (renamed or deleted); "
            "ignoring it. Pass --work to name one.",
            work_id=work_id,
            chat_id=chat_id,
        ),
    )


def _warn_work_state_read_failure(path: str, error: str) -> None:
    warn_once(
        ("work-state-read-failure", path),
        lambda: logger.warning(
            "Unable to read work item metadata; using directory defaults.",
            path=path,
            error=error,
        ),
    )


def _warn_work_state_parse_failure(path: str) -> None:
    warn_once(
        ("work-state-parse-failure", path),
        lambda: logger.warning(
            "Unable to parse work item metadata; using directory defaults.",
            path=path,
        ),
    )


def _warn_work_state_validation_failure(path: str, error: str) -> None:
    warn_once(
        ("work-state-validation-failure", path),
        lambda: logger.warning(
            "Unable to validate work item metadata; using directory defaults.",
            path=path,
            error=error,
        ),
    )


def _normalize_worktree_path_text(path: str) -> str:

    return path.replace("\\", "/")


class MachinePath(BaseModel):
    """A path in synced state, with the machine it names a path on. The work store syncs to
    every machine, and the same path elsewhere is another folder or none.

    It sits beside the plain field older builds read and repeats its path: a build without
    the record rewrites the plain field and keeps the record as an unknown field, and a
    record for an older path cannot confirm ownership anywhere. The path is not shown or
    relocated until its record is repaired.
    """

    model_config = ConfigDict(frozen=True, extra="allow")

    id: str
    name: str
    path: str

    @field_validator("path", mode="before")
    @classmethod
    def _normalize_path_separator(cls, value: object) -> object:
        if isinstance(value, PurePath):
            return value.as_posix()
        if isinstance(value, str):
            return _normalize_worktree_path_text(value)
        return value


def _machine_path_or_none(value: object) -> MachinePath | None:
    # A record that doesn't parse is no record; the item keeps its other fields.
    try:
        return None if value is None else MachinePath.model_validate(value)
    except ValidationError:
        return None


def _names_or_none(value: object) -> tuple[str, ...] | None:
    # A malformed value drops only this field; the item keeps its other fields.
    if not isinstance(value, (list, tuple)):
        return None
    names: list[str] = []
    for entry in cast("list[object] | tuple[object, ...]", value):
        if not isinstance(entry, str):
            return None
        names.append(entry)
    return tuple(names) if names else None


def _parent_or_none(value: object) -> str | None:
    return value if isinstance(value, str) and value.strip() else None


def _omit_none(value: object) -> bool:
    # Absent, not null, when unset: a build without the field warns about each file that has it.
    return value is None


class WorktreeMetadata(BaseModel):
    """Written by builds before 0.2.11, which managed worktrees; later builds only read and
    relocate it."""

    model_config = ConfigDict(frozen=True, extra="allow")

    path: str | None = None
    path_machine: MachinePath | None = Field(default=None, exclude_if=_omit_none)
    branch: str | None = None
    repo_path: str | None = None
    repo_path_machine: MachinePath | None = Field(default=None, exclude_if=_omit_none)
    name: str | None = None
    pending: bool = False
    managed: bool = False

    @field_validator("path", "repo_path", mode="before")
    @classmethod
    def _normalize_path_separator(cls, value: object) -> object:
        if isinstance(value, PurePath):
            return value.as_posix()
        if isinstance(value, str):
            return _normalize_worktree_path_text(value)
        return value

    @field_validator("path_machine", "repo_path_machine", mode="before")
    @classmethod
    def _machine(cls, value: object) -> MachinePath | None:
        return _machine_path_or_none(value)


# A work item's absolute paths, each a path on the machine its ``MachinePath`` names.
PathField = Literal["task_dir", "worktree.path", "worktree.repo_path"]
PATH_FIELDS: tuple[PathField, ...] = ("task_dir", "worktree.path", "worktree.repo_path")


class WorkItem(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    description: str = ""
    goal: str | None = None
    status: str
    created_at: str
    archived_at: str | None = None
    task_dir: str | None = None
    task_dir_machine: MachinePath | None = None
    worktree: WorktreeMetadata = Field(default_factory=WorktreeMetadata)
    names: tuple[str, ...] | None = Field(default=None, exclude=True)
    parent: str | None = Field(default=None, exclude=True)
    stored_state_extras: dict[str, object] = Field(default_factory=dict, exclude=True)
    metadata_requires_newer_meridian: bool = Field(default=False, exclude=True)

    @property
    def display_status(self) -> str:
        if self.metadata_requires_newer_meridian:
            return REQUIRES_NEWER_MERIDIAN_STATUS
        return self.status

    @property
    def worktree_pending(self) -> bool:
        return self.worktree.pending

    def recorded(self, field: PathField) -> tuple[str | None, MachinePath | None]:
        """*field*'s stored path and the record of its machine, unchecked: read it through
        ``work_store.path_here``."""

        match field:
            case "task_dir":
                return self.task_dir, self.task_dir_machine
            case "worktree.path":
                return self.worktree.path, self.worktree.path_machine
            case "worktree.repo_path":
                return self.worktree.repo_path, self.worktree.repo_path_machine

    def with_path(
        self, field: PathField, path: str | None, machine: MachinePath | None
    ) -> WorkItem:
        match field:
            case "task_dir":
                return self.model_copy(update={"task_dir": path, "task_dir_machine": machine})
            case "worktree.path":
                worktree = {"path": path, "path_machine": machine}
            case "worktree.repo_path":
                worktree = {"repo_path": path, "repo_path_machine": machine}
        return self.model_copy(update={"worktree": self.worktree.model_copy(update=worktree)})


class StoredWorkItemState(BaseModel):
    """The sole codec for the contents of ``__status.json``."""

    model_config = ConfigDict(frozen=True, extra="allow")

    # Omitting the field keeps these files readable by strict older builds.
    v: Literal[1] = Field(default=WORK_STATE_VERSION, exclude=True)
    status: str
    description: str
    goal: str | None
    created_at: str
    archived_at: str | None
    task_dir: str | None
    task_dir_machine: MachinePath | None = Field(default=None, exclude_if=_omit_none)
    worktree: WorktreeMetadata
    names: tuple[str, ...] | None = Field(default=None, exclude_if=_omit_none)
    parent: str | None = Field(default=None, exclude_if=_omit_none)

    @field_validator("names", mode="before")
    @classmethod
    def _names(cls, value: object) -> tuple[str, ...] | None:
        return _names_or_none(value)

    @field_validator("parent", mode="before")
    @classmethod
    def _parent(cls, value: object) -> str | None:
        return _parent_or_none(value)

    @field_validator("task_dir_machine", mode="before")
    @classmethod
    def _task_dir_machine(cls, value: object) -> MachinePath | None:
        # 0.29 builds before `path` wrote the path as `task_dir`.
        record = json_object(value)
        if record is not None and "path" not in record and "task_dir" in record:
            value = {**record, "path": record["task_dir"]}
        return _machine_path_or_none(value)

    @field_serializer("task_dir_machine")
    def _task_dir_machine_for_older_builds(
        self, record: MachinePath | None
    ) -> dict[str, object] | None:
        # 0.29 builds before `path` read only `task_dir`, and ignore a record without it.
        return None if record is None else {**record.model_dump(), "task_dir": record.path}

    @field_validator("status")
    @classmethod
    def _status_is_not_empty(cls, value: str) -> str:
        if not value.strip():
            raise ValueError("Work item status must not be empty.")
        return value


def is_work_slug(name: str) -> bool:
    return bool(name) and slugify(name) == name


def validate_work_slug(raw_name: str) -> str:

    normalized = slugify(raw_name)
    if not normalized or normalized != raw_name:
        raise ValueError(
            f"Invalid work item name '{raw_name}'. "
            f"Use a slug (lowercase, hyphens, no spaces) — e.g. '{normalized or 'my-feature'}'."
        )
    return normalized


def slugify(label: str) -> str:

    normalized = label.strip().lower()
    normalized = _WHITESPACE_OR_UNDERSCORE.sub("-", normalized)
    normalized = _NON_ALNUM_HYPHEN.sub("", normalized)
    normalized = _REPEATED_HYPHENS.sub("-", normalized)
    normalized = normalized.strip("-")
    return normalized[:MAX_SLUG_LENGTH].strip("-")


def status_path(work_dir: Path) -> Path:
    return work_dir / STATUS_FILENAME


def project_paths_for_work_store(
    project_state_dir: Path, *, create_project_uuid: bool = False
) -> ProjectPaths:

    if project_state_dir.name == ".meridian":
        resolver = resolve_project_paths_for_write if create_project_uuid else resolve_project_paths
        return resolver(project_state_dir.parent)
    return ProjectPaths.from_root_dir(project_state_dir)


def project_root_for_work_store(project_state_dir: Path) -> Path:

    return project_state_dir.parent if project_state_dir.name == ".meridian" else project_state_dir


# A work ID becomes a path here, and some come from outside (another machine's `--from`
# answer, a session record): only a slug may be joined, never `..` or an absolute path.
def active_work_dir(paths: ProjectPaths, work_id: str) -> Path:
    if paths.work_dir is None:
        raise ValueError("Project work path is unresolved.")
    return paths.work_dir / validate_work_slug(work_id)


def resolve_work_scratch_dir_for_project(project_root: Path, work_id: str) -> Path:
    paths = resolve_project_paths(project_root)
    if paths.work_dir is None:
        raise ValueError("Project has no identity; work path is unresolved.")
    return active_work_dir(paths, work_id)


def archived_work_dir(paths: ProjectPaths, work_id: str) -> Path:
    if paths.work_archive_dir is None:
        raise ValueError("Project work archive path is unresolved.")
    return paths.work_archive_dir / validate_work_slug(work_id)


def locate_work_dirs(paths: ProjectPaths, work_id: str) -> tuple[Path | None, Path | None]:
    """Return the item's directories that exist, as (active, archived).

    An unconfigured archive root, or a name that is no slug, has nothing to find.
    """

    if not is_work_slug(work_id):
        return None, None
    active = active_work_dir(paths, work_id)
    archived = archived_work_dir(paths, work_id) if paths.work_archive_dir is not None else None
    return (
        active if active.is_dir() else None,
        archived if archived is not None and archived.is_dir() else None,
    )


def warn_both_locations(work_id: str, active_dir: Path | None, archived_dir: Path | None) -> None:
    if active_dir is not None and archived_dir is not None:
        warn_once(
            ("work-item-both-locations", active_dir),
            lambda: logger.warning(
                "Work item exists in both active and archive directories; preferring active copy.",
                work_id=work_id,
                active_dir=active_dir.as_posix(),
                archived_dir=archived_dir.as_posix(),
            ),
        )


def serialize_work_item_state(state: StoredWorkItemState) -> str:
    return state.model_dump_json(indent=2) + "\n"


def stored_state_from_item(item: WorkItem) -> StoredWorkItemState:
    payload: dict[str, object] = dict(item.stored_state_extras)
    payload.update(
        {
            "status": item.status,
            "description": item.description,
            "goal": item.goal,
            "created_at": item.created_at,
            "archived_at": item.archived_at,
            "task_dir": item.task_dir,
            "task_dir_machine": item.task_dir_machine,
            "worktree": item.worktree,
            "names": item.names,
            "parent": item.parent,
        }
    )
    return StoredWorkItemState.model_validate(payload)


def _unknown_work_state_fields(payload: dict[str, object]) -> tuple[str, ...]:
    unknown = [key for key in payload if key not in StoredWorkItemState.model_fields]
    worktree = json_object(payload.get("worktree"))
    if worktree is not None:
        unknown.extend(
            f"worktree.{key}" for key in worktree if key not in WorktreeMetadata.model_fields
        )
    return tuple(sorted(unknown))


def load_work_item_from_dir(
    work_dir: Path,
    *,
    archived: bool,
    default_status: str = "open",
    default_description: str = "",
    default_goal: str | None = None,
    default_created_at: str | None = None,
    default_archived_at: str | None = None,
    default_task_dir: str | None = None,
    default_worktree: WorktreeMetadata | None = None,
    mark_unsupported: bool = False,
) -> WorkItem:

    def dir_mtime_iso() -> str:
        timestamp = datetime.fromtimestamp(work_dir.stat().st_mtime, tz=UTC)
        return timestamp.isoformat().replace("+00:00", "Z")

    created_fallback = default_created_at or dir_mtime_iso()
    archived_fallback = (
        default_archived_at
        if default_archived_at is not None
        else (dir_mtime_iso() if archived else None)
    )
    fallback = StoredWorkItemState(
        status="done" if archived else default_status,
        description=default_description,
        goal=default_goal,
        created_at=created_fallback,
        archived_at=archived_fallback if archived else None,
        task_dir=default_task_dir,
        worktree=default_worktree or WorktreeMetadata(),
    )
    metadata_path = status_path(work_dir)
    requires_newer_meridian = False
    try:
        raw_text = metadata_path.read_text(encoding="utf-8")
    except FileNotFoundError:
        stored = fallback
    except OSError as exc:
        _warn_work_state_read_failure(str(metadata_path), str(exc))
        stored = fallback
    else:
        payload = loads_json_object(raw_text)
        if payload is None:
            _warn_work_state_parse_failure(str(metadata_path))
            stored = fallback
        else:
            version = payload.get("v", WORK_STATE_VERSION)
            if type(version) is int and version > max(SUPPORTED_WORK_STATE_VERSIONS):
                remedy = f"Upgrade Meridian to read work item metadata format v{version}."
                _warn_newer_work_state(str(metadata_path), version)
                if not mark_unsupported:
                    raise UnsupportedWorkStateVersion(f"{metadata_path}: {remedy}")
                requires_newer_meridian = True
                stored = fallback.model_copy(
                    update={
                        "description": remedy,
                        "goal": None,
                    }
                )
            else:
                unknown_fields = _unknown_work_state_fields(payload)
                if unknown_fields:
                    _warn_unknown_work_state_fields(str(metadata_path), unknown_fields)
                try:
                    stored = StoredWorkItemState.model_validate(payload)
                except ValidationError as exc:
                    _warn_work_state_validation_failure(str(metadata_path), str(exc))
                    stored = fallback
    # An archived directory is done by location, whatever its metadata still says:
    # the location is what `work done` and `work reopen` move, and a crash between
    # that move and the metadata write must not invent a second state.
    projected_status = "done" if archived else stored.status
    archived_at = None
    if projected_status == "done":
        archived_at = stored.archived_at or (fallback.archived_at if archived else None)
    return WorkItem(
        name=work_dir.name,
        description=stored.description,
        goal=stored.goal,
        status=projected_status,
        created_at=stored.created_at,
        archived_at=archived_at,
        task_dir=stored.task_dir,
        task_dir_machine=stored.task_dir_machine,
        worktree=stored.worktree,
        names=stored.names,
        parent=stored.parent,
        stored_state_extras=dict(stored.model_extra or {}),
        metadata_requires_newer_meridian=requires_newer_meridian,
    )
