import os
from collections.abc import Mapping
from contextlib import suppress

DEPTH_ENV = "_MERIDIAN_DEPTH"
CALLER_MAX_DEPTH_ENV = "_MERIDIAN_CALLER_MAX_DEPTH"
MERIDIAN_SPAWN_ID_ENV = "MERIDIAN_SPAWN_ID"


def parse_meridian_depth(raw: str | None) -> int:
    value = (raw or "0").strip()
    with suppress(ValueError, TypeError):
        return max(0, int(value))
    return 0


def current_meridian_depth(env: Mapping[str, str] | None = None) -> int:
    source = os.environ if env is None else env
    return parse_meridian_depth(source.get(DEPTH_ENV))


def has_valid_meridian_depth(env: Mapping[str, str] | None = None) -> bool:
    source = os.environ if env is None else env
    raw = (source.get(DEPTH_ENV) or "").strip()
    if not raw:
        return True
    try:
        value = int(raw)
    except (TypeError, ValueError):
        return False
    return value >= 0


def depth_from_caller(value: str) -> str:
    """A calling machine's depth as this machine sets it (``env_registry`` caller limit)."""

    if not value.strip() or not has_valid_meridian_depth({DEPTH_ENV: value}):
        raise ValueError("its spawn depth is not a whole number")
    return value.strip()


def caller_max_depth(env: Mapping[str, str] | None = None) -> int | None:
    """The ``max_depth`` the session that launched this one was held to, if any."""

    raw = (os.environ if env is None else env).get(CALLER_MAX_DEPTH_ENV, "").strip()
    with suppress(ValueError):
        return max(0, int(raw))
    return None


def bound_max_depth(configured: int) -> int:
    """The ``max_depth`` in force here: *configured*, or a lower one this session is held to."""

    ceiling = caller_max_depth()
    return configured if ceiling is None else min(configured, ceiling)


def max_depth_from_caller(value: str) -> str:
    """A calling machine's ``max_depth`` as this machine sets it (``env_registry``)."""

    try:
        parsed = int(value.strip())
    except ValueError:
        parsed = -1
    if parsed < 0:
        raise ValueError("its max depth is not a whole number")
    return str(parsed)


def child_meridian_depth(parent_depth: int, *, increment_depth: bool = True) -> int:
    normalized = max(0, parent_depth)
    return normalized + 1 if increment_depth else normalized


def is_nested_meridian_depth(depth: int) -> bool:
    return depth > 0


def is_nested_meridian_process(env: Mapping[str, str] | None = None) -> bool:
    return is_nested_meridian_depth(current_meridian_depth(env))


def is_managed_meridian_session(env: Mapping[str, str] | None = None) -> bool:
    """Return whether the process runs inside a Meridian-managed agent session.

    A managed session is any harness Meridian launched: the primary root agent
    (depth 0) as well as delegated subagents (depth > 0). This is the right
    signal for "an agent, not a human, is invoking the CLI" — distinct from
    ``is_nested_meridian_process`` (depth > 0), which excludes the primary
    because primary launch keeps depth 0. Keyed on the injected
    ``MERIDIAN_SPAWN_ID`` rather than ``MERIDIAN_MANAGED``, which the entrypoint
    ``setdefault``s on every invocation (including a human's raw shell).
    """
    source = os.environ if env is None else env
    return bool((source.get(MERIDIAN_SPAWN_ID_ENV) or "").strip())


def is_root_side_effect_process(env: Mapping[str, str] | None = None) -> bool:
    """Return whether root-only repair/reaper side effects may run.

    Malformed non-empty depth is fail-closed: normal read paths can normalize
    bad values to depth 0, but root-only cleanup must not run unless the depth
    value clearly represents the primary root.
    """
    source = os.environ if env is None else env
    if not has_valid_meridian_depth(source):
        return False
    return not is_nested_meridian_process(source)


def max_depth_reached(current_depth: int, max_depth: int) -> bool:
    if max_depth < 0:
        raise ValueError("max_depth must be >= 0.")
    return current_depth >= max_depth


__all__ = [
    "CALLER_MAX_DEPTH_ENV",
    "DEPTH_ENV",
    "MERIDIAN_SPAWN_ID_ENV",
    "bound_max_depth",
    "caller_max_depth",
    "child_meridian_depth",
    "current_meridian_depth",
    "depth_from_caller",
    "has_valid_meridian_depth",
    "is_managed_meridian_session",
    "is_nested_meridian_depth",
    "is_nested_meridian_process",
    "is_root_side_effect_process",
    "max_depth_from_caller",
    "max_depth_reached",
    "parse_meridian_depth",
]
