"""The terminal a multiplexer (tmux or herdr) holds for this process.

The only module that reads ``TMUX_PANE``, ``TMUX`` or ``HC_TERMINAL_ID``;
``meridian.dev.lints`` rejects those names anywhere else.
"""

from __future__ import annotations

import json
import re
import shlex
import subprocess
from collections.abc import Mapping
from typing import Literal, cast

from pydantic import BaseModel, ConfigDict

_TMUX_PANE = re.compile(r"%[0-9]+")
_HERDR_TERMINAL = re.compile(r"t[0-9a-z]+")
_NAME_TIMEOUT_SECONDS = 2


class MuxTerminal(BaseModel):
    """Where a process ran: a tmux pane or a herdr terminal.

    ``id`` is empty for a record an older build wrote, which kept only the tmux name.
    """

    # Fields a newer build adds survive this build's session index rows.
    model_config = ConfigDict(frozen=True, extra="allow")

    kind: Literal["tmux", "herdr"]
    id: str = ""
    socket: str = ""
    name: str = ""

    @property
    def label(self) -> str:
        return self.name or self.id

    @property
    def session(self) -> str:
        """The tmux session part of ``#S:#W``, or the herdr name."""

        return self.name.partition(":")[0] if self.kind == "tmux" else self.name


def valid_id(kind: Literal["tmux", "herdr"], value: str) -> bool:
    return bool((_TMUX_PANE if kind == "tmux" else _HERDR_TERMINAL).fullmatch(value))


def _tmux_socket(env: Mapping[str, str]) -> str:
    return env.get("TMUX", "").partition(",")[0]


def current_mux_terminal(env: Mapping[str, str]) -> MuxTerminal | None:
    """The mux terminal ``env`` runs in, from the environment alone."""

    # Inside tmux, HC_TERMINAL_ID names the outer herdr terminal, not this pane.
    if pane := env.get("TMUX_PANE"):
        if not valid_id("tmux", pane):
            return None
        return MuxTerminal(kind="tmux", id=pane, socket=_tmux_socket(env))
    if (terminal := env.get("HC_TERMINAL_ID")) and valid_id("herdr", terminal):
        return MuxTerminal(kind="herdr", id=terminal)
    return None


def _run(argv: list[str]) -> str | None:
    try:
        result = subprocess.run(
            argv, check=True, capture_output=True, text=True, timeout=_NAME_TIMEOUT_SECONDS
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return result.stdout


def tmux_argv(term: MuxTerminal, *args: str) -> list[str]:
    return ["tmux", *(("-S", term.socket) if term.socket else ()), *args]


def _herdr_name(output: str) -> str:
    try:
        info = json.loads(output)
    except ValueError:
        return ""
    if not isinstance(info, dict):
        return ""
    fields = cast("dict[str, object]", info)
    labels = fields.get("labels")
    where = cast("dict[str, object]", labels).get("where") if isinstance(labels, dict) else None
    for value in (fields.get("name"), where):
        if isinstance(value, str) and value.strip():
            return value.strip()
    return ""


def with_name(term: MuxTerminal | None) -> MuxTerminal | None:
    """``term`` with the name its multiplexer gives it now; unchanged when it can't say."""

    if term is None or not term.id:
        return term
    if term.kind == "tmux":
        output = _run(tmux_argv(term, "display-message", "-p", "-t", term.id, "#S:#W"))
        name = (output or "").strip()
        # tmux succeeds for a vanished pane but expands its session and window as ":".
        if not name.partition(":")[0]:
            name = ""
    else:
        output = _run(["hc", "get", term.id, "--json"])
        name = _herdr_name(output) if output else ""
    return term.model_copy(update={"name": name}) if name else term


def attach_command(term: MuxTerminal, env: Mapping[str, str]) -> str | None:
    """The shell command that puts a reader running in ``env`` on ``term``."""

    if not term.id:
        return None
    if term.kind == "herdr":
        return shlex.join(["hc", "attach", term.id])
    if term.socket and term.socket == _tmux_socket(env):
        # The reader's own server: move its client rather than nest a second one.
        return shlex.join(tmux_argv(term, "switch-client", "-t", term.id))
    # From inside another tmux server, switch-client would move that server's
    # client, and a nested attach is refused while TMUX is set.
    prefix = ["env", "-u", "TMUX"] if env.get("TMUX") else []
    return shlex.join([*prefix, *tmux_argv(term, "attach", "-t", term.id)])


__all__ = [
    "MuxTerminal",
    "attach_command",
    "current_mux_terminal",
    "tmux_argv",
    "valid_id",
    "with_name",
]
