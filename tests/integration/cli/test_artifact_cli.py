"""Artifact service logic and patched CLI workflow."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from dataclasses import asdict, replace
from datetime import UTC, datetime, timedelta
from http.client import HTTPConnection
from math import nan
from pathlib import Path
from tempfile import TemporaryFile
from threading import Thread
from typing import IO, Any

import pytest

from meridian.cli.app_tree import artifact_app
from meridian.cli.artifact_cmd import (
    cmd_artifact_gc,  # noqa: F401 -- imports register commands on artifact_app
)
from meridian.lib.artifact import _serve_dir, service, store, tailscale
from meridian.lib.artifact.store import Serve
from meridian.lib.platform.locking import try_lock_file
from tests.support.process_observation import HANG_GUARD


class FakeTailscale:
    """The Serve config, with the real CLI's failure on removing a missing path."""

    def __init__(self) -> None:
        self.routes: dict[tuple[str, str], str] = {}
        self.offline = False

    def __call__(self, args: list[str], lock: object = None) -> str:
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
        assert lock is not None, "a route change must hold the registry lock"
        port = args[-3 if args[-1] == "off" else -4].removeprefix("--https=")
        if args[-1] == "off":
            if self.routes.pop((port, args[-2].removeprefix("--set-path=")), None) is None:
                raise tailscale.ArtifactError("handler does not exist")
        else:
            self.routes[port, args[-2]] = args[-1]
        return ""

    def publish(self, serve: Serve) -> None:
        target = f"http://127.0.0.1:{serve.local_port}"
        self.routes[str(serve.public_port), f"/{serve.slug}"] = target


@pytest.fixture
def fake_tailscale(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> FakeTailscale:
    fake = FakeTailscale()
    monkeypatch.setattr(tailscale, "_tailscale", fake)
    monkeypatch.setattr(store, "serves_path", lambda: tmp_path / "serves.json")
    return fake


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


@contextmanager
def _running(serve: Serve) -> Iterator[_serve_dir._ArtifactServer]:
    server = _serve_dir._ArtifactServer(0)
    server.serve = serve
    thread = Thread(target=server.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()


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

    with _running(_serve("demo", 1, ttl=None, directory=str(site))) as server:
        port = server.server_port
        status, _location, body = _get(port, "/demo/")
        assert status == 200
        assert body == b"artifact home"
        assert _get(port, "/demo/sub/file.txt") == (200, None, b"nested artifact")
        redirect_status, location, _body = _get(port, "/demo")
        assert redirect_status == 301
        assert location == "/demo/"
        assert _get(port, "/other/")[0] == 404


def _now(offset: int = 0) -> str:
    return (datetime.now(UTC) + timedelta(seconds=offset)).isoformat().replace("+00:00", "Z")


def test_expired_folder_stays_closed_when_the_clock_moves_back(tmp_path: Path) -> None:
    (tmp_path / "secret.txt").write_text("secret", encoding="utf-8")
    current = _serve("demo", 1, created=_now(), directory=str(tmp_path))

    with _running(current) as server:
        assert _get(server.server_port, "/demo/secret.txt")[0] == 200
        server.serve = _serve("demo", 1, directory=str(tmp_path))
        status, _location, body = _get(server.server_port, "/demo/secret.txt")
        assert status == 410
        assert b"secret" not in body
        server.serve = current
        assert _get(server.server_port, "/demo/secret.txt")[0] == 410


def test_lifetime_ends_after_its_elapsed_time_whatever_the_clock_says(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    elapsed = 0.0
    monkeypatch.setattr(_serve_dir, "_elapsed_clock", lambda: elapsed)
    with _running(_serve("demo", 1, created=_now(3600), ttl=60)) as server:
        elapsed = 59.0
        assert not server.is_over()
        elapsed = 60.0
        assert server.is_over()


@pytest.fixture
def run_server(monkeypatch: pytest.MonkeyPatch) -> Callable[..., dict[str, Any]]:
    """Run the server process's ``main`` to its end in this process; returns its answer."""

    def run(
        directory: Path, slug: str, *, funnel: bool = True, port: int | None = None
    ) -> dict[str, Any]:
        answers: list[dict[str, Any]] = []
        request = _serve_dir.ServeRequest(str(directory), slug, port, 60, funnel, None)
        monkeypatch.setattr(_serve_dir._ArtifactServer, "serve_forever", lambda _self: None)
        monkeypatch.setattr(_serve_dir._ArtifactServer, "wait_until_over", lambda _self: None)
        monkeypatch.setattr(_serve_dir, "_answer", answers.append)
        monkeypatch.setattr(sys, "argv", ["_serve_dir", json.dumps(asdict(request))])
        _serve_dir.main()
        (answer,) = answers
        return answer

    return run


@pytest.mark.parametrize("funnel", [False, True])
def test_server_takes_down_only_its_own_serve(
    funnel: bool,
    tmp_path: Path,
    fake_tailscale: FakeTailscale,
    run_server: Callable[..., dict[str, Any]],
) -> None:
    other = _serve("other", 50001, funnel=funnel, ttl=None)
    store.save_serves([other])
    fake_tailscale.publish(other)

    assert run_server(tmp_path, "over", funnel=funnel)["serve"]["slug"] == "over"

    assert [path for _port, path in fake_tailscale.routes] == ["/other"]
    assert [item.slug for item in store.load_serves()] == ["other"]


def test_server_refuses_a_path_someone_else_publishes(
    tmp_path: Path,
    fake_tailscale: FakeTailscale,
    run_server: Callable[..., dict[str, Any]],
) -> None:
    existing = {("10000", "/demo"): "http://127.0.0.1:8080"}
    fake_tailscale.routes = dict(existing)

    answer = run_server(tmp_path, "demo")

    published = "https://host.ts.net:10000/demo already publishes http://127.0.0.1:8080"
    assert published in answer["error"]
    assert fake_tailscale.routes == existing
    assert store.load_serves() == []


@pytest.mark.parametrize("path", ["/", "/demo"])
def test_server_refuses_a_port_an_existing_route_forwards_to(
    path: str,
    tmp_path: Path,
    fake_tailscale: FakeTailscale,
    run_server: Callable[..., dict[str, Any]],
) -> None:
    existing = {("10000", path): "http://127.0.0.1:50123"}
    fake_tailscale.routes = dict(existing)

    assert run_server(tmp_path, "demo", port=50123)["port_in_use"]

    assert fake_tailscale.routes == existing
    assert store.load_serves() == []


def test_used_ports_reads_every_kind_of_route(monkeypatch: pytest.MonkeyPatch) -> None:
    config = {
        "TCP": {"443": {"HTTPS": True}, "8443": {"TCPForward": "127.0.0.1:5432"}},
        "Web": {"host:443": {"Handlers": {"/": {"Proxy": "https+insecure://localhost:3000/app"}}}},
        "Foreground": {
            "id": {"Web": {"host:9": {"Handlers": {"/x": {"Proxy": "http://[::1]:4"}}}}}
        },
    }
    monkeypatch.setattr(tailscale, "_tailscale", lambda *_args: json.dumps(config))
    assert tailscale.used_ports() == {443, 8443, 5432, 3000, 4}


def test_lifetime_passing_during_startup_is_a_failure(
    tmp_path: Path,
    fake_tailscale: FakeTailscale,
    run_server: Callable[..., dict[str, Any]],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    times = iter([0.0])
    monkeypatch.setattr(_serve_dir, "_elapsed_clock", lambda: next(times, 60.0))

    assert "lifetime passed" in run_server(tmp_path, "late")["error"]

    assert fake_tailscale.routes == {}
    assert store.load_serves() == []


def test_failed_start_keeps_its_record_until_its_route_is_known_gone(
    tmp_path: Path,
    fake_tailscale: FakeTailscale,
    run_server: Callable[..., dict[str, Any]],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    add_route = tailscale.add_route

    def add_then_lose_connection(serve: Serve, lock: IO[bytes]) -> None:
        add_route(serve, lock)
        fake_tailscale.offline = True
        raise tailscale.ArtifactError("connection lost")

    def reconnect(_seconds: float) -> None:
        assert [item.slug for item in store.load_serves()] == ["recovery"]
        fake_tailscale.offline = False

    monkeypatch.setattr(tailscale, "add_route", add_then_lose_connection)
    monkeypatch.setattr(_serve_dir.time, "sleep", reconnect)

    assert run_server(tmp_path, "recovery")["error"] == "connection lost"

    assert fake_tailscale.routes == {}
    assert store.load_serves() == []


@pytest.mark.parametrize("status", ["[]", "not json", '{"Web": []}'])
def test_unreadable_status_is_not_a_missing_route(
    status: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(store, "serves_path", lambda: tmp_path / "serves.json")
    monkeypatch.setattr(tailscale, "_tailscale", lambda *_args: status)
    store.save_serves([_serve("report", 50000)])

    assert service.sweep_expired() == ([], ["report"])
    assert [item.slug for item in store.load_serves()] == ["report"]


def test_sweep_does_not_signal_a_process_with_a_nan_birth_time(
    fake_tailscale: FakeTailscale,
) -> None:
    with subprocess.Popen(["sleep", "60"]) as unrelated:
        try:
            record = replace(_serve("old", 50000), pid=unrelated.pid, process_created_at=nan)
            store.save_serves([record])

            assert [item.slug for item in service.sweep_expired()[0]] == ["old"]
            assert unrelated.poll() is None
        finally:
            unrelated.kill()


def test_stop_prefers_a_name_over_a_port(fake_tailscale: FakeTailscale) -> None:
    store.save_serves([_serve("first", 50001), _serve("50001", 50002)])

    assert service.stop_serve("50001")

    assert [item.slug for item in store.load_serves()] == ["first"]


def _use_tailscale_script(directory: Path, monkeypatch: pytest.MonkeyPatch, body: str) -> None:
    script = directory / "bin" / "tailscale"
    script.parent.mkdir()
    script.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
    script.chmod(0o755)
    monkeypatch.setenv("PATH", f"{script.parent}{os.pathsep}{os.environ['PATH']}")
    monkeypatch.setenv("MERIDIAN_HOME", str(directory / "home"))


@pytest.mark.integration
def test_killed_owner_leaves_the_registry_locked_until_its_route_change_ends(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    started, finish = tmp_path / "started", tmp_path / "finish"
    os.mkfifo(started)
    os.mkfifo(finish)
    owner = (
        "from meridian.lib.artifact import store, tailscale\n"
        "with store.serves_lock() as lock:\n"
        "    tailscale._tailscale(['serve', 'off'], lock)\n"
    )
    _use_tailscale_script(tmp_path, monkeypatch, f"echo > {started}; read _ < {finish}")
    with subprocess.Popen([sys.executable, "-c", owner]) as process:
        started.read_text(encoding="utf-8")
        process.kill()
    try:
        with try_lock_file(tmp_path / "home" / "serves.json.lock") as lock:
            assert lock is None
    finally:
        finish.write_text("\n", encoding="utf-8")
    with store.serves_lock():
        pass


@pytest.mark.integration
def test_concurrent_serves_are_all_recorded(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    body = """case "$*" in
  "status --json") echo '{"Self": {"DNSName": "host.ts.net."}}' ;;
  "serve status --json") echo '{}' ;;
esac"""
    (tmp_path / "index.html").write_text("home", encoding="utf-8")
    _use_tailscale_script(tmp_path, monkeypatch, body)
    with ThreadPoolExecutor(2) as pool:
        futures = [
            pool.submit(service.start_serve, tmp_path, ttl_seconds=60, funnel=False, slug="same")
            for _ in range(2)
        ]
        started = [future.result() for future in futures]
        try:
            assert {serve for serve, _url in started} == set(store.load_serves())
            for serve, url in started:
                assert url == f"https://host.ts.net:{serve.local_port}/{serve.slug}/"
                assert _get(serve.local_port, f"/{serve.slug}/")[2] == b"home"
        finally:
            for serve, _url in started:
                assert service.stop_serve(serve.slug)


def test_sweep_clears_what_a_crash_or_reboot_left(fake_tailscale: FakeTailscale) -> None:
    # None of these processes is alive: PID 4242's recorded birth matches nothing.
    routed = _serve("routed", 50000)
    unrouted = _serve("unrouted", 50001)
    crashed_early = _serve("crashed-early", 50002, created=_now(), ttl=3600)
    huge_ttl = _serve("huge-ttl", 50005, ttl=10**14)
    persistent = _serve("persistent", 50003, ttl=None)
    republished = _serve("republished", 50004, funnel=True)
    store.save_serves([huge_ttl, routed, unrouted, crashed_early, persistent, republished])
    for serve in (routed, crashed_early, persistent):
        fake_tailscale.publish(serve)
    fake_tailscale.routes["10000", "/republished"] = "https://localhost:50004/unrelated"

    removed, failed = service.sweep_expired()

    assert {item.slug for item in removed} == {
        "routed",
        "unrouted",
        "crashed-early",
        "republished",
        "huge-ttl",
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
    monkeypatch.setattr(tailscale, "_tailscale", lambda args, _lock=None: calls.append(args) or "")

    assert service.sweep_expired()[0] == []
    assert not service.stop_serve(slug)
    assert calls == []
    assert json.loads(state_path.read_text(encoding="utf-8")) == []


def test_tailscale_boundaries_reject_invalid_slug_without_subprocess(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        tailscale, "_tailscale", lambda *_args: pytest.fail("tailscale must not run")
    )
    with TemporaryFile() as lock:
        with pytest.raises(tailscale.ArtifactError):
            tailscale.add_route(_serve("", 50000), lock)
        with pytest.raises(tailscale.ArtifactError):
            tailscale.remove_route(_serve("/", 50000), lock)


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
