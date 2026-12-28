"""Post messages to the peer socket a live Claude primary publishes."""

from __future__ import annotations

import asyncio
import errno
import json
import socket
from pathlib import Path

from meridian.lib.core.delivery import (
    DeliveryKind,
    DeliveryRefused,
    MessageRoute,
    MessageSender,
    TransportDead,
)
from meridian.lib.harness.bundle import PrimaryRouteContext
from meridian.lib.harness.claude_boundary import (
    claude_boundary_journal_path,
    latest_messaging_socket,
)

_SOCKET_TIMEOUT_SECONDS = 3.0
# Claude's ``crossSessionInbound`` setting can park a peer message until its human accepts
# it, or refuse it, and Claude tells the sender neither.
_ROUTE_NOTE = (
    "Claude may hold or refuse messages from other sessions; if you need an answer and none "
    "comes, tell your user rather than resending."
)


def _post(socket_path: Path, text: str) -> None:
    # Claude bound this path itself. One the platform can't address fails connect() below
    # with a message naming it, so it gets no length check here.
    if not socket_path.is_absolute():
        raise DeliveryRefused(f"Claude published a relative peer socket path, {socket_path}")
    wire_message = (
        json.dumps(
            {"type": "user", "message": {"role": "user", "content": text}},
            separators=(",", ":"),
        ).encode("utf-8")
        + b"\n"
    )
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(_SOCKET_TIMEOUT_SECONDS)
        try:
            client.connect(str(socket_path))
        except TimeoutError as exc:
            raise DeliveryRefused("Claude's peer socket timed out accepting a connection") from exc
        except OSError as exc:
            if exc.errno in {errno.ENOENT, errno.ECONNREFUSED}:
                raise TransportDead("Claude's peer socket is gone") from exc
            raise DeliveryRefused(
                f"Could not reach Claude's peer socket at {socket_path}: {exc.strerror or exc}"
            ) from exc
        client.sendall(wire_message)

        try:
            client.shutdown(socket.SHUT_WR)
            while client.recv(4096):
                pass
        except OSError:
            pass


def claude_primary_message_route(context: PrimaryRouteContext) -> MessageRoute | None:
    """The route to Claude process ``context.pid``, or ``None`` until it has published a
    peer socket.

    Each send looks the peer socket up again: the journal is the authority for which socket
    is current.
    """

    pid = context.pid
    journal = claude_boundary_journal_path(context.launch)
    if latest_messaging_socket(journal, pid=pid) is None:
        return None

    async def deliver(text: str, _: MessageSender | None) -> DeliveryKind:
        socket_path = latest_messaging_socket(journal, pid=pid)
        if socket_path is None:
            raise TransportDead("Claude's peer socket is gone")
        await asyncio.to_thread(_post, socket_path, text)
        return DeliveryKind.POSTED

    return MessageRoute(deliver, _ROUTE_NOTE)
