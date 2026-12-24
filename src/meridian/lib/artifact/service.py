from __future__ import annotations

import json
import subprocess
import sys
from dataclasses import asdict
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import IO

import psutil

from meridian.lib.artifact import tailscale
from meridian.lib.artifact._serve_dir import PortInUseError, ServeRequest
from meridian.lib.artifact.store import (
    Serve,
    drop_serve,
    load_serves,
    save_serves,
    serves_lock,
)
from meridian.lib.artifact.tailscale import ArtifactError
from meridian.lib.context.resolved import ResolvedContext
from meridian.lib.platform.detach import detached_popen_kwargs
from meridian.lib.platform.process_scope.base import PROCESS_BIRTH_UNKNOWN_EPOCH
from meridian.lib.platform.process_scope.fallback import terminate_tree_sync
from meridian.lib.platform.python_module import module_argv

DEFAULT_TTL_SECONDS = 2 * 60 * 60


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


def _active_work_id() -> str | None:
    """Work item the serving session is in, from its chat's attachment.

    A primary's work follows the session row, not the launch environment: a
    ``work switch`` after launch moves it, and the row is what ``work current``
    answers with.
    """

    return ResolvedContext.from_environment().work_id or None


def _end_serve(serve: Serve, lock: IO[bytes]) -> None:
    """Remove the route, then the process holding its port, then the record.

    In that order an interruption never leaves a route pointing at a free port,
    nor a route or process nothing records.
    """
    tailscale.remove_route(serve, lock)
    terminate_pid(serve.pid, serve.process_created_at)
    drop_serve(serve)


def _is_over(serve: Serve) -> bool:
    """Expired, or its server died: nothing restarts it, so only a stale route can remain."""
    if serve.ttl_seconds is None:
        return False
    return serve.is_expired() or not pid_alive(serve.pid, serve.process_created_at)


def sweep_expired() -> tuple[list[Serve], list[str]]:
    """End every serve that is over but could not end itself."""
    removed: list[Serve] = []
    failed: list[str] = []
    with serves_lock() as lock:
        serves = load_serves()
        save_serves(serves)
        for serve in filter(_is_over, serves):
            try:
                _end_serve(serve, lock)
            except (ArtifactError, OSError) as exc:
                print(f"could not remove expired /{serve.slug}: {exc}", file=sys.stderr)
                failed.append(serve.slug)
            else:
                removed.append(serve)
    return removed, failed


def start_serve(
    directory: Path,
    *,
    ttl_seconds: int | None,
    funnel: bool,
    slug: str | None = None,
    port: int | None = None,
) -> tuple[Serve, str]:
    """Start the process that owns the serve, and wait for its one answer."""
    sweep_expired()
    request = ServeRequest(
        dir=str(directory),
        slug=slug,
        port=port,
        ttl_seconds=ttl_seconds,
        funnel=funnel,
        work_id=_active_work_id(),
    )
    process = subprocess.Popen(
        module_argv("meridian.lib.artifact._serve_dir", json.dumps(asdict(request))),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        **detached_popen_kwargs(),
    )
    assert process.stdout is not None
    with process.stdout as answers:
        line = answers.readline()
    if not line:
        raise ArtifactError(f"the artifact server exited with status {process.wait()}")
    answer = json.loads(line)
    if "error" in answer:
        raise (PortInUseError if answer["port_in_use"] else ArtifactError)(answer["error"])
    return Serve(**answer["serve"]), answer["url"]


def stop_serve(ref: str) -> bool:
    with serves_lock() as lock:
        serves = load_serves()
        serve = next((item for item in serves if item.slug == ref), None) or next(
            (item for item in serves if str(item.local_port) == ref), None
        )
        if serve is None:
            save_serves(serves)
            return False
        _end_serve(serve, lock)
        return True


__all__ = [
    "DEFAULT_TTL_SECONDS",
    "ArtifactError",
    "PortInUseError",
    "parse_ttl",
    "pid_alive",
    "start_serve",
    "stop_serve",
    "sweep_expired",
    "terminate_pid",
]
