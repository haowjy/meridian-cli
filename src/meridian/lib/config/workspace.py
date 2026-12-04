from __future__ import annotations

import re
import tomllib
from pathlib import Path
from typing import Literal, cast

from pydantic import BaseModel, ConfigDict, Field

from meridian.lib.config.project_paths import ProjectConfigPaths, resolve_project_config_paths
from meridian.lib.config.project_root import resolve_user_config_path

WorkspaceStatus = Literal["none", "present", "invalid"]
WorkspaceFindingCode = Literal[
    "workspace_invalid",
    "workspace_unknown_key",
    "workspace_missing_root",
    "workspace_local_missing_root",
]

_WORKSPACE_PATH_KEY = "path"
_ENTRY_NAME_PATTERN = re.compile(r"^[a-z][a-z0-9_-]*$")


def _load_workspace_table(path: Path) -> dict[str, object] | None:
    if not path.is_file():
        return None
    try:
        payload_obj = tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        raise ValueError(f"Invalid TOML in Meridian config '{path.as_posix()}': {exc}") from exc

    payload = cast("dict[str, object]", payload_obj)
    workspace = payload.get("workspace")
    if workspace is None:
        return None
    if not isinstance(workspace, dict):
        raise ValueError(f"Invalid value for 'workspace' in '{path.as_posix()}': expected table.")
    return cast("dict[str, object]", workspace)


def _merge_nested_dicts(base: dict[str, object], overrides: dict[str, object]) -> dict[str, object]:
    merged = dict(base)
    for key, value in overrides.items():
        current = merged.get(key)
        if isinstance(current, dict) and isinstance(value, dict):
            merged[key] = _merge_nested_dicts(
                cast("dict[str, object]", current),
                cast("dict[str, object]", value),
            )
            continue
        merged[key] = value
    return merged


class WorkspaceFinding(BaseModel):
    """Structured workspace finding surfaced by config/doctor output."""

    model_config = ConfigDict(frozen=True)

    code: WorkspaceFindingCode
    message: str
    payload: dict[str, object] | None = None


WorkspaceRootSource = Literal["user", "committed", "local", "merged"]


class WorkspaceEntryConfig(BaseModel):
    """One named `[workspace.<name>]` entry from user or repo config."""

    model_config = ConfigDict(frozen=True)

    path: str
    extra_keys: dict[str, object] = Field(default_factory=dict)


class ResolvedWorkspaceRoot(BaseModel):
    """Evaluated workspace root entry with identity and filesystem state."""

    model_config = ConfigDict(frozen=True)

    name: str
    declared_path: str
    resolved_path: Path
    enabled: bool
    exists: bool
    source: WorkspaceRootSource


class WorkspaceSnapshot(BaseModel):
    """Shared workspace read model consumed by config/doctor/launch code."""

    model_config = ConfigDict(frozen=True)

    status: WorkspaceStatus
    source_paths: tuple[Path, ...] = ()
    roots: tuple[ResolvedWorkspaceRoot, ...] = ()
    findings: tuple[WorkspaceFinding, ...] = ()

    @property
    def roots_count(self) -> int:
        return len(self.roots)

    @classmethod
    def none(cls) -> WorkspaceSnapshot:
        return cls(status="none")

    @classmethod
    def invalid(cls, *, path: Path, message: str) -> WorkspaceSnapshot:
        normalized = message.strip() or "Workspace file is invalid."
        return cls(
            status="invalid",
            source_paths=(path,),
            findings=(
                WorkspaceFinding(
                    code="workspace_invalid",
                    message=normalized,
                    payload={"path": path.as_posix()},
                ),
            ),
        )


def get_projectable_roots(snapshot: WorkspaceSnapshot) -> tuple[Path, ...]:

    return tuple(root.resolved_path for root in snapshot.roots if root.enabled and root.exists)


def _resolve_named_workspace_root_path(
    *,
    base_dir: Path,
    declared_path: str,
) -> Path:
    candidate = Path(declared_path).expanduser()
    if not candidate.is_absolute():
        candidate = base_dir / candidate
    return candidate.resolve()


def _parse_workspace_entry(
    *,
    name: str,
    raw_entry: object,
    source_path: Path,
) -> WorkspaceEntryConfig:
    if not _ENTRY_NAME_PATTERN.fullmatch(name):
        raise ValueError(
            "Invalid workspace schema: "
            f"workspace entry name '{name}' in '{source_path.as_posix()}' must match "
            r"^[a-z][a-z0-9_-]*$."
        )
    if not isinstance(raw_entry, dict):
        raise ValueError(
            "Invalid workspace schema: "
            f"'workspace.{name}' in '{source_path.as_posix()}' must be a table."
        )

    entry = cast("dict[str, object]", raw_entry)
    if _WORKSPACE_PATH_KEY not in entry:
        raise ValueError(
            "Invalid workspace schema: "
            f"'workspace.{name}.path' in '{source_path.as_posix()}' is required."
        )
    raw_path = entry[_WORKSPACE_PATH_KEY]
    if not isinstance(raw_path, str):
        raise ValueError(
            "Invalid workspace schema: "
            f"'workspace.{name}.path' in '{source_path.as_posix()}' must be a string."
        )
    normalized_path = raw_path.strip()
    if not normalized_path:
        raise ValueError(
            "Invalid workspace schema: "
            f"'workspace.{name}.path' in '{source_path.as_posix()}' must be non-empty."
        )

    extra_keys = {key: value for key, value in entry.items() if key != _WORKSPACE_PATH_KEY}
    return WorkspaceEntryConfig(path=normalized_path, extra_keys=extra_keys)


def _parse_workspace_layer(
    *,
    raw_workspace: dict[str, object],
    source_path: Path,
) -> dict[str, WorkspaceEntryConfig]:
    entries: dict[str, WorkspaceEntryConfig] = {}
    for name, raw_entry in raw_workspace.items():
        entries[name] = _parse_workspace_entry(
            name=name,
            raw_entry=raw_entry,
            source_path=source_path,
        )
    return entries


def _unknown_workspace_key_findings(
    *,
    entries_by_path: list[tuple[Path, dict[str, WorkspaceEntryConfig]]],
) -> list[WorkspaceFinding]:
    unknown_keys: list[str] = []
    for _source_path, entries in entries_by_path:
        for name, entry in entries.items():
            unknown_keys.extend(
                f"workspace.{name}.{key}" for key in sorted(entry.extra_keys.keys())
            )
    if not unknown_keys:
        return []
    return [
        WorkspaceFinding(
            code="workspace_unknown_key",
            message=("Workspace config contains unknown keys: " + ", ".join(unknown_keys) + "."),
            payload={"keys": unknown_keys},
        )
    ]


def _evaluate_named_workspace_config(
    *,
    project_root: Path,
    user_path: Path | None,
    committed_path: Path,
    local_path: Path,
    user_entries: dict[str, WorkspaceEntryConfig],
    committed_entries: dict[str, WorkspaceEntryConfig],
    local_entries: dict[str, WorkspaceEntryConfig],
    source_paths: tuple[Path, ...],
    initial_findings: tuple[WorkspaceFinding, ...] = (),
) -> WorkspaceSnapshot:
    layer_maps: list[
        tuple[Literal["user", "committed", "local"], Path, dict[str, WorkspaceEntryConfig]]
    ] = []
    if user_path is not None and user_entries:
        layer_maps.append(("user", user_path, user_entries))
    if committed_entries:
        layer_maps.append(("committed", committed_path, committed_entries))
    if local_entries:
        layer_maps.append(("local", local_path, local_entries))

    merged_raw: dict[str, object] = {}
    ordered_names: list[str] = []
    for _kind, _path, entries in layer_maps:
        layer_raw = {
            name: entry.model_dump(exclude={"extra_keys"}) for name, entry in entries.items()
        }
        merged_raw = _merge_nested_dicts(merged_raw, cast("dict[str, object]", layer_raw))
        for name in entries:
            if name not in ordered_names:
                ordered_names.append(name)

    roots: list[ResolvedWorkspaceRoot] = []
    findings: list[WorkspaceFinding] = list(initial_findings)
    missing_committed_roots: list[str] = []
    for name in ordered_names:
        matching: list[tuple[Literal["user", "committed", "local"], Path]] = [
            (kind, path) for kind, path, entries in layer_maps if name in entries
        ]
        winning_kind, winning_path = matching[-1]
        raw_entry = merged_raw[name]
        entry = _parse_workspace_entry(
            name=name,
            raw_entry=raw_entry,
            source_path=winning_path,
        )
        source: WorkspaceRootSource = "merged" if len(matching) > 1 else winning_kind

        base_dir = winning_path.parent if winning_kind == "user" else project_root
        resolved_path = _resolve_named_workspace_root_path(
            base_dir=base_dir,
            declared_path=entry.path,
        )
        exists = resolved_path.is_dir()
        roots.append(
            ResolvedWorkspaceRoot(
                name=name,
                declared_path=entry.path,
                resolved_path=resolved_path,
                enabled=True,
                exists=exists,
                source=source,
            )
        )
        if exists:
            continue
        if source in {"user", "local", "merged"}:
            label = "User" if source == "user" else "Local"
            findings.append(
                WorkspaceFinding(
                    code="workspace_local_missing_root",
                    message=(
                        f"{label} workspace root '{name}' does not exist: "
                        f"{resolved_path.as_posix()}."
                    ),
                    payload={"name": name, "path": resolved_path.as_posix()},
                )
            )
            continue
        missing_committed_roots.append(resolved_path.as_posix())

    if missing_committed_roots:
        findings.append(
            WorkspaceFinding(
                code="workspace_missing_root",
                message=(
                    "Enabled workspace roots are missing: " + ", ".join(missing_committed_roots)
                ),
                payload={"roots": missing_committed_roots},
            )
        )

    return WorkspaceSnapshot(
        status="present",
        source_paths=source_paths,
        roots=tuple(roots),
        findings=tuple(findings),
    )


def resolve_workspace_snapshot(
    project_root: Path,
    *,
    config_paths: ProjectConfigPaths | None = None,
) -> WorkspaceSnapshot:

    resolved_config_paths = config_paths or resolve_project_config_paths(project_root)
    user_path = resolve_user_config_path(None)
    committed_path = resolved_config_paths.meridian_toml
    local_path = resolved_config_paths.meridian_local_toml

    candidate_layers: list[tuple[Literal["user", "committed", "local"], Path]] = []
    if user_path is not None:
        candidate_layers.append(("user", user_path))
    candidate_layers.append(("committed", committed_path))
    candidate_layers.append(("local", local_path))

    raw_layers: list[tuple[Literal["user", "committed", "local"], Path, dict[str, object]]] = []
    for kind, config_path in candidate_layers:
        try:
            workspace_table = _load_workspace_table(config_path)
        except OSError:
            if kind == "user":
                continue
            raise
        except ValueError as exc:
            return WorkspaceSnapshot.invalid(path=config_path.resolve(), message=str(exc))
        if workspace_table is not None:
            raw_layers.append((kind, config_path.resolve(), workspace_table))

    if not raw_layers:
        return WorkspaceSnapshot.none()

    failed_source_path: Path | None = None
    try:
        user_entries: dict[str, WorkspaceEntryConfig] = {}
        committed_entries: dict[str, WorkspaceEntryConfig] = {}
        local_entries: dict[str, WorkspaceEntryConfig] = {}
        parsed_layers: list[tuple[Path, dict[str, WorkspaceEntryConfig]]] = []
        for kind, source_path, raw_workspace in raw_layers:
            failed_source_path = source_path
            entries = _parse_workspace_layer(
                raw_workspace=raw_workspace,
                source_path=source_path,
            )
            parsed_layers.append((source_path, entries))
            if kind == "user":
                user_entries = entries
            elif kind == "committed":
                committed_entries = entries
            else:
                local_entries = entries
    except ValueError as exc:
        return WorkspaceSnapshot.invalid(
            path=failed_source_path or raw_layers[0][1],
            message=str(exc),
        )

    findings = _unknown_workspace_key_findings(entries_by_path=parsed_layers)
    return _evaluate_named_workspace_config(
        project_root=resolved_config_paths.project_root,
        user_path=user_path.resolve() if user_path is not None else None,
        committed_path=committed_path.resolve(),
        local_path=local_path.resolve(),
        user_entries=user_entries,
        committed_entries=committed_entries,
        local_entries=local_entries,
        source_paths=tuple(path for _kind, path, _raw_workspace in raw_layers),
        initial_findings=tuple(findings),
    )


__all__ = [
    "ResolvedWorkspaceRoot",
    "WorkspaceEntryConfig",
    "WorkspaceFinding",
    "WorkspaceRootSource",
    "WorkspaceSnapshot",
    "WorkspaceStatus",
    "get_projectable_roots",
    "resolve_workspace_snapshot",
]
