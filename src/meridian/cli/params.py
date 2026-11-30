"""Markers a handler puts on a parameter, read by ``machine_forward`` before the handler runs.

A marker goes in the parameter's ``Annotated`` metadata beside its ``Parameter``:
``Annotated[str | None, Target, Parameter(...)]``.

- ``Target``: the value is a reference that says where the command runs. ``<machine>/<id>``
  for another machine sends the whole command there. A reference the command only resolves
  (``spawn --from``, ``inbox offer``'s session) is plain and has no marker: the command runs
  here.
- ``Carried.PROMPT`` / ``Carried.REASON``: a file of the caller's text, read before forwarding.
  References carry a fallback copy with ``Carried.REFERENCES``; the receiver prefers its own file.
- ``Stdin``: the value ``-`` means "read stdin". Sent to another machine, this machine's stdin
  goes with the request. No other parameter's ``-`` reads stdin there.
"""

from __future__ import annotations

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


__all__ = ["Carried", "Stdin", "Target"]
