"""The sandbox grant and MCP registration Meridian adds to agy's user files."""

from __future__ import annotations

import json
from pathlib import Path

from meridian.lib.harness.agy.state import user_settings_path, watch_root
from meridian.lib.platform import get_home_path
from meridian.lib.platform.atomic import atomic_write_text
from meridian.lib.utils.json_shapes import json_list, json_object


class SettingsRefused(Exception):
    """The file holds something Meridian won't rewrite."""


def _read(path: Path, *, allow_empty: bool = False) -> dict[str, object]:
    try:
        text = path.read_text(encoding="utf-8")
        if allow_empty and not text:
            return {}
        doc: object = json.loads(text)
    except FileNotFoundError:
        return {}
    except ValueError as exc:
        raise SettingsRefused(f"{path} is not valid UTF-8 JSON: {exc}") from exc
    settings = json_object(doc)
    if settings is None:
        raise SettingsRefused(f"{path} is not a JSON object")
    return settings


def _write(path: Path, settings: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    # agy takes no lock that Meridian can share. A concurrent agy write can replace
    # this write or be lost; the next registration or launch adds a missing entry again.
    atomic_write_text(path, json.dumps(settings, indent=2, ensure_ascii=False) + "\n")


def _ensure_watcher_grant() -> None:
    path = user_settings_path().resolve()
    settings = _read(path)
    permissions = json_object(settings.setdefault("permissions", {}))
    if permissions is None:
        raise SettingsRefused(f"{path}: permissions is not an object")
    allow = json_list(permissions.setdefault("allow", []))
    if allow is None:
        raise SettingsRefused(f"{path}: permissions.allow is not a list")
    grant = f"read_file({watch_root().as_posix()})"
    if grant not in allow:
        allow.append(grant)
        _write(path, settings)


def _ensure_mcp_server() -> None:
    path = (get_home_path() / ".gemini" / "config" / "mcp_config.json").resolve()
    # agy creates a zero-byte MCP config at startup when none exists.
    settings = _read(path, allow_empty=True)
    servers = json_object(settings.setdefault("mcpServers", {}))
    if servers is None:
        raise SettingsRefused(f"{path}: mcpServers is not an object")
    if "meridian" not in servers:
        servers["meridian"] = {
            "command": "meridian",
            "args": ["harness-mcp", "agy"],
            "tools": {"meridian": {"eager": True}},
        }
        _write(path, settings)


def ensure_user_config() -> tuple[str, ...]:
    """Add missing entries independently and return warnings for refused files.

    agy reads these files at startup. ``meridian agy`` writes them before launch;
    the plugin's registration hook also writes them for hand-started sessions,
    which pick up the entries on restart. Resolve links before replacing files.
    """

    warnings: list[str] = []
    for ensure, effect in (
        (_ensure_watcher_grant, "The message watcher may not be able to read Meridian's state."),
        (_ensure_mcp_server, "agy may not have the Meridian tool."),
    ):
        try:
            ensure()
        except (SettingsRefused, OSError) as exc:
            warnings.append(f"{exc}. {effect}")
    return tuple(warnings)


__all__ = ["ensure_user_config"]
