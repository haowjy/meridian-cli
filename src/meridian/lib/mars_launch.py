"""How Meridian finds and runs Mars: every Mars subprocess takes ``mars_env()``.

Imported by the ``meridian mars hook`` fast path, so it stays light: stdlib and
``python_module`` only.
"""

from __future__ import annotations

import os
import shutil
from collections.abc import Mapping, Sequence

from meridian import __version__
from meridian.lib.platform.python_module import installed_executable

MARS_NOT_FOUND = "Failed to execute 'mars'. Install meridian with dependencies and retry."


def resolve_mars_executable() -> str | None:
    """Prefer the Mars binary from this install environment over ``PATH``."""
    return installed_executable("mars") or shutil.which("mars")


def mars_env(
    base: Mapping[str, str] | None = None,
    *,
    delivers_agents: Sequence[str] | None = None,
) -> dict[str, str]:
    """The environment Meridian runs Mars with: *base* (default ``os.environ``) plus
    what tells Mars it runs under Meridian.

    *delivers_agents* is for a command that writes: the harnesses whose plugin delivers
    agent profiles, so Mars writes no native agent files for them. Given, it alone sets
    ``MERIDIAN_DELIVERS_AGENTS`` (empty removes an inherited value); ``None`` leaves the
    inherited value, so a read-only command needs no config.
    """
    env = dict(os.environ if base is None else base)
    env.setdefault("MERIDIAN_MANAGED", "1")
    env["MERIDIAN_VERSION"] = __version__
    if delivers_agents is not None:
        env.pop("MERIDIAN_DELIVERS_AGENTS", None)
        if delivers_agents:
            env["MERIDIAN_DELIVERS_AGENTS"] = ",".join(delivers_agents)
    return env


__all__ = ["MARS_NOT_FOUND", "mars_env", "resolve_mars_executable"]
