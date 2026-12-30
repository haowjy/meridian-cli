"""The address grammar of ``meridian message``: which receiver a typed address names.

``@…`` is tested here and everything else goes to ``parse_ref``, the one place that knows the
reference forms, but for a search, which is what a message alone takes: any other text with a
slash in it. Only the form is checked here; whether a session or a person exists is the
route's question. An address that fits no form is an error and is never guessed to be a
person: a mistyped session ID must not end up in Slack.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Final

from meridian.lib.core.refs import SELECTORS, parse_ref
from meridian.lib.machines.caller import is_machine_call
from meridian.lib.state.machine_identity import machine_identity_or_none
from meridian.lib.state.saved_machines import SavedMachine

_MAX_PERSON_ADDRESS_BYTES: Final = 256
_SESSION_KINDS: Final = ("spawn", "chat", "machine")
_WORD_RE: Final = re.compile(r"[^\W_]+")


class AddressError(Exception):
    """The address can't be used; *kind* is one of the message error kinds."""

    def __init__(self, kind: str, text: str) -> None:
        super().__init__(text)
        self.kind = kind
        self.text = text


@dataclass(frozen=True)
class SessionAddress:
    """A session on this machine, by bare spawn or chat ID."""

    id: str


@dataclass(frozen=True)
class MachineAddress:
    """A session on a saved machine, by bare spawn or chat ID."""

    machine: SavedMachine
    id: str


@dataclass(frozen=True)
class PersonAddress:
    """``@…``: a person or a thread, passed to the people program as typed."""

    address: str


@dataclass(frozen=True)
class InboxAddress:
    """``inbox``: this machine's inbox, where a message waits for a session to take it."""


@dataclass(frozen=True)
class SearchAddress:
    """``[<machine>/]<project>/<role>``, each of them a name or part of one: a search for a
    running session (``message/search.py``)."""

    place: str
    """The project, with or without its machine: a project ID may hold a slash, so only the
    search can tell."""
    role: str

    @property
    def text(self) -> str:
        return f"{self.place}/{self.role}"


def name_words(name: str) -> list[str]:
    """A typed or stored name as the words a search compares: case and punctuation don't count,
    so ``product lead`` is ``product-lead``."""

    return _WORD_RE.findall(name.casefold())


def search_address(raw: str) -> SearchAddress | None:
    """*raw* as a search. An address that already means something is never one: an ID or
    ``inbox`` after the last slash keeps its meaning, or stays an error."""

    try:
        ref = parse_ref(raw)
    except ValueError:
        return None
    place, slash, role = (part.strip() for part in ref.value.rpartition("/"))
    if ref.kind != "native" or not slash or not ref.value.isprintable():
        return None
    try:
        if parse_ref(role).kind != "native":
            return None
    except ValueError:
        return None
    if not all(name_words(part) for part in (*place.split("/"), role)):
        return None
    return SearchAddress(place, role)


def answers_here(raw: str) -> bool:
    """Whether a message to *raw* is worked on by the sender's machine even when the receiver is
    on another: it keeps unsent text, and it runs the search."""

    return is_session_address(raw) or search_address(raw) is not None


def local_machine_name() -> str | None:
    """This machine's name, for ``machine`` in the JSON; ``None`` when its identity file
    can't be created."""

    identity = machine_identity_or_none()
    return identity.name if identity is not None else None


def _person_address(address: str) -> PersonAddress:
    if len(address) == 1:
        raise AddressError("usage", "an address that starts with @ needs a name after it")
    if any(char.isspace() or not char.isprintable() for char in address):
        raise AddressError("usage", "an @ address has no whitespace or control characters")
    if len(address.encode("utf-8")) > _MAX_PERSON_ADDRESS_BYTES:
        raise AddressError("usage", f"an @ address is at most {_MAX_PERSON_ADDRESS_BYTES} bytes")
    return PersonAddress(address)


def is_address_form(raw: str) -> bool:
    """True when *raw* has the form of a session or person address, on any machine.

    For an address Meridian stores and prints back as a reply command: nothing is
    resolved, so a machine this one has not saved passes.
    """

    if raw.startswith("@"):
        return len(raw) > 1 and raw not in SELECTORS
    return is_session_address(raw)


def is_session_address(raw: str) -> bool:
    try:
        return parse_ref(raw).kind in _SESSION_KINDS
    except ValueError:
        return False


def parse_address(
    raw: str, *, machine: SavedMachine | None = None
) -> SessionAddress | MachineAddress | PersonAddress | InboxAddress | SearchAddress:
    """Classify *raw* (already trimmed). *machine* is the other machine the command names,
    from ``other_machine``: the one place that decides it. ``None`` means this machine."""

    if raw.startswith("@"):
        if raw in SELECTORS:
            raise AddressError(
                "usage",
                f"{raw} names a session by its state, not an address: "
                "send to the session's spawn ID or chat ID",
            )
        if is_machine_call():
            raise AddressError("refused", "an @ address doesn't reach another machine")
        return _person_address(raw)

    try:
        ref = parse_ref(raw)
    except ValueError as exc:
        raise AddressError("usage", str(exc)) from exc
    if ref.kind == "inbox":
        if machine is not None:
            # `meridian message <machine>/inbox` runs on that machine whole; a command running
            # here sends only to a session there.
            raise AddressError("usage", f"another machine's inbox is not reached from here: {raw}")
        return InboxAddress()
    if (search := search_address(raw)) is not None:
        return search
    if ref.kind not in _SESSION_KINDS:
        raise AddressError(
            "usage",
            f"`{raw}` is not an address: use a spawn ID (p123), a chat ID (c123), "
            "`<machine>/<id>`, `<project>/<role>`, an @person, `inbox` or `<machine>/inbox`",
        )
    return SessionAddress(ref.value) if machine is None else MachineAddress(machine, ref.value)


__all__ = [
    "AddressError",
    "InboxAddress",
    "MachineAddress",
    "PersonAddress",
    "SearchAddress",
    "SessionAddress",
    "answers_here",
    "is_address_form",
    "is_session_address",
    "local_machine_name",
    "name_words",
    "parse_address",
    "search_address",
]
