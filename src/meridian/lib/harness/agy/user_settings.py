"""The sandbox, MCP tool allow, and MCP registration Meridian adds to agy's user files."""

from __future__ import annotations

import json

from meridian.lib.harness.agy.state import user_settings_path, watch_root
from meridian.lib.harness.user_settings import ListEntries, ObjectEntry, UserSettings
from meridian.lib.platform import get_home_path
from meridian.lib.utils.json_shapes import json_object

_COMMAND = "meridian"
_ARGS = ["harness-mcp", "agy"]
_MERIDIAN_MCP_ALLOW = "mcp(meridian/meridian)"


def _server_conflict(value: object) -> str | None:
    server = json_object(value)
    if server is not None and server.get("command") == _COMMAND and server.get("args") == _ARGS:
        return None
    return (
        "keeping the existing meridian MCP entry; "
        f'expected command "{_COMMAND}" with args {json.dumps(_ARGS)}'
    )


def agy_user_settings() -> tuple[UserSettings, ...]:
    return (
        UserSettings(
            user_settings_path(),
            (
                ListEntries(
                    ("permissions", "allow"),
                    (f"read_file({watch_root().as_posix()})", _MERIDIAN_MCP_ALLOW),
                ),
            ),
            description="its watcher and Meridian tool grants",
            problem_hint="The message watcher or Meridian tool may need approval.",
        ),
        UserSettings(
            get_home_path() / ".gemini" / "config" / "mcp_config.json",
            (
                ObjectEntry(
                    ("mcpServers", "meridian"),
                    {"command": _COMMAND, "args": _ARGS, "tools": {"meridian": {"eager": True}}},
                    conflict=_server_conflict,
                ),
            ),
            description="its MCP entry",
            problem_hint="agy may not have the Meridian tool.",
        ),
    )
