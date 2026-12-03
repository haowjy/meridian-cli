"""On-disk project and runtime setup for CLI and operations contracts."""

from __future__ import annotations

import os
from pathlib import Path

from meridian.lib.state.paths import resolve_project_runtime_root_for_write


def runtime_root_for(project_root: Path) -> Path:
    root = resolve_project_runtime_root_for_write(project_root)
    root.mkdir(parents=True, exist_ok=True)
    return root


def set_mtime(path: Path, epoch: float) -> None:
    os.utime(path, (epoch, epoch))


def set_tree_mtime(path: Path, epoch: float) -> None:
    for current in (path, *path.rglob("*")):
        set_mtime(current, epoch)


def create_project(directory: Path, *, project_id: str | None = None) -> Path:
    directory.mkdir()
    if project_id is not None:
        (directory / "meridian.toml").write_text(f'[project]\nid = "{project_id}"\n')
    return directory


def seed_mars_project(project: Path) -> None:
    (project / "mars.toml").write_text("[settings]\n", encoding="utf-8")
    for name in ("agents", "skills"):
        (project / ".mars" / name).mkdir(parents=True, exist_ok=True)
