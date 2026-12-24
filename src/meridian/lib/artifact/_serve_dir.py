"""The detached process behind one artifact serve: its files, and its own end.

Import everything at the top: this process can outlive the installation it started from.
"""

from __future__ import annotations

import io
import json
import sys
import time
from datetime import UTC, datetime
from functools import partial
from http import HTTPStatus
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from typing import Any, BinaryIO

from meridian.lib.artifact.store import Serve, drop_serve, serves_lock_path
from meridian.lib.artifact.tailscale import ArtifactError, remove_route
from meridian.lib.platform.locking import lock_file

# Sleeping does not count time the machine is suspended, so wake up to read the clock.
_CLOCK_CHECK_SECONDS = 5.0
_RETRY_SECONDS = 30.0


class _ArtifactHandler(SimpleHTTPRequestHandler):
    def __init__(self, *args: Any, serve: Serve, **kwargs: Any) -> None:
        self._serve = serve
        super().__init__(*args, directory=serve.dir, **kwargs)

    def send_head(self) -> io.BytesIO | BinaryIO | None:
        if self._serve.is_expired():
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


def _sleep_until(deadline: datetime) -> None:
    while (left := (deadline - datetime.now(UTC)).total_seconds()) > 0:
        time.sleep(min(left, _CLOCK_CHECK_SECONDS))


def _release(serve: Serve) -> None:
    """Remove the route and the record, however long Tailscale takes to agree."""
    while True:
        try:
            with lock_file(serves_lock_path()):
                remove_route(serve)
                drop_serve(serve)
            return
        except (ArtifactError, OSError):
            time.sleep(_RETRY_SECONDS)


def main() -> None:
    serve = Serve(**json.loads(sys.argv[1]))
    server = ThreadingHTTPServer(
        ("127.0.0.1", serve.local_port), partial(_ArtifactHandler, serve=serve)
    )
    if serve.expires_at is None:
        server.serve_forever()
        return
    Thread(target=server.serve_forever, daemon=True).start()
    _sleep_until(serve.expires_at)
    # Keep the port until the route is gone: whatever bound it next would be published.
    _release(serve)


if __name__ == "__main__":
    main()
