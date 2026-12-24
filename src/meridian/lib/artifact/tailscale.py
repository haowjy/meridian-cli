"""The Tailscale routes that publish artifact serves."""

from __future__ import annotations

import json
import subprocess
from typing import IO, cast

from meridian.lib.artifact.store import FUNNEL_PORT, Serve, is_valid_slug

# Callers hold the registry lock, so a hung command would block every other serve's
# teardown. Tailscale also waits indefinitely for someone to approve Serve or Funnel.
_TIMEOUT_SECONDS = 30.0


class ArtifactError(RuntimeError):
    """An artifact operation could not be completed."""


def _output_text(value: str | bytes | None) -> str:
    return (value.decode(errors="replace") if isinstance(value, bytes) else value or "").strip()


def _tailscale(args: list[str], lock: IO[bytes] | None = None) -> str:
    """Run one command and return its stdout.

    A command that changes routes inherits the caller's registry lock. If the caller is
    killed, the lock stays held until the command finishes, so no cleanup can find its
    route absent just before it appears.
    """
    try:
        result = subprocess.run(
            ["tailscale", *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=False,
            timeout=_TIMEOUT_SECONDS,
            pass_fds=(lock.fileno(),) if lock else (),
        )
    except subprocess.TimeoutExpired as exc:
        said = " ".join(filter(None, (_output_text(exc.stderr), _output_text(exc.stdout))))
        raise ArtifactError(
            f"tailscale {args[0]} did not finish within {_TIMEOUT_SECONDS:.0f}s"
            + (f": {said}" if said else "")
        ) from exc
    except OSError as exc:
        raise ArtifactError(f"cannot run tailscale: {exc}") from exc
    if result.returncode != 0:
        raise ArtifactError(result.stderr.strip() or f"tailscale {args[0]} failed")
    return result.stdout


def _object(value: object) -> dict[str, object]:
    """A JSON object; Go prints an unset one as ``null`` or leaves it out."""
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise ArtifactError("tailscale printed a status Meridian can't read")
    return cast("dict[str, object]", value)


def _tailscale_json(args: list[str]) -> dict[str, object]:
    try:
        value: object = json.loads(_tailscale(args))
    except json.JSONDecodeError as exc:
        raise ArtifactError(f"tailscale {args[0]} printed invalid JSON") from exc
    return _object(value)


def dns_name() -> str:
    name = _object(_tailscale_json(["status", "--json"]).get("Self")).get("DNSName")
    if not isinstance(name, str) or not name.rstrip("."):
        raise ArtifactError("tailscale status did not include Self.DNSName")
    return name.rstrip(".")


def _serve_config() -> dict[str, object]:
    return _tailscale_json(["serve", "status", "--json"])


def listening_ports() -> set[int]:
    return {int(port) for port in _object(_serve_config().get("TCP")) if port.isdecimal()}


def _published_at(serve: Serve) -> list[tuple[str, object]]:
    """What Tailscale publishes at the serve's port and path, as (URL, target)."""
    found: list[tuple[str, object]] = []
    for host_port, web in _object(_serve_config().get("Web")).items():
        if host_port.rpartition(":")[2] != str(serve.public_port):
            continue
        for path, value in _object(_object(web).get("Handlers")).items():
            # Tailscale replaces /x when /x/ is added, and the reverse.
            if path.rstrip("/") == f"/{serve.slug}":
                handler = _object(value)
                found.append((f"https://{host_port}{path}", handler.get("Proxy") or handler))
    return found


def _target(serve: Serve) -> str:
    return f"http://127.0.0.1:{serve.local_port}"


def add_route(serve: Serve, lock: IO[bytes]) -> None:
    if not is_valid_slug(serve.slug):
        raise ArtifactError("refusing to register an invalid artifact slug")
    for url, target in _published_at(serve):
        if target != _target(serve):
            raise ArtifactError(
                f"{url} already publishes {target}; choose another name with --slug"
            )
    command = "funnel" if serve.funnel else "serve"
    try:
        _tailscale(
            [
                command,
                "--bg",
                f"--https={serve.public_port}",
                "--set-path",
                f"/{serve.slug}",
                _target(serve),
            ],
            lock,
        )
    except ArtifactError as exc:
        if serve.funnel:
            raise ArtifactError(f"{exc}; public Funnel setup on port {FUNNEL_PORT} failed") from exc
        raise


def remove_route(serve: Serve, lock: IO[bytes]) -> None:
    """Remove only this serve's path; one that is already gone counts as removed.

    ``tailscale ... off`` fails for a missing path, and removes whatever is there, so
    look first. ``serve off`` also withdraws Funnel once the port has no path left.
    """
    if not is_valid_slug(serve.slug):
        raise ArtifactError("refusing to remove an invalid artifact slug")
    if any(target == _target(serve) for _url, target in _published_at(serve)):
        _tailscale(
            ["serve", f"--https={serve.public_port}", f"--set-path=/{serve.slug}", "off"], lock
        )


def route_url(serve: Serve, host: str) -> str:
    return f"https://{host}:{serve.public_port}/{serve.slug}/"


__all__ = [
    "ArtifactError",
    "add_route",
    "dns_name",
    "listening_ports",
    "remove_route",
    "route_url",
]
