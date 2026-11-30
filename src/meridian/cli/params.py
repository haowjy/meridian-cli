"""Markers a handler puts on a parameter, read by ``machine_forward`` before the handler runs.

A marker goes in the parameter's ``Annotated`` metadata beside its ``Parameter``:
``Annotated[str | None, Target, Parameter(...)]``.

- ``Target``: the value is a reference that says where the command runs. ``<machine>/<id>``
  for another machine sends the whole command there. A reference the command only resolves
  (``spawn --from``, ``inbox offer``'s session) is plain and has no marker: the command runs
  here.
- ``Carried()``: a file of the caller's text, read before forwarding. References carry a
  fallback copy with ``Carried(reference=True)``; the receiver prefers its own file.
- ``Stdin``: the value ``-`` means "read stdin". Sent to another machine, this machine's stdin
  goes with the request. No other parameter's ``-`` reads stdin there.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Final, final


@final
class _Marker:
    def __init__(self, name: str) -> None:
        self.name = name

    def __repr__(self) -> str:
        return self.name


Target: Final = _Marker("Target")
Stdin: Final = _Marker("Stdin")


@dataclass(frozen=True)
class Carried:
    reference: bool = False


__all__ = ["Carried", "Stdin", "Target"]
