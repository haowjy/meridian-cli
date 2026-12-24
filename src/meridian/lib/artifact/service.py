from __future__ import annotations

import json
import random
import re
import socket
import subprocess
import sys
import time
from collections.abc import Callable, Collection
from contextlib import suppress
from dataclasses import asdict, replace
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import psutil

from meridian.lib.artifact import tailscale
from meridian.lib.artifact.store import (
    Serve,
    drop_serve,
    is_valid_slug,
    load_serves,
    save_serves,
    serves_lock_path,
)
from meridian.lib.artifact.tailscale import ArtifactError
from meridian.lib.context.resolved import ResolvedContext
from meridian.lib.platform.detach import detached_popen_kwargs
from meridian.lib.platform.locking import lock_file
from meridian.lib.platform.process_scope.base import PROCESS_BIRTH_UNKNOWN_EPOCH
from meridian.lib.platform.process_scope.fallback import terminate_tree_sync
from meridian.lib.platform.python_module import module_argv

DEFAULT_TTL_SECONDS = 2 * 60 * 60
PORT_MIN = 49152
PORT_MAX = 65535


class PortInUseError(ArtifactError):
    """An explicitly requested port is unavailable."""


def parse_ttl(value: str) -> int:
    units = {"s": 1, "m": 60, "h": 3600, "d": 86400}
    if len(value) < 2 or value[-1].lower() not in units:
        raise ValueError("TTL must be a positive duration such as 30m, 2h, 90s, or 1d")
    try:
        amount = int(value[:-1])
    except ValueError as exc:
        raise ValueError("TTL must be a positive duration such as 30m, 2h, 90s, or 1d") from exc
    if amount <= 0:
        raise ValueError("TTL must be greater than zero")
    seconds = amount * units[value[-1].lower()]
    try:
        _ = datetime.now(UTC) + timedelta(seconds=seconds)
    except OverflowError as exc:
        raise ValueError("TTL is too long; use --persistent for no expiry") from exc
    return seconds


def local_port_available(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        try:
            probe.bind(("127.0.0.1", port))
        except OSError:
            return False
    return True


def pick_port(
    occupied: Collection[int],
    bind_probe: Callable[[int], bool] = local_port_available,
    *,
    attempts: int = 20,
    choose: Callable[[int, int], int] = random.randint,
) -> int:
    for _ in range(attempts):
        port = choose(PORT_MIN, PORT_MAX)
        if port not in occupied and bind_probe(port):
            return port
    raise ArtifactError(f"could not find a free port after {attempts} attempts")


def launch_http_server(serve: Serve) -> subprocess.Popen[Any]:
    if not is_valid_slug(serve.slug):
        raise ArtifactError("refusing to launch a server with an invalid artifact slug")
    return subprocess.Popen(
        module_argv("meridian.lib.artifact._serve_dir", json.dumps(asdict(serve))),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        **detached_popen_kwargs(),
    )


def process_created_epoch(pid: int) -> float:
    return psutil.Process(pid).create_time()


def terminate_pid(pid: int, process_created_at: float | None = None) -> None:
    terminate_tree_sync(
        pid,
        created_at_epoch=process_created_at or PROCESS_BIRTH_UNKNOWN_EPOCH,
        grace_secs=2.0,
        reason="artifact_stop",
    )


def pid_alive(pid: int, process_created_at: float | None = None) -> bool:
    try:
        process = psutil.Process(pid)
        return process_created_at is None or abs(process.create_time() - process_created_at) <= 1.0
    except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
        return False


def derive_slug(
    directory: Path,
    override: str | None,
    occupied: Collection[str],
    local_port: int,
) -> str:
    source = override if override is not None else directory.name
    base = re.sub(r"-+", "-", re.sub(r"[^a-z0-9-]", "-", source.lower())).strip("-")
    base = base[:64].rstrip("-")
    if not is_valid_slug(base) or source in {".", "..", "/"}:
        raise ArtifactError("slug must contain at least one letter or number")
    candidate = base
    suffix = str(local_port)
    attempt = 1
    while candidate in occupied:
        current_suffix = suffix if attempt == 1 else f"{suffix}-{attempt}"
        candidate = f"{base[: 63 - len(current_suffix)].rstrip('-')}-{current_suffix}"
        attempt += 1
    if not is_valid_slug(candidate):
        raise ArtifactError("could not derive a safe artifact slug")
    return candidate


def _active_work_id() -> str | None:
    """Work item the serving session is in, from its chat's attachment.

    A primary's work follows the session row, not the launch environment: a
    ``work switch`` after launch moves it, and the row is what ``work current``
    answers with.
    """

    return ResolvedContext.from_environment().work_id or None


def wait_for_http_server(proc: subprocess.Popen[Any], port: int, *, timeout: float = 2.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return False
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.1):
                return True
        except OSError:
            time.sleep(0.05)
    return False


def _end_serve_locked(serve: Serve) -> None:
    """Remove the route, then the process holding its port, then the record.

    In that order an interruption never leaves a route pointing at a free port,
    nor a route or process nothing records.
    """
    tailscale.remove_route(serve)
    terminate_pid(serve.pid, serve.process_created_at)
    drop_serve(serve)


def _is_over(serve: Serve) -> bool:
    """Expired, or its server died: nothing restarts it, so only a stale route can remain."""
    if serve.ttl_seconds is None:
        return False
    return serve.is_expired() or not pid_alive(serve.pid, serve.process_created_at)


def _sweep_expired_locked() -> tuple[list[Serve], list[str]]:
    serves = load_serves()
    save_serves(serves)
    removed: list[Serve] = []
    failed: list[str] = []
    for serve in filter(_is_over, serves):
        try:
            _end_serve_locked(serve)
        except (ArtifactError, OSError) as exc:
            print(f"could not remove expired /{serve.slug}: {exc}", file=sys.stderr)
            failed.append(serve.slug)
        else:
            removed.append(serve)
    return removed, failed


def sweep_expired() -> tuple[list[Serve], list[str]]:
    """End every serve that is over but could not end itself."""
    with lock_file(serves_lock_path()):
        return _sweep_expired_locked()


def start_serve(
    directory: Path,
    *,
    ttl_seconds: int | None,
    funnel: bool,
    slug: str | None = None,
    port: int | None = None,
) -> tuple[Serve, str]:
    with lock_file(serves_lock_path()):
        dns_name = tailscale.dns_name()
        _sweep_expired_locked()
        serves = load_serves()
        occupied_ports = {serve.local_port for serve in serves} | tailscale.listening_ports()
        if port is not None and (port in occupied_ports or not local_port_available(port)):
            raise PortInUseError(f"port {port} is already in use")
        work_id = _active_work_id()
        serve: Serve | None = None
        attempts = 1 if port is not None else 3
        for _ in range(attempts):
            local_port = port if port is not None else pick_port(occupied_ports)
            occupied_ports.add(local_port)
            planned = Serve(
                slug=derive_slug(directory, slug, {item.slug for item in serves}, local_port),
                local_port=local_port,
                dir=str(directory),
                work_id=work_id,
                created=datetime.now(UTC).isoformat().replace("+00:00", "Z"),
                ttl_seconds=ttl_seconds,
                funnel=funnel,
                pid=0,
            )
            proc = launch_http_server(planned)
            try:
                process_created_at = process_created_epoch(proc.pid)
            except (psutil.NoSuchProcess, psutil.AccessDenied, OSError):
                terminate_pid(proc.pid)
                continue
            if wait_for_http_server(proc, local_port):
                serve = replace(planned, pid=proc.pid, process_created_at=process_created_at)
                break
            terminate_pid(proc.pid, process_created_at)
        if serve is None:
            raise ArtifactError(
                f"static HTTP server did not become ready after {attempts} attempt(s)"
            )

        # Recorded before the route exists, so a crash in between leaves no route
        # that a sweep can't find.
        save_serves([*serves, serve])
        try:
            tailscale.add_route(serve)
        except ArtifactError:
            with suppress(ArtifactError):
                _end_serve_locked(serve)
            raise
        return serve, tailscale.route_url(serve, dns_name)


def stop_serve(ref: str) -> bool:
    with lock_file(serves_lock_path()):
        serves = load_serves()
        serve = next(
            (item for item in serves if item.slug == ref or str(item.local_port) == ref),
            None,
        )
        if serve is None:
            save_serves(serves)
            return False
        _end_serve_locked(serve)
        return True


__all__ = [
    "DEFAULT_TTL_SECONDS",
    "ArtifactError",
    "PortInUseError",
    "derive_slug",
    "launch_http_server",
    "local_port_available",
    "parse_ttl",
    "pick_port",
    "pid_alive",
    "start_serve",
    "stop_serve",
    "sweep_expired",
    "terminate_pid",
]
