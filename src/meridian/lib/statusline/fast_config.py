"""Read the statusline's user-only config without loading the CLI or config models."""

from __future__ import annotations

import os
import tomllib
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import cast

from meridian.lib.platform import expand_home_path
from meridian.lib.state.user_paths import get_user_home

DEFAULT_SEGMENTS: tuple[str, ...] = ("model", "context", "quota", "cache", "meridian_id", "branch")
SEGMENT_SPECS: tuple[tuple[str, str, str], ...] = (
    ("model", "Model", "The model answering this session."),
    ("context", "Context", "Percentage used and total context window size."),
    ("quota", "Quota", "Usage in the five-hour and weekly quota windows."),
    ("cache", "Prompt cache", "Time left before the warm prompt cache expires."),
    ("meridian_id", "Meridian ID", "Chat or spawn ID for a session tracked by Meridian."),
    ("cost", "Cost", "Total session cost in USD, when reported."),
    ("cwd", "Directory", "Name of the current working directory."),
    ("branch", "Git branch", "Current branch, aligned right when it is last."),
)
VALID_SEGMENTS = frozenset(segment for segment, _, _ in SEGMENT_SPECS)


@dataclass(frozen=True)
class FastStatuslineConfig:
    segments: tuple[str, ...] = DEFAULT_SEGMENTS


def statusline_user_home(*, env: Mapping[str, str] | None = None) -> Path:
    source = os.environ if env is None else env
    override = source.get("MERIDIAN_USER_HOME", "").strip()
    if override and not source.get("MERIDIAN_HOME", "").strip():
        return expand_home_path(override, env=env)
    return get_user_home(env=env)


def validate_segments(segments: Sequence[str]) -> tuple[str, ...]:
    for segment in segments:
        if segment not in VALID_SEGMENTS:
            raise ValueError(f"Unknown statusline segment: {segment!r}.")
    return tuple(segments)


def load_fast_statusline_config(user_home: Path | None = None) -> FastStatuslineConfig:
    try:
        path = (user_home or statusline_user_home()) / "config.toml"
        with path.open("rb") as handle:
            section: object = tomllib.load(handle).get("statusline")
    except (OSError, ValueError, RuntimeError):
        return FastStatuslineConfig()
    if not isinstance(section, dict):
        return FastStatuslineConfig()
    raw: object = cast("dict[str, object]", section).get("segments")
    if not isinstance(raw, list):
        return FastStatuslineConfig()
    items = cast("list[object]", raw)
    if not all(isinstance(item, str) for item in items):
        return FastStatuslineConfig()
    valid = tuple(item for item in items if isinstance(item, str) and item in VALID_SEGMENTS)
    return FastStatuslineConfig(valid) if valid or not items else FastStatuslineConfig()
