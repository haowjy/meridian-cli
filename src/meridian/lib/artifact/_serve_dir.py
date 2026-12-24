"""The detached process behind one artifact serve, from claiming its port to its end.

``main`` takes a ``ServeRequest`` as JSON and prints one JSON answer on stdout: the serve
and its URL, or why there is none.

Import everything at the top: this process can outlive the installation it started from.
"""

from __future__ import annotations

import errno
import io
import json
import math
import os
import random
import re
import sys
import time
from collections.abc import Collection
from contextlib import suppress
from dataclasses import asdict, dataclass
from datetime import UTC, datetime
from http import HTTPStatus
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from typing import Any, BinaryIO, cast

import psutil

from meridian.lib.artifact import tailscale
from meridian.lib.artifact.store import (
    Serve,
    drop_serve,
    is_valid_slug,
    load_serves,
    save_serves,
    serves_lock,
)
from meridian.lib.artifact.tailscale import ArtifactError

PORT_MIN = 49152
PORT_MAX = 65535
_PORT_ATTEMPTS = 20
_CLOCK_CHECK_SECONDS = 5.0
_RETRY_SECONDS = 30.0


class PortInUseError(ArtifactError):
    """An explicitly requested port is unavailable."""


@dataclass(frozen=True)
class ServeRequest:
    dir: str
    slug: str | None
    port: int | None
    ttl_seconds: int | None
    funnel: bool
    work_id: str | None


def _elapsed_clock() -> float:
    """Seconds that setting the clock can't change, counting suspended time where possible."""
    # macOS has no CLOCK_BOOTTIME, but its CLOCK_MONOTONIC runs through sleep.
    clock = getattr(time, "CLOCK_BOOTTIME", getattr(time, "CLOCK_MONOTONIC", None))
    return time.monotonic() if clock is None else time.clock_gettime(clock)


class _ArtifactServer(ThreadingHTTPServer):
    # Set before the first request is accepted; naming a serve can take its port number.
    serve: Serve

    def __init__(self, port: int) -> None:
        super().__init__(("127.0.0.1", port), _ArtifactHandler)
        self._over = False
        self._started = _elapsed_clock()

    def end(self) -> None:
        self._over = True

    def is_over(self) -> bool:
        """Whether the lifetime has passed, by either clock. Never goes back to False."""
        if self.serve.is_expired() or self._seconds_left() <= 0:
            self._over = True
        return self._over

    def wait_until_over(self) -> None:
        # Sleeping does not count time the machine is suspended, so wake up to check.
        while not self.is_over():
            time.sleep(max(0.0, min(self._seconds_left(), _CLOCK_CHECK_SECONDS)))

    def _seconds_left(self) -> float:
        if self.serve.ttl_seconds is None:
            return math.inf
        return self.serve.ttl_seconds - (_elapsed_clock() - self._started)


class _ArtifactHandler(SimpleHTTPRequestHandler):
    def __init__(self, request: Any, client_address: Any, server: _ArtifactServer) -> None:
        self._serve = server.serve
        super().__init__(request, client_address, server, directory=server.serve.dir)

    def send_head(self) -> io.BytesIO | BinaryIO | None:
        if cast("_ArtifactServer", self.server).is_over():
            self.send_error(HTTPStatus.GONE, "This link has expired")
            return None
        return super().send_head()

    def translate_path(self, path: str) -> str:
        prefix = f"/{self._serve.slug}"
        if path == prefix:
            path = "/"
        elif path.startswith(f"{prefix}/"):
            path = path[len(prefix) :]
        return super().translate_path(path)


def _claim_port(requested: int | None, occupied: Collection[int]) -> _ArtifactServer:
    """Bind the port and keep it: a free port someone only looked up can be taken before use."""
    if requested is not None and requested in occupied:
        raise PortInUseError(
            f"port {requested} is already in use by another serve or a Tailscale route"
        )
    for _ in range(_PORT_ATTEMPTS):
        port = requested if requested is not None else random.randint(PORT_MIN, PORT_MAX)
        if port in occupied:
            continue
        try:
            return _ArtifactServer(port)
        except OSError as exc:
            if exc.errno != errno.EADDRINUSE:
                raise
            if requested is not None:
                raise PortInUseError(f"port {requested} is already in use") from exc
    raise ArtifactError(f"could not find a free port after {_PORT_ATTEMPTS} attempts")


def _derive_slug(source: str, occupied: Collection[str], local_port: int) -> str:
    base = re.sub(r"-+", "-", re.sub(r"[^a-z0-9-]", "-", source.lower())).strip("-")
    base = base[:64].rstrip("-")
    if not is_valid_slug(base):
        raise ArtifactError("slug must contain at least one letter or number")
    candidate = base
    suffix = str(local_port)
    attempt = 1
    while candidate in occupied:
        current_suffix = suffix if attempt == 1 else f"{suffix}-{attempt}"
        candidate = f"{base[: 63 - len(current_suffix)].rstrip('-')}-{current_suffix}"
        attempt += 1
    return candidate


def _claim(request: ServeRequest) -> _ArtifactServer:
    """Take a port and a name, and record them. The caller holds ``serves_lock()``."""
    serves = load_serves()
    server = _claim_port(
        request.port, {serve.local_port for serve in serves} | tailscale.used_ports()
    )
    port = server.server_port
    source = request.slug if request.slug is not None else os.path.basename(request.dir)
    server.serve = Serve(
        slug=_derive_slug(source, {serve.slug for serve in serves}, port),
        local_port=port,
        dir=request.dir,
        work_id=request.work_id,
        created=datetime.now(UTC).isoformat().replace("+00:00", "Z"),
        ttl_seconds=request.ttl_seconds,
        funnel=request.funnel,
        pid=os.getpid(),
        process_created_at=psutil.Process().create_time(),
    )
    # Before recording: a serve that never had a route must not remove one.
    tailscale.require_unpublished(server.serve)
    save_serves([*serves, server.serve])
    return server


def _release(serve: Serve) -> bool:
    try:
        with serves_lock() as lock:
            tailscale.remove_route(serve, lock)
            drop_serve(serve)
    except (ArtifactError, OSError):
        return False
    return True


def _answer(answer: dict[str, object]) -> None:
    """Tell the launcher how it went, then let go of the pipe it is reading."""
    print(json.dumps(answer), flush=True)
    devnull = os.open(os.devnull, os.O_WRONLY)
    os.dup2(devnull, sys.stdout.fileno())
    os.close(devnull)


def _failure(exc: Exception) -> dict[str, object]:
    return {"error": str(exc), "port_in_use": isinstance(exc, PortInUseError)}


def main() -> None:
    request = ServeRequest(**json.loads(sys.argv[1]))
    server: _ArtifactServer | None = None
    failure: Exception | None = None
    try:
        # One lock from claim to route: nothing else sees or sweeps a half-made serve.
        with serves_lock() as lock:
            host = tailscale.dns_name()
            server = _claim(request)
            Thread(target=server.serve_forever, daemon=True).start()
            tailscale.add_route(server.serve, lock)
        if server.is_over():
            raise ArtifactError(
                "the lifetime passed before Tailscale finished publishing; use a longer --ttl"
            )
        # Fails if the launcher is gone; a serve nobody was told about should not stay up.
        _answer({"serve": asdict(server.serve), "url": tailscale.route_url(server.serve, host)})
    except (ArtifactError, OSError) as exc:
        if server is None:
            _answer(_failure(exc))
            return
        server.end()
        failure = exc

    server.wait_until_over()
    # Keep the port until the route is gone: whatever bound it next would be published.
    released = _release(server.serve)
    if failure is not None:
        with suppress(OSError):
            _answer(_failure(failure))
    while not released:
        time.sleep(_RETRY_SECONDS)
        released = _release(server.serve)


if __name__ == "__main__":
    main()
