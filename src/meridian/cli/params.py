"""Markers a handler puts on a parameter, read by ``machine_forward`` before the handler runs.

A marker goes in the parameter's ``Annotated`` metadata beside its ``Parameter``:
``Annotated[str | None, Target, Parameter(...)]``.

- ``Target``: the value is a reference that says where the command runs. ``<machine>/<id>``
  for another machine sends the whole command there. A reference the command only resolves
  (``spawn --from``, ``inbox offer``'s session) is plain and has no marker: the command runs
  here.
- ``ForwardInHandler``: for matching ``Target`` values, the handler sends the remote request
  and processes its answer, rather than forwarding the whole command.
- ``Carried.PROMPT`` / ``Carried.REASON``: a file of the caller's text, read before forwarding.
  References carry a fallback copy with ``Carried.REFERENCES``; the receiver prefers its own file.
- ``Stdin``: the value ``-`` means "read stdin". Sent to another machine, this machine's stdin
  goes with the request. No other parameter's ``-`` reads stdin there.
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Final, final

from meridian.lib.machines.caller import Carried


@final
class _Marker:
    def __init__(self, name: str) -> None:
        self.name = name

    def __repr__(self) -> str:
        return self.name


Target: Final = _Marker("Target")
Stdin: Final = _Marker("Stdin")


# Ref forms in help, by what the command does with the target. A chat ID names the run live
# in that chat now, else the spawn that ran it. `locate_run` also accepts @-selectors
# everywhere; they name finished spawns, so help lists them only where inspecting one makes
# sense. A raw harness session ID resolves too, but help leaves it to `--continue` /
# `--fork`, which document it.
RUNNING_REF_FORMS: Final = (
    "spawn ID or chat ID (a chat names the run live in it now, else the spawn that ran it)"
)
INSPECT_REF_FORMS: Final = f"{RUNNING_REF_FORMS}, or @latest / @last-failed / @last-completed"
SELECTORS_NOTE: Final = "@-selectors also resolve but name finished spawns"
# For a command that acts on a chat (`locate_chat`), not on a run.
CHAT_REF_FORMS: Final = (
    "chat ID, or spawn ID or @latest / @last-failed / @last-completed "
    "(the chat that spawn continues in)"
)


@dataclass(frozen=True)
class ForwardInHandler:
    """For selected Target values, the handler sends and interprets the remote request."""

    matches: Callable[[str], bool]


__all__ = [
    "CHAT_REF_FORMS",
    "INSPECT_REF_FORMS",
    "RUNNING_REF_FORMS",
    "SELECTORS_NOTE",
    "Carried",
    "ForwardInHandler",
    "Stdin",
    "Target",
]
