"""What ``meridian message`` returns, whichever route carried the message.

One result type for the control socket, the people program and (later) a saved machine,
and one printer, so a route can't print or exit on its own and every failure has a kind.
"""

from __future__ import annotations

import json
import sys
from collections.abc import Sequence
from dataclasses import dataclass, field
from typing import Final, Literal, Self, TextIO, cast

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator, model_validator

from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.formatting import clip, tabular
from meridian.lib.core.refs import is_chat_id, is_spawn_id
from meridian.lib.inbox.fields import shown
from meridian.lib.state.session_fold import LineageKind
from meridian.lib.utils.json_shapes import json_object

# The closed list: only ``maybe_delivered`` means the message may have arrived. Another
# kind asserts that nothing was sent, so a script may send again.
ERROR_KINDS: Final = frozenset(
    {
        "usage",
        "not_found",
        "ambiguous",
        "cold",
        "not_running",
        "no_route",
        "too_large",
        "sandboxed",
        "refused",
        "version",
        "unreachable",
        "auth",
        "host_key",
        "maybe_delivered",
        "failed",
    }
)


MAX_SUCCESSORS: Final = 20
MAX_SUCCESSOR_HOPS: Final = 16
_SUCCESSORS_IN_TEXT: Final = 5
_ABOUT_WIDTH: Final = 60

type SuccessorStatus = Literal["running", "idle", "succeeded", "failed", "cancelled", "unknown"]


class Successor(BaseModel):
    """A session that carried on the addressed session's work.

    Another machine's answer carries these, so the model is what lets one in: IDs by shape,
    names without control characters, everything else from a closed set.
    """

    model_config = ConfigDict(frozen=True, strict=True)

    chat_id: str
    spawn_id: str | None = None
    kind: Literal["primary", "spawn"]
    relation: LineageKind
    """How it came from the addressed session. Over several hops: ``fork`` when any was one, else
    ``from`` when any was, else ``moved``."""
    hops: int = Field(ge=1, le=MAX_SUCCESSOR_HOPS)
    live: bool
    status: SuccessorStatus
    idle: Literal["warm", "cold"] | None = None
    agent: str | None = None
    work: str | None = None
    claimed: bool = False
    """Its ID is machine-wide (``Retry.claimed``)."""
    command: str | None = None
    """Sends the saved text to it. Written by the sender's machine, never read from another."""

    @field_validator("agent", "work")
    @classmethod
    def _printable(cls, value: str | None) -> str | None:
        return shown(value).strip() or None if value is not None else None

    @model_validator(mode="after")
    def _consistent(self) -> Self:
        if not is_chat_id(self.chat_id) or not (
            self.spawn_id is None or is_spawn_id(self.spawn_id)
        ):
            raise ValueError("not a session ID")
        if self.live != (self.status in ("running", "idle")):
            raise ValueError("a live session is running or idle")
        if self.idle is not None and self.status != "idle":
            raise ValueError("only an idle session's cache is warm or cold")
        return self

    @property
    def state(self) -> str:
        if not self.live:
            return "ended" if self.status == "unknown" else f"ended ({self.status})"
        return f"{self.status} ({self.idle})" if self.idle is not None else self.status


def read_successors(value: object) -> tuple[Successor, ...]:
    """The successors in another machine's answer; an entry that isn't one is left out."""

    found: dict[str, Successor] = {}
    for item in cast("list[object]", value)[:MAX_SUCCESSORS] if isinstance(value, list) else ():
        entry = json_object(item)
        if entry is None:
            continue
        try:
            successor = Successor.model_validate({**entry, "command": None})
        except ValidationError:
            continue
        found.setdefault(successor.chat_id, successor)
    return tuple(found.values())


def also_continued(source: str, successors: Sequence[Successor], *, machine: str | None) -> str:
    """The note of a message that woke *source* although its work also went on elsewhere.
    *machine* is this one's name when the reader is on another."""

    named = [
        (f"{machine}/{entry.chat_id}" if machine is not None and entry.claimed else entry.chat_id)
        + f" ({', '.join(filter(None, (entry.state, entry.agent, _work(entry))))})"
        for entry in successors[:_SUCCESSORS_IN_TEXT]
    ]
    more = len(successors) - len(named)
    return f"Note: work from {source} also continued in {', '.join(named)}" + (
        f" and {more} more." if more else "."
    )


def _work(successor: Successor) -> str | None:
    return f"work: {successor.work}" if successor.work is not None else None


@dataclass(frozen=True)
class Match:
    """A session a search found: running, or with ``ended_at`` the last to hold the role."""

    id: str
    spawn_id: str
    machine: str
    remote: bool
    """On a saved machine, whose name its address then needs."""
    project_name: str
    project_id: str | None
    agent: str
    work_id: str | None
    desc: str | None
    state: str
    """What it is doing, or how long ago it was active, as ``meridian live`` says it."""
    idle_since: str | None = None
    place_full: bool = False
    """The address gave its project, and its machine if any, in full."""
    full: bool = False
    """It gave its role in full too."""
    ended_at: str | None = None
    project_root: str | None = None
    claimed: bool = False
    command: str | None = None
    """Sends the saved text to it."""

    @property
    def address(self) -> str:
        return f"{self.machine}/{self.id}" if self.remote else self.id


@dataclass(frozen=True)
class Unsearched:
    """A machine that gave no answer, so a match there is unknown."""

    machine: str
    kind: str
    text: str
    last_held: bool = False
    """It listed its running sessions, but not who held the role before."""


@dataclass(frozen=True)
class Search:
    query: str
    chosen: Match | None
    """The one session the message goes to."""
    matches: tuple[Match, ...]
    last_held: tuple[Match, ...] = ()
    """Newest first, one for each project and role; looked for only without a match."""
    unsearched: tuple[Unsearched, ...] = ()
    searched: tuple[str, ...] = ()
    itself: bool = False
    """The sending session fits the address, and was left out."""

    @property
    def machine(self) -> str | None:
        """The saved machine a retry is about, or ``None`` for this one."""

        about = self.chosen or next(iter(self.last_held), None)
        return about.machine if about is not None and about.remote else None


@dataclass(frozen=True)
class Receiver:
    """What is known of the receiver, filled in as far as the address resolved."""

    address: str | None = None
    spawn_id: str | None = None
    chat_id: str | None = None
    machine: str | None = None


@dataclass(frozen=True)
class Delivered:
    delivery: DeliveryKind
    to: str
    """The receiver as the text output names it: ``spawn p1`` or ``@alice``."""
    note: str | None = None
    receiver: Receiver = field(default_factory=Receiver)
    woken: bool = False
    """This message started the finished spawn it was sent to."""
    wait_command: str | None = None
    """How to wait for the answer of a spawn that this message, or one sent at the same time,
    woke."""
    successors: tuple[Successor, ...] = ()
    """The live sessions the work of the spawn this message woke had also moved on to."""
    search: Search | None = None


@dataclass(frozen=True)
class Filed:
    """The message waits in ``receiver.machine``'s inbox as ``message`` (``m412``); no
    session has it.

    Its own variant, so ``inbox`` stays out of ``DeliveryKind``, which the control socket
    and the harness adapters share.
    """

    message: str
    receiver: Receiver = field(default_factory=Receiver)


@dataclass(frozen=True)
class Recovery:
    saved_path: str | None
    command: str
    """The recommended command."""
    wake_command: str | None = None
    alternative: str | None = None
    """The other way to use the text, when the recommended one may not be what the sender
    wants: the addressed session's own when the recommended one goes to its successor,
    ``spawn --continue`` past the cache, or ``--continue`` after ``no_route``."""
    refused: frozenset[str] = frozenset()
    """The commands above that the sender may not run. The text output leaves them out;
    ``--json`` keeps every field, because scripts read them."""
    successors: tuple[Successor, ...] = ()
    """Each live one with its ``command``."""

    @property
    def redirect(self) -> str | None:
        """The command that reaches the one live successor. With several, the choice is the
        sender's, so ``command`` never makes it."""

        live = [entry for entry in self.successors if entry.live]
        return live[0].command if len(live) == 1 else None


@dataclass(frozen=True)
class Retry:
    source: str | None
    resume: str | None = None
    resume_refused: bool = False
    """Whether the sender may not continue ``resume``: it runs with more access than the sender
    may give, or the sender may start nothing."""
    project: str | None = None
    wake: str | None = None
    resend: str | None = None
    """The running session whose socket stayed unreachable (``no_route``)."""
    primary: bool = False
    """Whether ``resume`` continues a primary session (``meridian --continue``)."""
    cache_expired: bool = False
    """``resume``'s prompt cache has cooled since it finished, so ``--from`` comes first."""
    # Of ``resume``, ``wake`` and ``resend``, the machine-wide IDs: they find
    # their project from anywhere on their machine, so their commands carry no ``-C``. Decided
    # where the session lives; the sender's machine has no claims for it.
    claimed: tuple[str, ...] = ()
    successors: tuple[Successor, ...] = ()
    agent: str | None = None
    """The agent a fresh start runs, when it takes over a role."""


@dataclass(frozen=True)
class Failed:
    kind: str
    text: str
    receiver: Receiver = field(default_factory=Receiver)
    recovery: Recovery | None = None
    retry: Retry | None = None
    search: Search | None = None


type MessageResult = Delivered | Filed | Failed


def delivery_kind(value: object) -> DeliveryKind:
    """The delivery a route reported; one it doesn't name is the weakest claim, posted."""

    if value == DeliveryKind.ACKNOWLEDGED:
        return DeliveryKind.ACKNOWLEDGED
    if value == DeliveryKind.QUEUED:
        return DeliveryKind.QUEUED
    return DeliveryKind.POSTED


def error_kind(value: object, *, unknown: str) -> str:
    """A kind a route reported; anything not on the list becomes ``unknown``."""

    return value if isinstance(value, str) and value in ERROR_KINDS else unknown


def result_json(result: MessageResult) -> dict[str, object]:
    """The one object ``--json`` prints for every outcome."""

    receiver = result.receiver
    payload: dict[str, object] = {"ok": not isinstance(result, Failed)}
    for key, value in (
        ("address", receiver.address),
        ("machine", receiver.machine),
        ("spawn_id", receiver.spawn_id),
        ("chat_id", receiver.chat_id),
    ):
        if value is not None:
            payload[key] = value
    search = result.search if not isinstance(result, Filed) else None
    if search is not None:
        if search.chosen is not None:
            payload["match"] = _match_json(search.chosen)
        if search.unsearched:
            payload["not_searched"] = [
                {
                    "machine": item.machine,
                    "kind": item.kind,
                    "text": item.text,
                    "looked_for": "last_held" if item.last_held else "running",
                }
                for item in search.unsearched
            ]
    if isinstance(result, Delivered):
        payload["delivery"] = result.delivery.value
        if result.note is not None:
            payload["note"] = result.note
        if result.woken:
            payload["woken"] = True
        if result.wait_command is not None:
            payload["wait_command"] = result.wait_command
        if result.successors:
            payload["successors"] = _successors_json(result.successors)
    elif isinstance(result, Filed):
        payload["delivery"] = "inbox"
        payload["message"] = result.message
    else:
        error: dict[str, object] = {"kind": result.kind, "text": result.text}
        if search is not None and search.chosen is None:
            if search.matches:
                error["matches"] = [_match_json(match) for match in search.matches]
            if search.last_held:
                error["last_held"] = [_match_json(match) for match in search.last_held]
        if result.recovery is not None:
            error["command"] = result.recovery.command
            if result.recovery.saved_path is not None:
                error["saved_path"] = result.recovery.saved_path
            if result.recovery.wake_command is not None:
                error["wake_command"] = result.recovery.wake_command
            if result.recovery.alternative is not None:
                error["alternative_command"] = result.recovery.alternative
            if result.recovery.successors:
                error["successors"] = _successors_json(result.recovery.successors)
        if result.retry is not None:
            # A build older than `successors` reads only this one, the running session itself.
            moved = next(
                (
                    entry
                    for entry in result.retry.successors
                    if entry.live and entry.relation == "moved"
                ),
                None,
            )
            retry: dict[str, object] = {
                "source": result.retry.source,
                "resume": result.retry.resume,
                "resume_refused": result.retry.resume_refused,
                "project": result.retry.project,
                "wake": result.retry.wake,
                "moved_to": moved.chat_id if moved is not None else None,
                "resend": result.retry.resend,
                "primary": result.retry.primary,
                "cache_expired": result.retry.cache_expired,
                "claimed": [
                    *result.retry.claimed,
                    *([moved.chat_id] if moved is not None and moved.claimed else []),
                ],
                # Tells a sender on another machine that this build starts a finished spawn
                # again with a message. An older build holds the message and sends no such key.
                "wakes_finished": True,
            }
            if result.retry.successors:
                retry["successors"] = [
                    entry.model_dump(exclude={"command"}) for entry in result.retry.successors
                ]
            error["retry"] = retry
        payload["error"] = error
    return payload


def _match_json(match: Match) -> dict[str, object]:
    fields: dict[str, object] = {
        "address": match.address,
        "machine": match.machine,
        "chat_id": match.id if is_chat_id(match.id) else None,
        "spawn_id": match.spawn_id,
        "project_name": match.project_name,
        "project_id": match.project_id,
        "agent": match.agent,
        "work_id": match.work_id,
        "desc": match.desc,
        "state": match.state,
    }
    if match.ended_at is not None:
        return {**fields, "ended_at": match.ended_at}
    fields.update(idle_since=match.idle_since, full_match=match.full)
    return {**fields, "command": match.command} if match.command is not None else fields


def _successors_json(successors: Sequence[Successor]) -> list[dict[str, object]]:
    return [entry.model_dump(exclude={"claimed"}) for entry in successors]


def print_startup_error(text: str, kind: str = "usage") -> None:
    """Print an error raised before the handler ran (a bad option, an unknown machine)."""

    payload = {"ok": False, "error": {"kind": kind, "text": text}}
    print(json.dumps(payload, separators=(",", ":"), sort_keys=True))


def print_result(result: MessageResult, *, json_mode: bool) -> int:
    """Print the result as text or JSON and return the exit status."""

    from meridian.lib.machines.caller import machine_label

    if json_mode:
        print(json.dumps(result_json(result), separators=(",", ":"), sort_keys=True))
    elif isinstance(result, Delivered):
        match result.delivery:
            case DeliveryKind.ACKNOWLEDGED:
                print(f"Message delivered to {result.to}")
            case DeliveryKind.QUEUED:
                print(f"Message queued for {result.to}")
            case DeliveryKind.POSTED:
                print(f"Message posted to {result.to} (no receipt)")
        if result.search is not None:
            _print_search(result.search, sys.stdout)
        if result.note is not None:
            print(result.note)
        elif not result.to.startswith("@"):
            print("Expect no reply unless you asked for one.")
    elif isinstance(result, Filed):
        where = (
            f"{result.receiver.machine}'s" if result.receiver.machine else f"{machine_label()}'s"
        )
        print(f"Message {result.message} filed in {where} inbox")
    else:
        print(f"Error: {result.text}", file=sys.stderr)
        if result.search is not None:
            _print_search(result.search, sys.stderr)
        if result.recovery is not None:
            _print_recovery(result.recovery)
    return 1 if isinstance(result, Failed) else 0


def _print_search(search: Search, out: TextIO) -> None:
    chosen = search.chosen
    if chosen is not None:
        about = [chosen.address, chosen.state]
        if chosen.work_id is not None:
            about.append(f"work: {chosen.work_id}")
        print(
            f"`{search.query}` is {chosen.agent} of {chosen.project_name} on {chosen.machine} "
            f"({', '.join(about)}).",
            file=out,
        )
    elif rows := search.matches or search.last_held:
        table = [["ADDRESS", "ROLE", "PROJECT", "MACHINE", "STATE", "WORK", "ABOUT"]]
        table.extend(
            [
                match.address,
                match.agent,
                match.project_name,
                match.machine,
                match.state,
                match.work_id or "-",
                clip(" ".join((match.desc or "-").split()), _ABOUT_WIDTH),
            ]
            for match in rows
        )
        print(tabular(table, free_text=(5, 6), drop=(3,), header=True, indent="  "), file=out)
    for item in search.unsearched:
        what = "ask who held the role before" if item.last_held else "look"
        print(f"Couldn't {what} on {item.machine} ({item.kind}): {item.text}", file=out)


def _print_recovery(recovery: Recovery) -> None:
    chosen = any(entry.command is not None for entry in recovery.successors)
    # One successor's command is the recommended one below; several each get their own line.
    listed = chosen and recovery.redirect is None
    if recovery.successors:
        _print_successors(recovery, commands=listed)
    offers = [
        (label, command)
        for label, command in (
            (
                "Or start fresh:"
                if listed and recovery.command.startswith("meridian spawn --from ")
                else "Or:",
                recovery.command,
            ),
            ("Or:", recovery.alternative),
            ("Or deliver anyway:", recovery.wake_command),
        )
        if command is not None and command not in recovery.refused
    ]
    if not offers:
        if recovery.saved_path is not None and not listed:
            print(f"The text is saved in {recovery.saved_path}", file=sys.stderr)
        return
    if not listed:
        first = (
            "Use the saved text:"
            if recovery.saved_path is not None
            else "To try again, replace <message> with the text:"
        )
        offers[0] = (first, offers[0][1])
    for label, command in offers:
        print(f"{label}\n  {command}", file=sys.stderr)


def _print_successors(recovery: Recovery, *, commands: bool) -> None:
    live = any(entry.live for entry in recovery.successors)
    heading = "Continued in" if live else "Work later continued in (all ended)"
    if commands and recovery.saved_path is None:
        heading += " (replace <message> with the text)"
    print(f"{heading}:", file=sys.stderr)
    entries = recovery.successors[:_SUCCESSORS_IN_TEXT]
    rows = [
        (entry.chat_id, entry.state, entry.agent or "", _work(entry) or "", f"({entry.relation})")
        for entry in entries
    ]
    widths = [max(map(len, column)) for column in zip(*rows, strict=True)]
    for entry, row in zip(entries, rows, strict=True):
        cells = [cell.ljust(width) for cell, width in zip(row, widths, strict=True) if width]
        print(f"  {'  '.join(cells).rstrip()}", file=sys.stderr)
        if commands and entry.command is not None:
            print(f"    {entry.command}", file=sys.stderr)
    if more := len(recovery.successors) - len(entries):
        # A full list may have been cut where the sessions are.
        at_least = " or" if len(recovery.successors) == MAX_SUCCESSORS else ""
        print(f"  +{more}{at_least} more (see `--json`)", file=sys.stderr)


__all__ = [
    "ERROR_KINDS",
    "MAX_SUCCESSORS",
    "MAX_SUCCESSOR_HOPS",
    "Delivered",
    "Failed",
    "Filed",
    "Match",
    "MessageResult",
    "Receiver",
    "Recovery",
    "Retry",
    "Search",
    "Successor",
    "SuccessorStatus",
    "Unsearched",
    "also_continued",
    "delivery_kind",
    "error_kind",
    "print_result",
    "print_startup_error",
    "read_successors",
    "result_json",
]
