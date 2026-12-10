from __future__ import annotations

import asyncio
import errno
import hashlib
import json
import logging
import os
import re
import socket
import stat
import sys
import time
from collections.abc import Awaitable, Callable
from contextlib import suppress
from pathlib import Path
from typing import Literal, cast

from meridian.lib.core.delivery import DeliveryRefused, MessageRoute, MessageSender, TransportDead
from meridian.lib.core.types import SpawnId
from meridian.lib.platform import IS_WINDOWS
from meridian.lib.platform.atomic import atomic_replace

logger = logging.getLogger(__name__)

# Fixed, not TMPDIR: runner and client may have different TMPDIRs, and macOS's is long
# enough to push a socket past sun_path's 104 bytes.
_POSIX_SOCKET_ROOT = Path("/tmp")
# One request is one line; asyncio's 64 KiB default would cap messages far below what
# the harnesses accept.
MAX_REQUEST_BYTES = 16 * 1024 * 1024
# A client that connects and stays silent must not pin a handler, or hang stop().
_REQUEST_READ_TIMEOUT_SECONDS = 10.0
_STOP_WAIT_SECONDS = 5.0
# Well under the sender's 30 s discovery timeout so a send during a gap waits and lands.
_HEAL_INTERVAL_SECONDS = 2.0
# bind() creates the file before the kernel publishes the bound socket.
_STALE_SOCKET_AGE_SECONDS = 120


def socket_directory() -> Path:

    return _POSIX_SOCKET_ROOT / f"meridian-{os.getuid()}"


def control_socket_path(runtime_root: Path, spawn_id: SpawnId | str) -> Path:

    if IS_WINDOWS:
        return runtime_root / "spawns" / str(spawn_id) / "control.sock"

    identity = os.fsencode(runtime_root.resolve()) + b"\0" + str(spawn_id).encode("utf-8")
    digest = hashlib.sha256(identity).hexdigest()[:32]
    return socket_directory() / f"control-{digest}.sock"


def prepare_socket_directory(path: Path) -> None:

    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory_stat = path.lstat()
    if not stat.S_ISDIR(directory_stat.st_mode) or directory_stat.st_uid != os.getuid():
        msg = f"socket directory is not owned by the current user: {path}"
        raise PermissionError(msg)
    path.chmod(0o700)


def _sweep_stale_sockets(own_path: Path) -> None:
    """Recover abandoned endpoints without connecting to a live stream server."""

    cutoff = time.time() - _STALE_SOCKET_AGE_SECONDS
    uid = os.getuid()
    with os.scandir(own_path.parent) as entries:
        for entry in entries:
            if entry.name == own_path.name or not re.fullmatch(
                r"control-[0-9a-f]{32}\.sock", entry.name
            ):
                continue
            # Other runners may remove entries while we scan; inaccessible entries
            # are not evidence of an abandoned endpoint either.
            with suppress(OSError):
                before = entry.stat(follow_symlinks=False)
                if (
                    not stat.S_ISSOCK(before.st_mode)
                    or before.st_uid != uid
                    or before.st_mtime > cutoff
                ):
                    continue
                # A datagram probe gets EPROTOTYPE for a bound stream socket, even
                # before listen() or with a full backlog. A stream probe can get
                # ECONNREFUSED for a live, backlog-full listener on macOS.
                with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as probe:
                    probe.setblocking(False)
                    if probe.connect_ex(entry.path) != errno.ECONNREFUSED:
                        continue
                # Preserve external replacements; the launch lock serializes runners of one spawn.
                after = os.lstat(entry.path)
                if (before.st_dev, before.st_ino, before.st_ctime_ns) == (
                    after.st_dev,
                    after.st_ino,
                    after.st_ctime_ns,
                ):
                    os.unlink(entry.path)


async def _start_unix_server(
    client_connected_cb: Callable[[asyncio.StreamReader, asyncio.StreamWriter], Awaitable[None]],
    path: Path,
    *,
    limit: int,
) -> asyncio.AbstractServer:
    # Python >=3.13 unlinks the socket path on close() when the inode still matches.
    # Disable that so closing a retired listener after a heal can never unlink a rebound
    # file (even on inode reuse); ControlSocketServer.stop() owns unlinking.
    if sys.version_info >= (3, 13):
        return await asyncio.start_unix_server(
            client_connected_cb,
            path=str(path),
            limit=limit,
            cleanup_socket=False,
        )
    return await asyncio.start_unix_server(
        client_connected_cb,
        path=str(path),
        limit=limit,
    )


class ControlSocketServer:
    """Serve one control socket endpoint: each request is one message for the route."""

    def __init__(self, socket_path: Path, route: MessageRoute):
        self._socket_path = socket_path
        self._port_file = socket_path.with_suffix(".port")
        self._route = route
        self._server: asyncio.AbstractServer | None = None
        self._port: int | None = None
        self._bound_identity: tuple[int, int] | None = None
        self._heal_task: asyncio.Task[None] | None = None
        self._retiring: set[asyncio.Task[None]] = set()
        self._stopping = False

    @property
    def endpoint(self) -> str:

        if IS_WINDOWS:
            port = self._port
            if port is None:
                with suppress(OSError, ValueError):
                    port = int(self._port_file.read_text(encoding="utf-8").strip())
            if isinstance(port, int):
                return f"tcp://127.0.0.1:{port}"
            return f"tcp://127.0.0.1:<pending> (port file: {self._port_file})"
        return f"unix://{self._socket_path}"

    async def start(self) -> None:

        if IS_WINDOWS:
            self._socket_path.parent.mkdir(parents=True, exist_ok=True)
            self._port_file.unlink(missing_ok=True)
            self._server = await asyncio.start_server(
                self._handle_client,
                host="127.0.0.1",
                port=0,
                limit=MAX_REQUEST_BYTES,
            )
            sockets = self._server.sockets or ()
            if not sockets:
                raise RuntimeError("control socket server did not expose a bound port")
            addr = cast("object", sockets[0].getsockname())
            port_value: int | None = None
            if isinstance(addr, tuple):
                addr_tuple = cast("tuple[object, ...]", addr)
                if len(addr_tuple) >= 2 and isinstance(addr_tuple[1], int):
                    port_value = addr_tuple[1]
            if not isinstance(port_value, int):
                raise RuntimeError("control socket server returned invalid bound port")
            self._port = port_value
            with atomic_replace(self._port_file, durable=False) as handle:
                handle.write(f"{port_value}\n")
            return

        prepare_socket_directory(self._socket_path.parent)
        _sweep_stale_sockets(self._socket_path)
        self._stopping = False
        self._server, self._bound_identity = await self._bind_unix()
        self._heal_task = asyncio.create_task(
            self._heal_loop(),
            name=f"meridian-control-socket-heal-{self._socket_path.name}",
        )

    async def _bind_unix(self) -> tuple[asyncio.AbstractServer, tuple[int, int]]:
        # The runner holds this spawn's launch.lock for the endpoint lifetime, so no other
        # live runner binds this path; any file already here is stale or foreign and safe
        # to replace.
        self._socket_path.unlink(missing_ok=True)
        server = await _start_unix_server(
            self._handle_client,
            self._socket_path,
            limit=MAX_REQUEST_BYTES,
        )
        try:
            bound = os.lstat(self._socket_path)
        except BaseException:
            server.close()
            raise
        return server, (bound.st_dev, bound.st_ino)

    def _socket_problem(self) -> str | None:
        if self._bound_identity is None:
            return "unbound"
        try:
            current = os.lstat(self._socket_path)
        except FileNotFoundError:
            return "missing"
        except OSError as exc:
            return f"inaccessible ({exc.strerror or exc})"
        if not stat.S_ISSOCK(current.st_mode):
            return "replaced by non-socket"
        if (current.st_dev, current.st_ino) != self._bound_identity:
            return "replaced"
        return None

    async def _heal_once(self) -> None:
        prepare_socket_directory(self._socket_path.parent)
        new_server, new_identity = await self._bind_unix()
        if self._stopping:
            new_server.close()
            return
        old_server = self._server
        self._server = new_server
        self._bound_identity = new_identity
        if old_server is not None:
            # Close the old listener after the new one is bound so senders see no extra gap.
            # In-flight connections on old_server finish before wait_closed() completes.
            old_server.close()
            task = asyncio.create_task(old_server.wait_closed())
            self._retiring.add(task)
            task.add_done_callback(self._retiring.discard)

    async def _heal_loop(self) -> None:
        last_error: str | None = None
        while not self._stopping:
            await asyncio.sleep(_HEAL_INTERVAL_SECONDS)
            if self._stopping:
                return
            problem = self._socket_problem()
            if problem is None:
                last_error = None
                continue
            try:
                await self._heal_once()
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                err = str(exc)
                if err != last_error:
                    logger.warning(
                        "Failed to restore control socket %s: %s (will retry)",
                        self._socket_path,
                        exc,
                    )
                    last_error = err
                else:
                    logger.debug(
                        "Still unable to restore control socket %s: %s",
                        self._socket_path,
                        exc,
                    )
            else:
                last_error = None
                logger.info("Restored control socket %s (was %s)", self._socket_path, problem)

    async def _handle_client(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:

        response: dict[str, object]
        try:
            raw = await asyncio.wait_for(reader.readline(), _REQUEST_READ_TIMEOUT_SECONDS)
        except TimeoutError:
            response = _refusal("no request received")
        except ValueError:
            response = _refusal(
                f"message is over the {MAX_REQUEST_BYTES // (1024 * 1024)} MiB limit"
            )
        else:
            try:
                if raw:
                    response = await self._handle_request(raw)
                else:
                    response = _refusal("empty request")
            except TransportDead as exc:
                response = {"ok": False, "kind": "not_running", "error": str(exc)}
            except DeliveryRefused as exc:
                response = _refusal(str(exc))
            except Exception as exc:
                response = {"ok": False, "kind": "maybe_delivered", "error": str(exc)}

        encoded = (
            json.dumps(response, separators=(",", ":"), sort_keys=True).encode("utf-8") + b"\n"
        )
        writer.write(encoded)
        with suppress(BrokenPipeError, ConnectionResetError):
            await writer.drain()
        writer.close()
        with suppress(BrokenPipeError, ConnectionResetError):
            await writer.wait_closed()

    async def _handle_request(
        self,
        raw: bytes,
    ) -> dict[str, object]:

        try:
            payload_value: object = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return _refusal("invalid JSON request")

        if not isinstance(payload_value, dict):
            return _refusal("request must be a JSON object")
        payload = cast("dict[str, object]", payload_value)

        message_type = payload.get("type")
        if not isinstance(message_type, str):
            return _refusal("missing request type")

        if message_type != "user_message":
            return _refusal(f"unsupported request type: {message_type}")
        text = payload.get("text")
        if not isinstance(text, str):
            return _refusal("user_message requires text")
        sender = _parse_sender(payload.get("sender"))
        if sender is False:
            return _refusal("user_message sender needs spawn_id and project_root")
        delivery = await self._route.deliver(text, sender)
        response: dict[str, object] = {"ok": True, "delivery": delivery.value}
        if self._route.note is not None:
            response["note"] = self._route.note
        return response

    async def stop(self) -> None:

        self._stopping = True
        heal_task, self._heal_task = self._heal_task, None
        if heal_task is not None:
            heal_task.cancel()
            with suppress(asyncio.CancelledError):
                await heal_task

        server, self._server = self._server, None
        self._bound_identity = None
        if server is not None:
            server.close()
        # Unlink first: a client that keeps its connection open can delay wait_closed.
        if IS_WINDOWS:
            self._port = None
            with suppress(OSError):
                self._port_file.unlink(missing_ok=True)
        else:
            with suppress(OSError):
                self._socket_path.unlink(missing_ok=True)
        pending: list[Awaitable[object]] = []
        if server is not None:
            pending.append(server.wait_closed())
        retiring = tuple(self._retiring)
        self._retiring.clear()
        pending.extend(retiring)
        if pending:
            with suppress(TimeoutError):
                await asyncio.wait_for(
                    asyncio.gather(*pending, return_exceptions=True),
                    _STOP_WAIT_SECONDS,
                )
            for task in retiring:
                if not task.done():
                    task.cancel()


def _refusal(error: str) -> dict[str, object]:
    """A failure of a request the server rejected before delivering anything."""

    return {"ok": False, "kind": "refused", "error": error}


def _parse_sender(value: object) -> MessageSender | None | Literal[False]:
    """The request's sender, ``None`` when absent, ``False`` when malformed."""

    if value is None:
        return None
    if isinstance(value, dict):
        fields = cast("dict[str, object]", value)
        spawn_id, project_root = fields.get("spawn_id"), fields.get("project_root")
        machine_id, reply_id = fields.get("machine_id"), fields.get("reply_id")
        if isinstance(spawn_id, str) and isinstance(project_root, str):
            return MessageSender(
                spawn_id,
                project_root,
                machine_id if isinstance(machine_id, str) else None,
                reply_id if isinstance(reply_id, str) else None,
                fields.get("claimed") is True,
            )
    return False


__all__ = [
    "ControlSocketServer",
    "control_socket_path",
    "prepare_socket_directory",
    "socket_directory",
]
