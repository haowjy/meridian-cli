"""Queued HTTP responses shared by the V1 and V2 request contracts."""

from __future__ import annotations

from collections.abc import Iterator, Mapping

from meridian.lib.harness.connections.opencode_http import OpenCodeV1Connection

type Response = tuple[int, object | None, str]


class QueuedOpenCodeConnection(OpenCodeV1Connection):
    def __init__(
        self,
        responses: list[Response | Exception] | None = None,
        *,
        get_responses: list[Response | Exception] | None = None,
    ) -> None:
        super().__init__()
        self.requests: list[tuple[str, str, dict[str, object]]] = []
        self._responses = {"POST": iter(responses or []), "GET": iter(get_responses or [])}

    def _respond(self, method: str, path: str, data: dict[str, object]) -> Response:
        self.requests.append((method, path, data))
        queue: Iterator[Response | Exception] = self._responses[method]
        response = next(queue, None)
        if response is None:
            raise AssertionError(f"Unexpected {method} {path}")
        if isinstance(response, Exception):
            raise response
        return response

    async def _post_json(
        self,
        path: str,
        payload: Mapping[str, object],
        *,
        skip_body_on_statuses: frozenset[int] | None = None,
        tolerate_incomplete_body: bool = False,
    ) -> Response:
        return self._respond("POST", path, dict(payload))

    async def _get_json(self, path: str, *, timeout: float | None = None) -> Response:
        return self._respond("GET", path, {})


class FakeOpenCodeProcess:
    """Minimal process fake whose non-zero exit is observable before event EOF."""

    def __init__(self) -> None:
        self.pid = 9001
        self.returncode: int | None = None

    def exit(self, return_code: int) -> None:
        self.returncode = return_code

    def terminate(self) -> None:
        self.returncode = 0

    def kill(self) -> None:
        self.returncode = -9

    async def wait(self) -> int:
        if self.returncode is None:
            self.returncode = 0
        return self.returncode
