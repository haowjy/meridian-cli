"""The Tailscale routes that publish artifact serves."""

from __future__ import annotations

import json
import subprocess
from typing import cast
from urllib.parse import urlsplit

from meridian.lib.artifact.store import FUNNEL_PORT, Serve, is_valid_slug

# Callers hold the registry lock, so a hung command would block every other serve's
# teardown. Tailscale also waits indefinitely for someone to approve Serve or Funnel.
_TIMEOUT_SECONDS = 30.0


class ArtifactError(RuntimeError):
    """An artifact operation could not be completed."""


def _output_text(value: str | bytes | None) -> str:
    return (value.decode(errors="replace") if isinstance(value, bytes) else value or "").strip()


def _tailscale(args: list[str]) -> str:
    """Run one command and return its stdout."""
    try:
        result = subprocess.run(
            ["tailscale", *args],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            check=False,
            timeout=_TIMEOUT_SECONDS,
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


def _as_dict(value: object) -> dict[str, object]:
    return cast("dict[str, object]", value) if isinstance(value, dict) else {}


def _tailscale_json(args: list[str]) -> dict[str, object]:
    try:
        value: object = json.loads(_tailscale(args))
    except json.JSONDecodeError as exc:
        raise ArtifactError(f"tailscale {args[0]} printed invalid JSON") from exc
    return _as_dict(value)


def dns_name() -> str:
    name = _as_dict(_tailscale_json(["status", "--json"]).get("Self")).get("DNSName")
    if not isinstance(name, str) or not name.rstrip("."):
        raise ArtifactError("tailscale status did not include Self.DNSName")
    return name.rstrip(".")


def _serve_config() -> dict[str, object]:
    return _tailscale_json(["serve", "status", "--json"])


def listening_ports() -> set[int]:
    try:
        config = _serve_config()
    except ArtifactError:
        return set()
    return {int(port) for port in _as_dict(config.get("TCP")) if port.isdecimal()}


def _route_exists(serve: Serve) -> bool:
    """Whether the serve's public path still points at its local port."""
    for host_port, web in _as_dict(_serve_config().get("Web")).items():
        if host_port.rpartition(":")[2] != str(serve.public_port):
            continue
        handler = _as_dict(_as_dict(_as_dict(web).get("Handlers")).get(f"/{serve.slug}"))
        proxy = handler.get("Proxy")
        if isinstance(proxy, str) and urlsplit(proxy).port == serve.local_port:
            return True
    return False


def add_route(serve: Serve) -> None:
    if not is_valid_slug(serve.slug):
        raise ArtifactError("refusing to register an invalid artifact slug")
    try:
        _tailscale(
            [
                "funnel" if serve.funnel else "serve",
                "--bg",
                f"--https={serve.public_port}",
                "--set-path",
                f"/{serve.slug}",
                f"http://127.0.0.1:{serve.local_port}",
            ]
        )
    except ArtifactError as exc:
        if serve.funnel:
            raise ArtifactError(f"{exc}; public Funnel setup on port {FUNNEL_PORT} failed") from exc
        raise


def remove_route(serve: Serve) -> None:
    """Remove only this serve's path; one that is already gone counts as removed.

    ``tailscale ... off`` fails for a missing path, and the path may since have been
    published again by someone else, so look before removing. ``serve off`` also
    withdraws Funnel once the port has no path left.
    """
    if not is_valid_slug(serve.slug):
        raise ArtifactError("refusing to remove an invalid artifact slug")
    if _route_exists(serve):
        _tailscale(["serve", f"--https={serve.public_port}", f"--set-path=/{serve.slug}", "off"])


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
