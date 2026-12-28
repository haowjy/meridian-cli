"""What ``meridian message`` returns, whichever route carried the message.

One result type for the control socket, the people program and (later) a saved machine,
and one printer, so a route can't print or exit on its own and every failure has a kind.
"""

from __future__ import annotations

import json
import sys
from dataclasses import dataclass, field
from typing import Final

from meridian.lib.core.delivery import DeliveryKind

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
    wants: ``spawn --from`` after a ``/clear``, ``spawn --continue`` past the cache, or
    ``--continue`` after ``no_route``."""
    refused: frozenset[str] = frozenset()
    """The commands above that the sender may not run. The text output leaves them out;
    ``--json`` keeps every field, because scripts read them."""


@dataclass(frozen=True)
class Retry:
    source: str | None
    resume: str | None = None
    resume_refused: bool = False
    """Whether the sender may not continue ``resume``: it runs with more access than the sender
    may give, or the sender may start nothing."""
    project: str | None = None
    wake: str | None = None
    moved_to: str | None = None
    """The chat the running session moved to (``/clear``), which a message reaches."""
    resend: str | None = None
    """The running session whose socket stayed unreachable (``no_route``)."""
    primary: bool = False
    """Whether ``resume`` continues a primary session (``meridian --continue``)."""
    cache_expired: bool = False
    """``resume``'s prompt cache has cooled since it finished, so ``--from`` comes first."""
    # Of ``resume``, ``wake``, ``moved_to`` and ``resend``, the machine-wide IDs: they find
    # their project from anywhere on their machine, so their commands carry no ``-C``. Decided
    # where the session lives; the sender's machine has no claims for it.
    claimed: tuple[str, ...] = ()


@dataclass(frozen=True)
class Failed:
    kind: str
    text: str
    receiver: Receiver = field(default_factory=Receiver)
    recovery: Recovery | None = None
    retry: Retry | None = None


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
    if isinstance(result, Delivered):
        payload["delivery"] = result.delivery.value
        if result.note is not None:
            payload["note"] = result.note
        if result.woken:
            payload["woken"] = True
        if result.wait_command is not None:
            payload["wait_command"] = result.wait_command
    elif isinstance(result, Filed):
        payload["delivery"] = "inbox"
        payload["message"] = result.message
    else:
        error: dict[str, object] = {"kind": result.kind, "text": result.text}
        if result.recovery is not None:
            error["command"] = result.recovery.command
            if result.recovery.saved_path is not None:
                error["saved_path"] = result.recovery.saved_path
            if result.recovery.wake_command is not None:
                error["wake_command"] = result.recovery.wake_command
            if result.recovery.alternative is not None:
                error["alternative_command"] = result.recovery.alternative
        if result.retry is not None:
            error["retry"] = {
                "source": result.retry.source,
                "resume": result.retry.resume,
                "resume_refused": result.retry.resume_refused,
                "project": result.retry.project,
                "wake": result.retry.wake,
                "moved_to": result.retry.moved_to,
                "resend": result.retry.resend,
                "primary": result.retry.primary,
                "cache_expired": result.retry.cache_expired,
                "claimed": list(result.retry.claimed),
                # Tells a sender on another machine that this build starts a finished spawn
                # again with a message. An older build holds the message and sends no such key.
                "wakes_finished": True,
            }
        payload["error"] = error
    return payload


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
        if result.note is not None:
            print(result.note)
        elif not result.to.startswith("@"):
            print(
                "It replies only if you asked for an answer; don't wait for one or send it again."
            )
    elif isinstance(result, Filed):
        where = (
            f"{result.receiver.machine}'s" if result.receiver.machine else f"{machine_label()}'s"
        )
        print(f"Message {result.message} filed in {where} inbox")
    else:
        print(f"Error: {result.text}", file=sys.stderr)
        if result.recovery is not None:
            _print_recovery(result.recovery)
    return 1 if isinstance(result, Failed) else 0


def _print_recovery(recovery: Recovery) -> None:
    offers = [
        (label, command)
        for label, command in (
            ("Or:", recovery.command),
            ("Or:", recovery.alternative),
            ("Or deliver anyway:", recovery.wake_command),
        )
        if command is not None and command not in recovery.refused
    ]
    if not offers:
        if recovery.saved_path is not None:
            print(f"The text is saved in {recovery.saved_path}", file=sys.stderr)
        return
    first = (
        "Use the saved text:"
        if recovery.saved_path is not None
        else "To try again, replace <message> with the text:"
    )
    for label, command in ((first, offers[0][1]), *offers[1:]):
        print(f"{label}\n  {command}", file=sys.stderr)


__all__ = [
    "ERROR_KINDS",
    "Delivered",
    "Failed",
    "Filed",
    "MessageResult",
    "Receiver",
    "Recovery",
    "Retry",
    "delivery_kind",
    "error_kind",
    "print_result",
    "print_startup_error",
    "result_json",
]
