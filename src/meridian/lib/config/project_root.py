import os
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict

USER_CONFIG_ENV_VAR = "MERIDIAN_CONFIG"
ProjectRootSource = Literal["explicit", "env", "cwd"]


class ProjectRootResolution(BaseModel):
    """Resolved project root plus discovery provenance."""

    model_config = ConfigDict(frozen=True)

    project_root: Path
    execution_cwd: Path
    source: ProjectRootSource


def has_project_marker(root: Path) -> bool:
    """Return whether a root is committed by a Meridian or Mars marker."""

    resolved_root = root.expanduser().resolve()
    return (resolved_root / "meridian.toml").is_file() or (resolved_root / "mars.toml").is_file()


def git_dir(root: Path) -> Path | None:
    """The git directory of the checkout at *root*: its ``.git`` directory, or where a ``.git``
    file's ``gitdir:`` line points. ``None`` outside git or for a ``.git`` file naming no
    directory."""

    entry = root / ".git"
    if entry.is_dir():
        return entry.resolve()
    try:
        first = entry.read_text(encoding="utf-8").partition("\n")[0].strip()
    except (OSError, UnicodeDecodeError):
        return None
    prefix, _, raw_target = first.partition(":")
    if prefix.strip().lower() != "gitdir" or not raw_target.strip():
        return None
    target = (root / Path(raw_target.strip()).expanduser()).resolve()
    return target if target.is_dir() else None


def is_worktree_git_dir(directory: Path) -> bool:
    """Whether *directory*, a checkout's git directory, is a ``git worktree add`` checkout's,
    by its files alone (no ``git``): it holds ``commondir``. A submodule's
    (``.git/modules/...``) and a ``clone --separate-git-dir``'s don't, so they are checkouts."""

    return (directory / "commondir").is_file()


def git_layout(root: Path) -> Literal["none", "checkout", "worktree", "broken"]:
    """What git makes of *root*: not in git, a checkout, a linked worktree, or ``broken``, a
    ``.git`` that names no git directory (a worktree whose main checkout moved), which git
    can't use."""

    directory = git_dir(root)
    if directory is None:
        return "broken" if (root / ".git").exists() else "none"
    return "worktree" if is_worktree_git_dir(directory) else "checkout"


def worktree_common_dir(root: Path) -> Path | None:
    """The common git directory of the linked worktree at *root*, or ``None``."""

    directory = git_dir(root)
    if directory is None or not is_worktree_git_dir(directory):
        return None
    try:
        raw = (directory / "commondir").read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError):
        return None
    if not raw:
        return None
    common = (directory / raw).resolve()
    return common if common.is_dir() else None


def main_checkout(root: Path) -> Path | None:
    """The main checkout of the linked worktree at *root*: the folder whose ``.git`` is the
    git directory the worktree's ``commondir`` names. ``None`` when *root* is no linked
    worktree, or no folder holds that directory as its ``.git`` (a bare repository, or one
    cloned with ``--separate-git-dir``)."""

    common = worktree_common_dir(root)
    if common is None:
        return None
    checkout = common.parent
    return checkout if common.name == ".git" and git_dir(checkout) == common else None


def resolve_project_root_resolution(
    explicit: Path | None = None,
    *,
    execution_cwd: Path | None = None,
    ignore_env: bool = False,
) -> ProjectRootResolution:
    """Resolve project root and describe how it was discovered.

    ``ignore_env`` skips the ``MERIDIAN_PROJECT_DIR`` env var check, forcing
    CWD-based resolution. Use this when the caller must resolve relative to the
    actual CWD and not the inherited session project (e.g. hooks commands).
    """

    resolved_execution_cwd = (execution_cwd or Path.cwd()).expanduser().resolve()
    if explicit is not None:
        return ProjectRootResolution(
            project_root=explicit.expanduser().resolve(),
            execution_cwd=resolved_execution_cwd,
            source="explicit",
        )

    if not ignore_env:
        env_root = os.getenv("MERIDIAN_PROJECT_DIR")
        if env_root:
            return ProjectRootResolution(
                project_root=Path(env_root).expanduser().resolve(),
                execution_cwd=resolved_execution_cwd,
                source="env",
            )

    return ProjectRootResolution(
        project_root=resolved_execution_cwd,
        execution_cwd=resolved_execution_cwd,
        source="cwd",
    )


def resolve_user_config_path(user_config: Path | None) -> Path | None:
    from meridian.lib.state.user_paths import get_user_home

    resolved = user_config.expanduser() if user_config is not None else None
    if resolved is None:
        raw_env = os.getenv(USER_CONFIG_ENV_VAR, "").strip()
        if raw_env:
            resolved = Path(raw_env).expanduser()

    if resolved is None:
        default_user_config = get_user_home() / "config.toml"
        try:
            if default_user_config.is_file():
                return default_user_config
        except OSError:
            import logging

            from meridian.lib.core.depth import is_nested_meridian_process

            if is_nested_meridian_process():
                logging.getLogger(__name__).warning(
                    "Implicit user config path inaccessible in nested execution: %s",
                    default_user_config,
                )
            return None
        return None

    if not resolved.is_file():
        raise FileNotFoundError(f"User Meridian config file not found: '{resolved.as_posix()}'.")
    return resolved
