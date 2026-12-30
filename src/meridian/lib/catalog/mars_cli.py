"""How Meridian calls Mars: where it runs, and what it adds to a lookup or a sync.

Mars chooses the root. Meridian runs it in the caller's working directory, so a relative path
the caller typed means what they meant, and names Meridian's project only as where Mars's
walk-up starts (``mars_location``). Mars uses the nearest project, else the user level for a
lookup; a write with no project fails with ``project_not_found``. Every ``--json`` object Mars
prints says which root it used (``MarsRoot``).
"""

from __future__ import annotations

import re
import shutil
import subprocess
import tomllib
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, cast

from pydantic import BaseModel, ConfigDict, ValidationError

import meridian
from meridian import __version__
from meridian.lib.catalog.agent import DEFAULT_BUILTIN_SUBAGENTS
from meridian.lib.config.project_root import resolve_project_root_resolution
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.platform import get_home_path

# 0.41.0 added the user level: Mars chooses the root, takes ``--user`` and
# ``mars sync --provided-root``, and reports ``agent_not_found``.
# 0.41.1 is the first whose ``validate`` takes ``--provided-root``. 0.41.3 is the first that
# honours ``MERIDIAN_DELIVERS_AGENTS``; an older one ignores it, so a sync with agy's custom
# agent off still writes ``.agy/agents/`` and no error says why. 0.42.0 is the first whose
# ``agents list/show --json`` report routes and carry their warnings in ``warnings``; 0.42.1
# is the first whose ``agents show`` keeps them on a not-found error. 0.46.0 is the first
# whose ``build launch-bundle``, ``agents list`` and ``agents show`` accept
# ``--spawner-model`` and report ``fell_back_reason`` / ``cross-family``. 0.47.0 is the first
# that takes ``--exclude-provided`` and keeps it in ``.mars/machine.lock``. 0.47.6 is the first
# whose ``build launch-bundle`` accepts ``--inherited-{model,harness,effort,approval,sandbox}``
# and ranks them below the agent's profile and overlay. 0.47.7 is the first whose
# ``build launch-bundle`` accepts ``--inherited-rank`` (ranking inherited settings
# ``above-profile`` or ``below-profile``). 0.49.0 is the first whose host bundle agents
# outrank installed package and user-level agents of the same name and go to every target
# a sync writes native agents into, not only ``.agy``. 0.50.0 unifies the layer order across
# every kind, makes launch lookups read the winner sync recorded (with host winners read from
# ``--provided-root`` in place), adds ``[settings.native_agents]``, and writes ``.mars/.gitignore``
# itself. 0.54.0 is the first that installs one item per name, so a missing agent is only ever
# ``agent_not_found``, and names an agent by its filename; an older one renames its files back.
# 0.55.12 is the first that applies ``[agents.<name>] subagents``, in ``agents list`` and
# ``agents show`` as well as the bundle; an older one ignores a list the user emptied.
# 0.56.0 is the first whose ``link`` takes several names and whose ``init`` checks them first.
# 0.56.2 is the first whose ``list --json`` reports ``primary``, the packages' default agent.
MARS_MIN_VERSION = "0.56.2"
MARS_UPGRADE_HINT = (
    f"Meridian requires mars >= {MARS_MIN_VERSION}. Upgrade Meridian (for uv tools: "
    "uv tool upgrade meridian-cli); Meridian prefers its bundled Mars over PATH."
)

_MARS_VERSION_RE = re.compile(r"\bmars\s+(\d+)\.(\d+)\.(\d+)\b")
_MARS_VERSION_CACHE: dict[tuple[str, int, int], str] = {}


class MarsTooOldError(RuntimeError):
    """The installed Mars predates the minimum version or a flag Meridian requires."""


def _parse_semver(version: str) -> tuple[int, int, int]:
    parts = version.split(".")
    return (int(parts[0]), int(parts[1]), int(parts[2]))


_MIN_MARS_SEMVER = _parse_semver(MARS_MIN_VERSION)


def _mars_version_string(executable: str) -> str | None:
    resolved = Path(executable)
    if not resolved.is_absolute():
        found = shutil.which(executable)
        if found is None:
            return None
        resolved = Path(found)
    try:
        stat = resolved.stat()
    except OSError:
        return None
    cache_key = (resolved.resolve().as_posix(), stat.st_mtime_ns, stat.st_size)
    if (cached := _MARS_VERSION_CACHE.get(cache_key)) is not None:
        return cached
    try:
        result = subprocess.run(
            [executable, "--version"],
            check=False,
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (FileNotFoundError, OSError, subprocess.TimeoutExpired):
        return None
    if result.returncode != 0:
        return None
    first_line = (result.stdout or "").splitlines()[0] if result.stdout else ""
    match = _MARS_VERSION_RE.search(first_line)
    if match is None:
        return None
    version = f"{match.group(1)}.{match.group(2)}.{match.group(3)}"
    _MARS_VERSION_CACHE[cache_key] = version
    return version


def mars_version_error(executable: str) -> str | None:
    """Return an error message when *executable* is older than ``MARS_MIN_VERSION``."""

    version = _mars_version_string(executable)
    if version is None:
        return None
    if _parse_semver(version) < _MIN_MARS_SEMVER:
        return f"Installed Mars is {version}. {MARS_UPGRADE_HINT}"
    return None


def require_mars_version(executable: str) -> None:
    """Raise ``MarsTooOldError`` when *executable* is older than ``MARS_MIN_VERSION``."""

    error = mars_version_error(executable)
    if error is not None:
        raise MarsTooOldError(error)


def mars_unknown_flag(message: str) -> str | None:
    """Return the CLI flag name if *message* is clap's unknown-argument error from an older Mars."""

    match = re.search(r"unexpected argument '(--[a-z-]+)'", message)
    return match.group(1) if match is not None else None


@dataclass(frozen=True)
class MarsLocation:
    """Where a Mars command runs, and the ``--root`` that starts its walk-up, if any."""

    cwd: Path
    root_args: tuple[str, ...] = ()

    def command(self, executable: str, *args: str) -> list[str]:
        return [executable, *self.root_args, *args]


def mars_location(project_root: Path | None = None) -> MarsLocation:
    """Run Mars in the working directory; start its walk-up at Meridian's project when named.

    A project named by the caller or ``MERIDIAN_PROJECT_DIR`` that the working directory is not
    inside (an agent in a worktree) becomes ``--root``, which Mars treats only as the start of
    its walk-up and then chooses the root. Home is never a project, so a project named as
    exactly home names none and Mars walks up from the working directory. A relative path Mars
    reads resolves from the working directory when it exists there.
    """

    resolution = resolve_project_root_resolution(project_root)
    cwd = resolution.execution_cwd
    named = resolution.project_root
    if (
        resolution.source == "cwd"
        or cwd.is_relative_to(named)
        or named == get_home_path().expanduser().resolve()
    ):
        return MarsLocation(cwd=cwd)
    return MarsLocation(cwd=cwd, root_args=("--root", resolution.project_root.as_posix()))


def is_project_not_found(payload: object) -> bool:
    """Whether a Mars ``--json`` error says no project encloses where it looked."""

    if not isinstance(payload, dict):
        return False
    error = cast("dict[str, object]", payload).get("error")
    if not isinstance(error, dict):
        return False
    return cast("dict[str, object]", error).get("code") == "project_not_found"


class MarsRoot(BaseModel):
    """The root Mars used, as its ``--json`` output reports it."""

    model_config = ConfigDict(frozen=True)

    kind: Literal["project", "user"]
    path: Path

    @property
    def store(self) -> Path:
        # The user level is its own store; a project keeps its store in ``<path>/.mars``.
        return self.path if self.kind == "user" else self.path / ".mars"


def parse_mars_root(payload: object) -> MarsRoot | None:
    """The ``root`` of one Mars ``--json`` object, or None when it has none."""

    if not isinstance(payload, dict):
        return None
    try:
        return MarsRoot.model_validate(cast("dict[str, object]", payload).get("root"))
    except ValidationError:
        return None


# Mars's error code for an agent no content layer resolves.
MARS_AGENT_NOT_FOUND_CODE = "agent_not_found"


class MarsAgentNotFoundError(FileNotFoundError):
    """No content layer Mars reads has the agent."""

    def __init__(self, message: str, *, project: Path, warnings: Sequence[str] = ()) -> None:
        # Mars's warnings cover the whole project (a skipped file may be unrelated), so
        # they follow the standard hints instead of replacing them.
        message = (
            f"{message}\nList the agents Mars finds: "
            f"{command_for_reader('meridian spawn subagents --all', project=project)}\n"
            "Install one for every project: "
            f"{command_for_reader('meridian mars --user add <source>', project=project)}"
        )
        super().__init__("\n".join((message, *warnings)))


def provided_dir() -> Path:
    """This build's bundle directory: Meridian's own agents and skills, read in place."""

    return Path(meridian.__file__).resolve().parent / "mars"


# The Mars commands that run a project sync, each taking the host layer
# (``--provided-root HOST@VERSION=DIR``), as Mars's ``docs/cli/commands.md`` lists them.
# ``validate`` is a sync that writes nothing.
MARS_SYNCING_COMMANDS = frozenset(
    {
        "sync",
        "add",
        "remove",
        "upgrade",
        "repair",
        "rename",
        "override",
        "adopt",
        "link",
        "validate",
    }
)


def expected_provided_exclude(*, builtin_agents: bool) -> tuple[str, ...]:
    """Canonical ``--exclude-provided`` list matching Mars's ``provided::excluded_items``."""

    if builtin_agents:
        return ()
    return tuple(sorted({name.replace("\\", "/") for name in DEFAULT_BUILTIN_SUBAGENTS}))


def _provided_exclude_args(*, builtin_agents: bool) -> tuple[str, ...]:
    # ``spawn.builtin_agents = false`` drops only the delegation agents; ``inbox-router``,
    # the skills and the hook stay, because meridian-comms routes the inbox through it by name.
    return tuple(
        arg
        for name in expected_provided_exclude(builtin_agents=builtin_agents)
        for arg in ("--exclude-provided", name)
    )


def host_sync_reason(mars_root: MarsRoot, *, builtin_agents: bool) -> str | None:
    """Plain-language reason a mandatory host sync must run, or ``None`` when current.

    Mars 0.50 launch lookups read the winner ``mars sync`` recorded, so a project without a
    current ``[dependencies._provided-meridian]`` row serves stale or package agents until synced.
    Outside a project (user level) there is no project lock to sync.
    """

    if mars_root.kind != "project":
        return None
    lock_path = mars_root.store / "machine.lock"
    if not lock_path.is_file():
        return "This project hasn't been synced for this Meridian build yet"
    try:
        data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return "This project hasn't been synced for this Meridian build yet"
    deps = data.get("dependencies")
    if not isinstance(deps, dict):
        return "This project hasn't been synced for this Meridian build yet"
    host = cast("dict[str, object]", deps).get("_provided-meridian")
    if not isinstance(host, dict):
        return "This project hasn't been synced for this Meridian build yet"
    host_row = cast("dict[str, object]", host)

    # Check version before bundle path: an upgrade via a new wheel/venv changes both,
    # and the user-facing reason is the Meridian upgrade.
    recorded_version = host_row.get("version")
    if recorded_version != __version__:
        if isinstance(recorded_version, str) and recorded_version.strip():
            return f"Meridian was upgraded ({recorded_version.strip()} → {__version__})"
        return "Meridian was upgraded"

    raw_exclude = host_row.get("exclude")
    if raw_exclude is None:
        recorded_exclude: tuple[str, ...] = ()
    elif isinstance(raw_exclude, list) and all(
        isinstance(item, str) for item in cast("list[object]", raw_exclude)
    ):
        recorded_exclude = tuple(cast("list[str]", raw_exclude))
    else:
        return "spawn.builtin_agents changed"
    if recorded_exclude != expected_provided_exclude(builtin_agents=builtin_agents):
        return "spawn.builtin_agents changed"

    raw_path = host_row.get("path")
    if not isinstance(raw_path, str) or not raw_path.strip():
        return "Meridian's bundle path changed"
    recorded_path = Path(raw_path)
    if not recorded_path.is_absolute():
        recorded_path = mars_root.path / recorded_path
    resolved_recorded = recorded_path.resolve()
    staging = (mars_root.store / "provided").resolve()
    if resolved_recorded == staging or resolved_recorded.is_relative_to(staging):
        return "Meridian's bundle path changed"
    if resolved_recorded != provided_dir().resolve():
        return "Meridian's bundle path changed"
    return None


def host_sync_needed(mars_root: MarsRoot, *, builtin_agents: bool) -> bool:
    """Whether ``<project>/.mars/machine.lock`` is missing or disagrees with this build's host
    args."""

    return host_sync_reason(mars_root, builtin_agents=builtin_agents) is not None


def provided_sync_args(*, builtin_agents: bool) -> tuple[str, ...]:
    """A project sync's host layer: this build's bundle.

    Mars records the exclusions in ``.mars/machine.lock``, so a plain ``mars sync`` keeps them.
    """

    return (
        "--provided-root",
        f"meridian@{__version__}={provided_dir().as_posix()}",
        *_provided_exclude_args(builtin_agents=builtin_agents),
    )


def mars_content_args(*, builtin_agents: bool) -> tuple[str, ...]:
    """This build's bundle, with ``--exclude-provided`` when built-in agents are off."""

    return (
        "--provided-root",
        provided_dir().as_posix(),
        *_provided_exclude_args(builtin_agents=builtin_agents),
    )


__all__ = [
    "MARS_AGENT_NOT_FOUND_CODE",
    "MARS_MIN_VERSION",
    "MARS_SYNCING_COMMANDS",
    "MARS_UPGRADE_HINT",
    "MarsAgentNotFoundError",
    "MarsLocation",
    "MarsRoot",
    "MarsTooOldError",
    "expected_provided_exclude",
    "host_sync_needed",
    "host_sync_reason",
    "is_project_not_found",
    "mars_content_args",
    "mars_location",
    "mars_unknown_flag",
    "mars_version_error",
    "parse_mars_root",
    "provided_dir",
    "provided_sync_args",
    "require_mars_version",
]
