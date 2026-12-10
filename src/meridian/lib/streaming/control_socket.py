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
import time
from collections.abc import Generator
from contextlib import contextmanager, suppress
from pathlib import Path
from typing import Literal, cast

from meridian.lib.core.delivery import DeliveryRefused, MessageRoute, MessageSender, TransportDead
from meridian.lib.core.types import SpawnId
from meridian.lib.platform import IS_WINDOWS
from meridian.lib.platform.atomic import atomic_replace
from meridian.lib.state.user_paths import get_user_home

logger = logging.getLogger(__name__)

# Legacy root and length-fallback root. Fixed, not TMPDIR: runner and client may have
# different TMPDIRs, and macOS's is long enough to push a socket past sun_path's 104 bytes.
_POSIX_SOCKET_ROOT = Path("/tmp")
# Safely under sun_path (104 bytes on macOS, 108 on Linux) so any runner and sender agree
# on whether <meridian home>/s/<16 hex>.sock fits without probing the filesystem.
_MAX_SOCKET_PATH_BYTES = 96
# Matches both v0.36+ (<16 hex>.sock) and legacy (control-<32 hex>.sock) names during the
# one-minor compatibility window.
_SOCKET_NAME_RE = re.compile(r"(?:[0-9a-f]{16}|control-[0-9a-f]{32})\.sock")
_UNSUPPORTED_SOCKET_ERRNOS = frozenset({errno.EOPNOTSUPP, errno.ENOTSUP, errno.EPERM})
# One request is one line; asyncio's 64 KiB default would cap messages far below what
# the harnesses accept.
MAX_REQUEST_BYTES = 16 * 1024 * 1024
# A client that connects and stays silent must not pin a handler, or hang stop().
_REQUEST_READ_TIMEOUT_SECONDS = 10.0
_STOP_WAIT_SECONDS = 5.0
# bind() creates the file before the kernel publishes the bound socket.
_STALE_SOCKET_AGE_SECONDS = 120


def legacy_socket_directory() -> Path:

    return _POSIX_SOCKET_ROOT / f"meridian-{os.getuid()}"


def _home_socket_directory() -> Path:
    # abspath normalizes relative MERIDIAN_HOME overrides without resolving symlinks
    # (which would inflate macOS /var -> /private/var).
    return Path(os.path.abspath(get_user_home())) / "s"


def _fits_home_socket_directory(home_dir: Path) -> bool:

    return len(os.fsencode(home_dir / ("0" * 16 + ".sock"))) <= _MAX_SOCKET_PATH_BYTES


def socket_directory() -> Path:

    home_dir = _home_socket_directory()
    if _fits_home_socket_directory(home_dir):
        return home_dir
    return legacy_socket_directory()


def _socket_digest(runtime_root: Path, spawn_id: SpawnId | str) -> str:

    identity = os.fsencode(runtime_root.resolve()) + b"\0" + str(spawn_id).encode("utf-8")
    return hashlib.sha256(identity).hexdigest()[:32]


def legacy_control_socket_path(runtime_root: Path, spawn_id: SpawnId | str) -> Path:

    if IS_WINDOWS:
        return runtime_root / "spawns" / str(spawn_id) / "control.sock"
    return legacy_socket_directory() / f"control-{_socket_digest(runtime_root, spawn_id)}.sock"


def control_socket_path(runtime_root: Path, spawn_id: SpawnId | str) -> Path:

    if IS_WINDOWS:
        return runtime_root / "spawns" / str(spawn_id) / "control.sock"

    digest = _socket_digest(runtime_root, spawn_id)
    home_dir = _home_socket_directory()
    if _fits_home_socket_directory(home_dir):
        return home_dir / f"{digest[:16]}.sock"
    return legacy_socket_directory() / f"control-{digest}.sock"


def _is_trusted_legacy_directory(directory: Path) -> bool:
    try:
        directory_stat = directory.lstat()
    except OSError:
        return False
    return stat.S_ISDIR(directory_stat.st_mode) and directory_stat.st_uid == os.getuid()


def candidate_socket_paths(runtime_root: Path, spawn_id: SpawnId | str) -> tuple[Path, ...]:
    """Control socket paths to try: new first, then legacy if its directory is ours."""

    socket_path = control_socket_path(runtime_root, spawn_id)
    legacy_path = legacy_control_socket_path(runtime_root, spawn_id)
    if legacy_path == socket_path or not _is_trusted_legacy_directory(legacy_path.parent):
        return (socket_path,)
    return (socket_path, legacy_path)


def prepare_socket_directory(path: Path) -> None:

    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory_stat = path.lstat()
    if not stat.S_ISDIR(directory_stat.st_mode) or directory_stat.st_uid != os.getuid():
        msg = f"socket directory is not owned by the current user: {path}"
        raise PermissionError(msg)
    path.chmod(0o700)


def create_legacy_socket_link(runtime_root: Path, spawn_id: SpawnId | str) -> None:
    """Point the legacy /tmp path at the new socket for one-minor 0.35 compatibility."""

    if IS_WINDOWS:
        return
    socket_path = control_socket_path(runtime_root, spawn_id)
    legacy_path = legacy_control_socket_path(runtime_root, spawn_id)
    if legacy_path == socket_path:
        return
    try:
        prepare_socket_directory(legacy_path.parent)
        legacy_path.unlink(missing_ok=True)
        legacy_path.symlink_to(socket_path)
    except OSError as exc:
        logger.debug(
            "Skipping legacy control socket link %s -> %s: %s",
            legacy_path,
            socket_path,
            exc,
        )


def remove_legacy_socket_link(runtime_root: Path, spawn_id: SpawnId | str) -> None:
    """Remove the legacy /tmp compatibility symlink if present (best-effort)."""

    if IS_WINDOWS:
        return
    socket_path = control_socket_path(runtime_root, spawn_id)
    legacy_path = legacy_control_socket_path(runtime_root, spawn_id)
    if legacy_path == socket_path:
        return
    with suppress(OSError):
        if legacy_path.is_symlink():
            legacy_path.unlink(missing_ok=True)


@contextmanager
def legacy_socket_link(runtime_root: Path, spawn_id: SpawnId | str) -> Generator[None]:
    """Maintain the legacy /tmp symlink while a runner owns the spawn's control socket."""

    create_legacy_socket_link(runtime_root, spawn_id)
    try:
        yield
    finally:
        remove_legacy_socket_link(runtime_root, spawn_id)


def _sweep_directory(directory: Path, *, skip_name: str | None, cutoff: float, uid: int) -> None:
    with suppress(OSError), os.scandir(directory) as entries:
        for entry in entries:
            if entry.name == skip_name or not _SOCKET_NAME_RE.fullmatch(entry.name):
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


def _sweep_stale_sockets(own_path: Path) -> None:
    """Recover abandoned endpoints without connecting to a live stream server."""

    cutoff = time.time() - _STALE_SOCKET_AGE_SECONDS
    uid = os.getuid()
    _sweep_directory(own_path.parent, skip_name=own_path.name, cutoff=cutoff, uid=uid)
    legacy_dir = legacy_socket_directory()
    if legacy_dir != own_path.parent:
        _sweep_directory(legacy_dir, skip_name=None, cutoff=cutoff, uid=uid)


class ControlSocketServer:
    """Serve one control socket endpoint: each request is one message for the route."""

    def __init__(self, socket_path: Path, route: MessageRoute):
        self._socket_path = socket_path
        self._port_file = socket_path.with_suffix(".port")
        self._route = route
        self._server: asyncio.AbstractServer | None = None
        self._port: int | None = None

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
        # The runner holds this spawn's launch.lock for the endpoint lifetime, so no other
        # live runner binds this path; any file already here is stale and safe to replace.
        self._socket_path.unlink(missing_ok=True)
        try:
            self._server = await asyncio.start_unix_server(
                self._handle_client,
                path=str(self._socket_path),
                limit=MAX_REQUEST_BYTES,
            )
        except OSError as exc:
            if exc.errno in _UNSUPPORTED_SOCKET_ERRNOS:
                msg = (
                    f"cannot bind control socket at {self._socket_path} ({exc.strerror or exc}); "
                    "set MERIDIAN_HOME to a local filesystem that supports Unix domain sockets"
                )
                raise OSError(exc.errno, msg) from exc
            raise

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

        server, self._server = self._server, None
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
        if server is not None:
            with suppress(TimeoutError):
                await asyncio.wait_for(server.wait_closed(), _STOP_WAIT_SECONDS)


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
    "candidate_socket_paths",
    "control_socket_path",
    "create_legacy_socket_link",
    "legacy_control_socket_path",
    "legacy_socket_directory",
    "legacy_socket_link",
    "prepare_socket_directory",
    "remove_legacy_socket_link",
    "socket_directory",
]
