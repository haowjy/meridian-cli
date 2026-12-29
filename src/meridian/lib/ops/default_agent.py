"""The agent plain ``meridian`` starts: a setting's, else the project's packages'.

The launch, ``config`` and ``init`` all ask here. Nothing stores a package's answer, because an
upgrade, a rename or a removed package changes it.
"""

from __future__ import annotations

from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict

from meridian.lib.config.loader import LoadedConfig
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.ops.mars import PackageAgent, mars_package_agent

_PRIMARY_AGENT = ("primary", "agent")


class DefaultAgent(BaseModel):
    """Which agent a primary starts with when neither its flags nor its source name one."""

    model_config = ConfigDict(frozen=True)

    # None starts with no agent: a setting is empty, or nothing (``builtin``) names one.
    agent: str | None = None
    source: Literal["env var", "file", "user-config", "package", "builtin"] = "builtin"
    env_var: str | None = None
    file: Path | None = None
    package: str | None = None
    # Mars has no answer because no sync has recorded one yet; a launch syncs first.
    sync_pending: bool = False

    def describe(self) -> str:
        """``muse (default of package writing)``."""

        if self.package is not None:
            return f"{self.agent} (default of {package_label(self.package)})"
        if self.sync_pending:
            sync = command_for_reader("meridian mars sync")
            return (
                "not known yet (no Mars sync has recorded the packages' default agent: a launch "
                f"syncs first, or run `{sync}`)"
            )
        if self.source == "builtin":
            return "none (no setting or package names one)"
        where = self.env_var or (
            self.file.name if self.source == "file" and self.file is not None else str(self.file)
        )
        if self.agent is None:
            return f"none (empty in {where})"
        return f"{self.agent} (set in {where})"


def package_label(source: str) -> str:
    # Mars's name for the project's own ``[package]``.
    return "this project's own package" if source == "_self" else f"package {source}"


def default_agent(loaded: LoadedConfig, project_root: Path) -> DefaultAgent:
    """The setting that decides, else the packages' answer. Mars is asked only when none does."""

    configured = loaded.config.primary.agent
    if configured is not None:
        source = next(entry for entry in loaded.sources if entry.path == _PRIMARY_AGENT)
        return DefaultAgent(
            agent=configured or None,
            source=source.source,
            env_var=source.env_var,
            file=source.file,
        )
    answer = mars_package_agent(project_root)
    if isinstance(answer, PackageAgent):
        return DefaultAgent(agent=answer.agent, source="package", package=answer.source)
    return DefaultAgent(sync_pending=answer == "sync-pending")


def spawn_default_agent(env_agent: str | None) -> DefaultAgent:
    """A spawn's default: ``MERIDIAN_AGENT``, as the caller's environment had it, or none.

    ``primary.agent`` and the packages' choice are for the session a person starts.
    """

    if env_agent is None:
        return DefaultAgent()
    return DefaultAgent(agent=env_agent, source="env var", env_var="MERIDIAN_AGENT")


__all__ = ["DefaultAgent", "default_agent", "package_label", "spawn_default_agent"]
