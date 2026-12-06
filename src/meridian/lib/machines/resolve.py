"""Which machine a name means: this one, or a saved one."""

from __future__ import annotations

from collections.abc import Sequence

from meridian.lib.core.refs import SELECTORS, parse_ref
from meridian.lib.state.machine_identity import (
    MachineIdentity,
    MachineIdentityError,
    read_or_create_machine_identity,
)
from meridian.lib.state.saved_machines import SavedMachine, SavedMachinesError, read_saved_machines


class MachineError(Exception):
    """A machine can't be named or reached; *kind* is one of the message error kinds."""

    def __init__(self, kind: str, text: str) -> None:
        super().__init__(text)
        self.kind = kind
        self.text = text


def this_machine() -> MachineIdentity:
    try:
        return read_or_create_machine_identity()
    except MachineIdentityError as exc:
        raise MachineError("failed", str(exc)) from exc


def resolve_machine(name: str) -> MachineIdentity | SavedMachine:
    """This machine's identity, or the saved machine *name* means.

    Order: this machine's name, a saved machine's name, one of this machine's former names,
    a saved machine's former name. A current name always beats a former one. The saved list
    is not read for this machine's own current name, so it works with a damaged list.
    """

    here = this_machine()
    if name == here.name:
        return here
    try:
        saved = read_saved_machines()
    except SavedMachinesError as exc:
        raise MachineError("failed", str(exc)) from exc
    for entry in saved:
        if entry.name == name:
            return here if entry.id == here.id else entry
    if name in here.was:
        return here
    former = [entry for entry in saved if name in entry.was]
    if len(former) > 1:
        names = " and ".join(f"`{entry.name}`" for entry in former)
        raise MachineError(
            "ambiguous",
            f"`{name}` is a former name of {names}; remove one with `meridian machine remove`",
        )
    if former:
        return here if former[0].id == here.id else former[0]
    raise MachineError(
        "not_found", f"unknown machine `{name}`; `meridian machine list` shows the saved ones"
    )


def other_machine(
    refs: Sequence[str], *, option_machine: SavedMachine | None
) -> SavedMachine | None:
    """The one other machine *refs* and ``--machine`` name, or ``None`` when it is this one.

    The one place that turns a reference into another machine: for the command as a whole,
    for ``message``'s address, for ``inbox offer``'s session and for each ``--from`` source.
    Raises ``MachineError`` for an unknown machine, two machines in one command, and a machine
    beside a bare ID. A selector (``@latest``) counts as a bare ID. Any other ``@`` value
    (``message``'s ``@person``) is no session: it is refused beside a machine, and alone it
    is left to the command's own parser, so every reference that names a machine parses.
    """

    remote = {option_machine.id: option_machine} if option_machine is not None else {}
    bare = False
    own_named = False
    unsent: str | None = None
    for raw in refs:
        value = raw.strip()
        if value.startswith("@") and value not in SELECTORS:
            unsent = value
            continue
        try:
            parsed = parse_ref(value)
        except ValueError as exc:
            raise MachineError("usage", str(exc)) from exc
        if parsed.machine is None:
            bare = True
            continue
        resolved = resolve_machine(parsed.machine)
        if isinstance(resolved, SavedMachine):
            remote[resolved.id] = resolved
        else:
            own_named = True
    if not remote:
        return None
    if unsent is not None:
        raise MachineError("usage", f"`{unsent}` is no session and doesn't reach another machine")
    if len(remote) > 1 or own_named or (bare and option_machine is None):
        raise MachineError(
            "usage",
            "two machines in one command: name one machine, in `--machine` or in the references",
        )
    return next(iter(remote.values()))


__all__ = ["MachineError", "other_machine", "resolve_machine", "this_machine"]
