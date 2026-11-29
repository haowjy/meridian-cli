"""Canonical Pi filesystem paths for Meridian harness launches.

Sessions, auth and extension materialization use the same tree as interactive ``pi``.
Meridian extension bundles are read from a stable install root; runtime extension
state uses ``_MERIDIAN_PI_STATE_DIR``.
"""

from __future__ import annotations

import os
import re
from collections.abc import Mapping
from pathlib import Path

from meridian.lib.platform import expand_home_path, get_home_path
from meridian.lib.state.user_paths import get_user_home

_PI_AGENT_DIR_ENV = "PI_CODING_AGENT_DIR"
_PI_SESSION_DIR_ENV = "PI_CODING_AGENT_SESSION_DIR"
_PI_STATE_DIR_ENV = "_MERIDIAN_PI_STATE_DIR"
_MERIDIAN_EXTENSION_NAMESPACE = "meridian"
_MERIDIAN_PI_EXTENSION_ROOT_ENV = "MERIDIAN_PI_EXTENSION_INSTALL_ROOT"


def resolve_pi_agent_dir(*, env: Mapping[str, str] | None = None) -> Path:

    override = (os.environ if env is None else env).get(_PI_AGENT_DIR_ENV, "").strip()
    if override:
        return expand_home_path(override, env=env)
    return get_home_path(env=env) / ".pi" / "agent"


def resolve_pi_default_user_extension_dir(*, env: Mapping[str, str] | None = None) -> Path:

    return resolve_pi_agent_dir(env=env) / "extensions"


def resolve_meridian_pi_extension_root() -> Path:

    override = _env_strip(_MERIDIAN_PI_EXTENSION_ROOT_ENV)
    if override:
        return Path(override).expanduser().resolve()
    return get_user_home() / "pi" / "extensions"


def pi_cwd_folder_name(cwd: Path) -> str:
    """The folder Pi names for ``cwd`` under ``<agent dir>/sessions`` (its
    getDefaultSessionDirPath): drop the leading separator, then each separator or colon
    becomes "-". ``cwd`` must already be the physical path Pi's getcwd() returns."""
    return f"--{re.sub(r'[/\\:]', '-', re.sub(r'^[/\\]', '', str(cwd)))}--"


def resolve_pi_session_dir(*, env: Mapping[str, str], cwd: Path) -> Path:
    """The folder Pi itself stores and lists ``cwd``'s sessions in.

    Pi's order is ``--session-dir``, then ``PI_CODING_AGENT_SESSION_DIR``, then the
    ``sessionDir`` setting, then ``<agent dir>/sessions/--<cwd>--``. Meridian passes the
    result as ``--session-dir``, so a ``sessionDir`` setting is not followed.
    """

    # Pi runs in the physical cwd but only normalizes the agent dir: following its
    # symlinks would make Pi see Meridian's folder as not its default.
    cwd = cwd.resolve()
    override = env.get(_PI_SESSION_DIR_ENV, "").strip()
    if override:
        root = expand_home_path(override, env=env)
    else:
        root = resolve_pi_agent_dir(env=env) / "sessions" / pi_cwd_folder_name(cwd)
    return Path(os.path.normpath(cwd / root))


def resolve_meridian_pi_state_dir(*, env: Mapping[str, str] | None = None) -> Path:

    if env is not None:
        explicit = env.get(_PI_STATE_DIR_ENV, "").strip()
        if explicit:
            return Path(explicit).expanduser()
    return get_user_home() / "meridian-pi" / "state"


def resolve_pi_extension_target_root(
    launch_id: str,
    *,
    env: Mapping[str, str] | None = None,
) -> Path:
    """Legacy per-launch materialization dir (dev/tests only — not hot path)."""

    return resolve_pi_agent_dir(env=env) / "extensions" / _MERIDIAN_EXTENSION_NAMESPACE / launch_id


def _env_strip(key: str) -> str:
    return os.environ.get(key, "").strip()


def pi_meridian_state_dir_env_override(
    *,
    env: Mapping[str, str] | None = None,
    runtime_root: Path | None = None,
) -> dict[str, str]:

    if runtime_root is not None:
        return {_PI_STATE_DIR_ENV: str(runtime_root)}
    return {_PI_STATE_DIR_ENV: str(resolve_meridian_pi_state_dir(env=env))}


__all__ = [
    "pi_cwd_folder_name",
    "pi_meridian_state_dir_env_override",
    "resolve_meridian_pi_extension_root",
    "resolve_meridian_pi_state_dir",
    "resolve_pi_agent_dir",
    "resolve_pi_default_user_extension_dir",
    "resolve_pi_extension_target_root",
    "resolve_pi_session_dir",
]
