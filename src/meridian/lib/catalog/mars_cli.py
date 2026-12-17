"""How Meridian calls Mars: where it runs, and what it adds to a lookup or a sync.

Mars chooses the root. Meridian runs it in the caller's working directory, so a relative path
the caller typed means what they meant, and names Meridian's project only as where Mars's
walk-up starts (``mars_location``). Mars uses the nearest project, else the user level for a
lookup; a write with no project fails with ``project_not_found``. Every ``--json`` object Mars
prints says which root it used (``MarsRoot``).
"""

from __future__ import annotations

import re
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
# ``mars sync --provided-root``, and reports ``agent_not_found`` and ``agent_renamed``.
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
# a sync writes native agents into, not only ``.agy``.
MARS_MIN_VERSION = "0.49.0"
MARS_UPGRADE_HINT = (
    f"Meridian requires mars >= {MARS_MIN_VERSION}. Upgrade Meridian (for uv tools: "
    "uv tool upgrade meridian-cli); Meridian prefers its bundled Mars over PATH."
)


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


# Mars's error codes for an agent no content layer resolves. ``agent_renamed``: only the
# ``<name>__<source>`` copies of a name collision exist, and the message names them.
MARS_AGENT_NOT_FOUND_CODES = frozenset({"agent_not_found", "agent_renamed"})


class MarsAgentNotFoundError(FileNotFoundError):
    """No content layer Mars reads has the agent, or only its renamed copies."""

    def __init__(
        self, code: str, message: str, *, project: Path, warnings: Sequence[str] = ()
    ) -> None:
        if code == "agent_not_found":
            # Mars's warnings cover the whole project (a skipped file may be unrelated), so
            # they follow the standard hints instead of replacing them.
            message = (
                f"{message}\nList the agents Mars finds: "
                f"{command_for_reader('meridian spawn subagents --all', project=project)}\n"
                "Install one for every project: "
                f"{command_for_reader('meridian mars --user add <source>', project=project)}"
            )
            if warnings:
                message = "\n".join((message, *warnings))
        super().__init__(message)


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


def _provided_exclude_args(*, builtin_agents: bool) -> tuple[str, ...]:
    # ``spawn.builtin_agents = false`` drops only the delegation agents; ``inbox-router``,
    # the skills and the hook stay, because meridian-comms routes the inbox through it by name.
    if builtin_agents:
        return ()
    return tuple(arg for name in DEFAULT_BUILTIN_SUBAGENTS for arg in ("--exclude-provided", name))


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
    "MARS_AGENT_NOT_FOUND_CODES",
    "MARS_MIN_VERSION",
    "MARS_SYNCING_COMMANDS",
    "MARS_UPGRADE_HINT",
    "MarsAgentNotFoundError",
    "MarsLocation",
    "MarsRoot",
    "is_project_not_found",
    "mars_content_args",
    "mars_location",
    "mars_unknown_flag",
    "parse_mars_root",
    "provided_dir",
    "provided_sync_args",
]
