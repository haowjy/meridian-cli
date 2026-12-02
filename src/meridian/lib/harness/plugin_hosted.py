"""The one entry for harnesses whose plugin hosts their sessions (``agy``).

Meridian execs interactive sessions directly, or the person starts them by hand.
The harness's plugin writes and holds each row; no Meridian runner owns the session.
Headless spawns have a runner and use process ports instead.

Their package holds what runs inside the person's session: ``commands.run_command(argv)``
for ``meridian harness-hook|harness-mcp|harness-watch <harness> ...``, and
``notices.send_owed_notices()`` for work a closed session left. It also says where the
sessions live: ``state.native_store()``; the package's ``adapter.py`` reads them. And
whether its plugin delivers agent profiles, so Mars writes no native agent files for it:
``state.delivers_agents(config)``. A shell with no Meridian IDs asks ``shell_session.resolve(env)``
for the held spawn, chat and project. Callers use this module and never name a harness. A new
one is a package with those and its name in ``core/types.PLUGIN_HOSTED``.
``harness-watch`` is the background command that wakes an idle session; ``harness-hook`` also
runs at the end of every turn. Imports nothing heavy: both dispatch from ``cli/entrypoint.py``
and the hook runs before every model call.
"""

from __future__ import annotations

import importlib
from collections.abc import Mapping, Sequence
from typing import TYPE_CHECKING

from meridian.lib.core.types import PLUGIN_HOSTED

if TYPE_CHECKING:
    from pathlib import Path

    from meridian.lib.config.models import MeridianConfig
    from meridian.lib.core.types import SpawnId
    from meridian.lib.state.session_store import SessionRecord
    from meridian.lib.state.spawn_store import SpawnRecord

_COMMANDS = ("harness-hook", "harness-mcp", "harness-watch")
_PACKAGES = {name: f"meridian.lib.harness.{name}" for name in PLUGIN_HOSTED}


def is_plugin_hosted(name: str | None) -> bool:
    """Whether a stored harness name is one whose plugin hosts its sessions.

    A name no build knows (a removed harness) is not: its rows keep their old rules.
    """

    return name in PLUGIN_HOSTED


def holds_row(row: SpawnRecord | SessionRecord) -> bool:
    """Whether this row belongs to the interactive plugin rather than a runner."""
    return row.kind == "primary" and is_plugin_hosted(row.harness)


def run_command(argv: Sequence[str]) -> int | None:
    """Run a plugin-hosted harness's argv command, or return None when ``argv`` is not one."""

    if len(argv) < 2 or argv[0] not in _COMMANDS or argv[1] not in _PACKAGES:
        return None
    commands = importlib.import_module(f"{_PACKAGES[argv[1]]}.commands")
    return commands.run_command(argv)


def native_store(name: str) -> str | None:
    """Where a plugin-hosted harness keeps its native sessions, or None for any other name.

    Fixed by the harness's own layout, so a chat's record never stores it and older builds
    read the record unchanged. Light: key completion calls it.
    """

    if name not in _PACKAGES:
        return None
    return str(importlib.import_module(f"{_PACKAGES[name]}.state").native_store())


def delivered_agents(config: MeridianConfig) -> tuple[str, ...]:
    """The plugin-hosted harnesses whose plugin delivers the agent profile, sorted.

    A writing Mars command takes them as ``mars_env(delivers_agents=...)``, so a sync writes
    no native agent files for them; each package's ``state.delivers_agents(config)`` answers
    for its harness.
    """

    return tuple(
        name
        for name, package in sorted(_PACKAGES.items())
        if importlib.import_module(f"{package}.state").delivers_agents(config)
    )


def resolve_shell_session(environ: Mapping[str, str]) -> tuple[SpawnId, str, Path] | None:
    """Identity a plugin holds for the invoking shell, or none without a unique match."""

    matches: list[tuple[SpawnId, str, Path]] = []
    for package in _PACKAGES.values():
        session = importlib.import_module(f"{package}.shell_session").resolve(environ)
        if session is not None:
            matches.append(session)
    return matches[0] if len(matches) == 1 else None


def send_owed_notices() -> None:
    """Tell the senders of messages that closed sessions never showed their model."""

    for package in _PACKAGES.values():
        importlib.import_module(f"{package}.notices").send_owed_notices()


__all__ = [
    "delivered_agents",
    "is_plugin_hosted",
    "native_store",
    "resolve_shell_session",
    "run_command",
    "send_owed_notices",
]
