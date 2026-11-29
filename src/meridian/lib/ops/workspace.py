from __future__ import annotations

import re
import tomllib
from pathlib import Path

from pydantic import BaseModel, ConfigDict

from meridian.lib.config.project_root import git_dir, has_project_marker, is_worktree_git_dir
from meridian.lib.core.util import FormatContext
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.runtime import resolve_project_authority
from meridian.lib.platform.atomic import atomic_write_text

_WORKSPACE_TEMPLATE = """# Workspace topology — local path overrides and additions.
# Override committed [workspace] paths for your local checkout.
#
# [workspace.example]
# path = "../sibling-repo"
"""

_COMMENTED_WORKSPACE_SECTION_PATTERN = re.compile(r"^\s*#\s*\[workspace(?:\.|\])")


class WorkspaceInitInput(BaseModel):
    """Input model for `workspace init`."""

    model_config = ConfigDict(frozen=True)

    project_root: str | None = None


class WorkspaceInitOutput(BaseModel):
    """Result payload for `workspace init`."""

    model_config = ConfigDict(frozen=True)

    path: str
    created: bool
    local_gitignore_path: str | None = None
    local_gitignore_updated: bool = False

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        status = "created" if self.created else "exists"
        lines = [f"{status}: {self.path}"]
        if self.local_gitignore_path is None:
            lines.append("local_gitignore: unavailable")
            return "\n".join(lines)
        coverage = "updated" if self.local_gitignore_updated else "ok"
        lines.append(f"local_gitignore: {self.local_gitignore_path} ({coverage})")
        return "\n".join(lines)


def _ensure_local_gitignore_entries(
    *,
    project_root: Path,
    entries: tuple[str, ...],
) -> tuple[Path | None, bool]:
    directory = git_dir(project_root)
    if directory is None or is_worktree_git_dir(directory):
        return None, False

    exclude_path = directory / "info" / "exclude"
    exclude_path.parent.mkdir(parents=True, exist_ok=True)
    existing_text = exclude_path.read_text(encoding="utf-8") if exclude_path.exists() else ""
    existing_lines = existing_text.splitlines()
    present = {line.strip() for line in existing_lines}
    missing_entries = [entry for entry in entries if entry not in present]
    if not missing_entries:
        return exclude_path, False

    updated_lines = list(existing_lines)
    if updated_lines and updated_lines[-1].strip():
        updated_lines.append("")
    updated_lines.append("# Added by Meridian local workspace init")
    updated_lines.extend(missing_entries)
    updated_text = "\n".join(updated_lines).rstrip() + "\n"
    atomic_write_text(exclude_path, updated_text)
    return exclude_path, True


def _has_workspace_section(path: Path) -> bool:
    if not path.exists():
        return False
    try:
        payload = tomllib.loads(path.read_text(encoding="utf-8"))
    except tomllib.TOMLDecodeError as exc:
        raise ValueError(f"Invalid TOML in '{path.as_posix()}': {exc}") from exc
    return "workspace" in payload


def _has_workspace_section_or_scaffold(path: Path) -> bool:
    if _has_workspace_section(path):
        return True
    for line in path.read_text(encoding="utf-8").splitlines():
        if _COMMENTED_WORKSPACE_SECTION_PATTERN.match(line):
            return True
    return False


def workspace_init_sync(payload: WorkspaceInitInput) -> WorkspaceInitOutput:
    authority = resolve_project_authority(payload.project_root)
    project_root = authority.project_root
    if not has_project_marker(project_root):
        init = command_for_reader("meridian init", project=project_root)
        raise ValueError(f"no project config here; run '{init}'")
    project_paths = authority.project_config_paths

    workspace_path = project_paths.meridian_local_toml
    created = False
    if not workspace_path.exists():
        atomic_write_text(workspace_path, _WORKSPACE_TEMPLATE)
        created = True
    elif not workspace_path.is_file():
        raise ValueError(f"Workspace path '{workspace_path.as_posix()}' exists but is not a file.")
    elif not _has_workspace_section_or_scaffold(workspace_path):
        existing_text = workspace_path.read_text(encoding="utf-8")
        updated_text = existing_text.rstrip() + "\n\n" + _WORKSPACE_TEMPLATE
        atomic_write_text(workspace_path, updated_text)
        created = True

    local_gitignore_path, local_gitignore_updated = _ensure_local_gitignore_entries(
        project_root=project_root,
        entries=project_paths.workspace_ignore_targets,
    )

    return WorkspaceInitOutput(
        path=workspace_path.as_posix(),
        created=created,
        local_gitignore_path=(
            local_gitignore_path.as_posix() if local_gitignore_path is not None else None
        ),
        local_gitignore_updated=local_gitignore_updated,
    )


__all__ = [
    "WorkspaceInitInput",
    "WorkspaceInitOutput",
    "workspace_init_sync",
]
