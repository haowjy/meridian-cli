"""Artifact service logic and patched CLI workflow."""

from __future__ import annotations

import json
import os
import struct
import subprocess
import sys
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from dataclasses import asdict
from datetime import UTC, datetime
from http.client import HTTPConnection
from pathlib import Path

import pytest

from meridian.cli.app_tree import artifact_app
from meridian.cli.artifact_cmd import (
    cmd_artifact_gc,  # noqa: F401 -- imports register commands on artifact_app
)
from meridian.lib.artifact import _serve_dir, service, store, tailscale
from meridian.lib.artifact.store import Serve
from tests.support.process_observation import HANG_GUARD, read_ready


class FakeTailscale:
    """The Serve config, with the real CLI's failure on removing a missing path."""

    def __init__(self) -> None:
        self.routes: dict[tuple[str, str], str] = {}
        self.offline = False

    def __call__(self, args: list[str]) -> str:
        if self.offline:
            raise tailscale.ArtifactError("tailscale offline")
        if args == ["status", "--json"]:
            return json.dumps({"Self": {"DNSName": "host.ts.net."}})
        if args == ["serve", "status", "--json"]:
            web: dict[str, dict[str, dict[str, object]]] = {}
            for (port, path), target in self.routes.items():
                handlers = web.setdefault(f"host.ts.net:{port}", {"Handlers": {}})["Handlers"]
                handlers[path] = {"Proxy": target}
            return json.dumps({"TCP": {port: {} for port, _path in self.routes}, "Web": web})
        port = args[-3 if args[-1] == "off" else -4].removeprefix("--https=")
        if args[-1] == "off":
            if self.routes.pop((port, args[-2].removeprefix("--set-path=")), None) is None:
                raise tailscale.ArtifactError("handler does not exist")
        else:
            self.routes[port, args[-2]] = args[-1]
        return ""


@pytest.fixture
def fake_tailscale(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> FakeTailscale:
    fake = FakeTailscale()
    monkeypatch.setattr(tailscale, "_tailscale", fake)
    monkeypatch.setattr(store, "serves_path", lambda: tmp_path / "serves.json")
    return fake


class _FakeProcess:
    pid = 4242

    def poll(self) -> None:
        return None


def _serve(
    slug: str,
    port: int,
    *,
    created: str = "2026-01-01T00:00:00Z",
    ttl: int | None = 60,
    funnel: bool = False,
    directory: str = "/tmp",
) -> Serve:
    return Serve(slug, port, directory, None, created, ttl, funnel, 4242, 1000.0)


# The real parser and request handler; the OS chooses the port at bind, rather than
# claiming a port released by a probe socket. Tailscale stays unreachable.
_SERVER = """
import os, struct
from meridian.lib.artifact import _serve_dir, tailscale

class ObservableServer(_serve_dir.ThreadingHTTPServer):
    def __init__(self, address, handler):
        super().__init__((address[0], 0), handler)
        os.write(1, struct.pack("!H", self.server_port))

def offline(args):
    raise tailscale.ArtifactError("tailscale offline")

tailscale._tailscale = offline
_serve_dir.ThreadingHTTPServer = ObservableServer
_serve_dir.main()
"""


@contextmanager
def _running_server(serve: Serve, home: Path) -> Iterator[int]:
    proc = subprocess.Popen(
        [sys.executable, "-c", _SERVER, json.dumps(asdict(serve))],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env={**os.environ, "MERIDIAN_HOME": str(home)},
    )
    try:
        assert proc.stdout is not None
        (port,) = struct.unpack("!H", read_ready(proc.stdout.fileno(), 2))
        yield port
    finally:
        try:
            proc.terminate()
            proc.wait(timeout=HANG_GUARD)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            if proc.stdout is not None:
                proc.stdout.close()


def _get(port: int, path: str) -> tuple[int, str | None, bytes]:
    connection = HTTPConnection("127.0.0.1", port, timeout=HANG_GUARD)
    try:
        connection.request("GET", path)
        response = connection.getresponse()
        return response.status, response.getheader("Location"), response.read()
    finally:
        connection.close()


@pytest.mark.integration
def test_prefix_static_server_serves_tailscale_forwarded_paths(tmp_path: Path) -> None:
    site = tmp_path / "site"
    (site / "sub").mkdir(parents=True)
    (site / "index.html").write_text("artifact home", encoding="utf-8")
    (site / "sub" / "file.txt").write_text("nested artifact", encoding="utf-8")

    with _running_server(_serve("demo", 12345, ttl=None, directory=str(site)), tmp_path) as port:
        status, _location, body = _get(port, "/demo/")
        assert status == 200
        assert body == b"artifact home"
        assert _get(port, "/demo/sub/file.txt") == (200, None, b"nested artifact")
        redirect_status, location, _body = _get(port, "/demo")
        assert redirect_status == 301
        assert location == "/demo/"
        assert _get(port, "/other/")[0] == 404


@pytest.mark.integration
def test_expired_server_keeps_its_port_but_not_its_files_until_the_route_is_gone(
    tmp_path: Path,
) -> None:
    (tmp_path / "secret.txt").write_text("secret", encoding="utf-8")

    with _running_server(_serve("demo", 12345, directory=str(tmp_path)), tmp_path) as port:
        status, _location, body = _get(port, "/demo/secret.txt")

    assert status == 410
    assert b"secret" not in body


@pytest.mark.parametrize("funnel", [False, True])
def test_server_ends_itself_at_the_deadline(
    funnel: bool,
    tmp_path: Path,
    fake_tailscale: FakeTailscale,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    over = _serve("over", 50000, funnel=funnel)
    other = _serve("other", 50001, funnel=funnel, ttl=None)
    store.save_serves([over, other])
    for serve in (over, other):
        tailscale.add_route(serve)

    class IdleServer:
        def __init__(self, *_args: object) -> None: ...

        def serve_forever(self) -> None: ...

    monkeypatch.setattr(_serve_dir, "ThreadingHTTPServer", IdleServer)
    monkeypatch.setattr(sys, "argv", ["_serve_dir", json.dumps(asdict(over))])
    _serve_dir.main()

    assert [path for _port, path in fake_tailscale.routes] == ["/other"]
    assert [item.slug for item in store.load_serves()] == ["other"]


def test_sweep_clears_what_a_crash_or_reboot_left(fake_tailscale: FakeTailscale) -> None:
    now = datetime.now(UTC).isoformat().replace("+00:00", "Z")
    # None of these processes is alive: PID 4242's recorded birth matches nothing.
    routed = _serve("routed", 50000)
    unrouted = _serve("unrouted", 50001)
    crashed_early = _serve("crashed-early", 50002, created=now, ttl=3600)
    persistent = _serve("persistent", 50003, ttl=None)
    republished = _serve("republished", 50004, funnel=True)
    store.save_serves([routed, unrouted, crashed_early, persistent, republished])
    for serve in (routed, crashed_early, persistent):
        tailscale.add_route(serve)
    fake_tailscale.routes["10000", "/republished"] = "http://127.0.0.1:8080"

    removed, failed = service.sweep_expired()

    assert {item.slug for item in removed} == {
        "routed",
        "unrouted",
        "crashed-early",
        "republished",
    }
    assert failed == []
    assert [item.slug for item in store.load_serves()] == ["persistent"]
    assert [path for _port, path in fake_tailscale.routes] == ["/persistent", "/republished"]


@pytest.mark.parametrize("slug", ["", "..", "x\nroot"])
def test_invalid_persisted_slugs_are_dropped_without_tailscale_calls(
    slug: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    state_path = tmp_path / "serves.json"
    state_path.write_text(
        json.dumps(
            [
                {
                    "slug": slug,
                    "local_port": 50000,
                    "dir": "/tmp",
                    "work_id": None,
                    "created": "2020-01-01T00:00:00Z",
                    "ttl_seconds": 1,
                    "funnel": False,
                    "pid": 123,
                }
            ]
        ),
        encoding="utf-8",
    )
    calls: list[list[str]] = []
    monkeypatch.setattr(store, "serves_path", lambda: state_path)
    monkeypatch.setattr(tailscale, "_tailscale", lambda args: calls.append(args) or "")

    assert service.sweep_expired()[0] == []
    assert not service.stop_serve(slug)
    assert calls == []
    assert json.loads(state_path.read_text(encoding="utf-8")) == []


def test_tailscale_boundaries_reject_invalid_slug_without_subprocess(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        tailscale, "_tailscale", lambda _args: pytest.fail("tailscale must not run")
    )
    with pytest.raises(tailscale.ArtifactError):
        tailscale.add_route(_serve("", 50000))
    with pytest.raises(tailscale.ArtifactError):
        tailscale.remove_route(_serve("/", 50000))


def test_stop_failure_preserves_entry_and_pid(
    fake_tailscale: FakeTailscale,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    store.save_serves([_serve("report", 50000)])
    fake_tailscale.offline = True
    monkeypatch.setattr(
        service, "terminate_pid", lambda *_args: pytest.fail("pid must remain alive")
    )

    with pytest.raises(SystemExit) as exit_info:
        artifact_app(["stop", "report"])

    assert exit_info.value.code == 1
    assert [item.slug for item in store.load_serves()] == ["report"]
    assert "tailscale offline" in capsys.readouterr().err


def test_failed_registration_that_cannot_be_undone_stays_recorded(
    tmp_path: Path, fake_tailscale: FakeTailscale, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(service, "pick_port", lambda _occupied: 50000)
    monkeypatch.setattr(service, "launch_http_server", lambda _serve: _FakeProcess())
    monkeypatch.setattr(service, "wait_for_http_server", lambda *_args: True)
    monkeypatch.setattr(service, "process_created_epoch", lambda _pid: 1000.0)

    def go_offline(serve: Serve) -> None:
        fake_tailscale.offline = True
        raise tailscale.ArtifactError("connection lost")

    monkeypatch.setattr(tailscale, "add_route", go_offline)
    monkeypatch.setattr(
        service, "terminate_pid", lambda *_args: pytest.fail("server must keep its port")
    )

    with pytest.raises(service.ArtifactError, match="connection lost"):
        service.start_serve(tmp_path, ttl_seconds=60, funnel=False, slug="recovery")

    assert [item.slug for item in store.load_serves()] == ["recovery"]


def test_routed_cli_list_format_json_emits_json(tmp_path: Path) -> None:
    home = tmp_path / "home"
    home.mkdir()
    state_path = home / "serves.json"
    state_path.write_text(
        json.dumps(
            [
                {
                    "slug": "report",
                    "local_port": 50000,
                    "dir": "/tmp",
                    "work_id": None,
                    "created": "2026-01-01T00:00:00Z",
                    "ttl_seconds": 60,
                    "funnel": False,
                    "pid": 123,
                }
            ]
        ),
        encoding="utf-8",
    )
    env = os.environ.copy()
    env["MERIDIAN_HOME"] = str(home)

    result = subprocess.run(
        [sys.executable, "-m", "meridian", "artifact", "list", "--format", "json"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)[0]["slug"] == "report"


def test_concurrent_serves_are_serialized_without_lost_entries(
    tmp_path: Path, fake_tailscale: FakeTailscale, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(service, "pick_port", lambda occupied: min({50000, 50001} - set(occupied)))

    class FakeProcess:
        def __init__(self, pid: int) -> None:
            self.pid = pid

    monkeypatch.setattr(service, "launch_http_server", lambda serve: FakeProcess(serve.local_port))
    monkeypatch.setattr(service, "wait_for_http_server", lambda _proc, _port: True)
    monkeypatch.setattr(service, "process_created_epoch", float)
    monkeypatch.setattr(service, "pid_alive", lambda *_args: True)

    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [
            pool.submit(
                service.start_serve,
                tmp_path,
                ttl_seconds=60,
                funnel=False,
                slug=slug,
            )
            for slug in ("one", "two")
        ]
        for future in futures:
            future.result()

    serves = store.load_serves()
    assert {item.slug for item in serves} == {"one", "two"}
    assert {item.local_port for item in serves} == {50000, 50001}
    assert set(fake_tailscale.routes) == {
        (str(item.local_port), f"/{item.slug}") for item in serves
    }
