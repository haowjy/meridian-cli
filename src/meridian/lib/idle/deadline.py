"""The one rule for how long a session's prompt cache lasts, running or finished."""

from __future__ import annotations

from collections.abc import Mapping

from meridian.lib.config.harness_models import HARNESS_CACHE_SECONDS
from meridian.lib.harness.idle_types import CacheTtl
from meridian.lib.state.idle_store import IdleState
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.utils.json_shapes import json_object, loads_json_object


def launch_cache_env(launch: LaunchPaths) -> Mapping[str, str]:
    """The cache variables Meridian set at this launch; empty for an older build's launch."""

    try:
        manifest = loads_json_object(launch.projection_manifest.read_bytes())
    except OSError:
        return {}
    saved = json_object(manifest.get("cache_env")) if manifest is not None else None
    return {key: value for key, value in (saved or {}).items() if isinstance(value, str)}


def cache_ttl(configured: int | None, detected: CacheTtl | None) -> CacheTtl | None:
    """A known lifetime, else ``ttl_seconds``, else the adapter's estimate."""

    if detected is not None and detected.known:
        return detected
    if configured is not None:
        return CacheTtl(configured, estimated=True)
    return detected


def recorded_ttl(state: IdleState | None) -> CacheTtl | None:
    """The lifetime the idle sensor resolved at the session's last turn."""

    if state is None or not state.ttl_seconds:
        return None
    return CacheTtl(state.ttl_seconds, state.ttl_estimated)


def cache_deadline(
    harness: str, anchor_s: float, ttl: CacheTtl | None
) -> tuple[float, bool] | None:
    """Epoch seconds when the cache cools after ``anchor_s``, and whether that is a guess.

    Without a *ttl* the harness default applies, always a guess; ``None`` for a harness
    with neither.
    """

    if ttl is not None:
        return anchor_s + ttl.seconds, ttl.estimated
    default = HARNESS_CACHE_SECONDS.get(harness)
    return (anchor_s + default, True) if default is not None else None
