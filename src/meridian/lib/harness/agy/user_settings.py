"""The sandbox, MCP tool allow, MCP registration and tool hook Meridian adds to agy's user files."""

from __future__ import annotations

import json
import shlex

from meridian.lib.harness.agy.state import user_settings_path, watch_root
from meridian.lib.harness.projections.tool_extension_policy import (
    HOOK_FAILED_MESSAGE,
    HOOK_TIMEOUT_SECONDS,
    evaluator_argv,
)
from meridian.lib.harness.user_settings import ListEntries, ObjectEntry, UserSettings
from meridian.lib.platform import get_home_path
from meridian.lib.utils.json_shapes import json_object

_COMMAND = "meridian"
_ARGS = ["harness-mcp", "agy"]
_MERIDIAN_MCP_ALLOW = "mcp(meridian/meridian)"

# agy takes no hook for one launch (``--settings`` refuses the key), so the hook sits in the
# person's hooks file and does nothing unless its agy was launched with this variable. The entry
# names no path and must stay the same in every build: an entry that differs is left alone.
TOOL_HOOK_ENV = "_MERIDIAN_AGY_TOOL_HOOK"
# agy runs all hooks one after another in the order of their names, whatever file they are in, and
# each gets the command as the one before left it. The control character sorts before any name a
# person would type.
_TOOL_HOOK_LABEL = "meridian-tool-rules"
_TOOL_HOOK_NAME = f"\x01{_TOOL_HOOK_LABEL}"
# Keeps an interactive session out of agy's shared server (1.6.0 on), whose hooks get the server's
# environment instead of the launch's. Older versions ignore it, unlike ``--no-server``.
STANDALONE_ENV = "AGY_CLI_EMBEDDED"
_TOOL_HOOK_ENTRY = {
    "PreToolUse": [
        {
            "matcher": "run_command",
            "hooks": [
                {
                    "type": "command",
                    "command": f'[ -z "${TOOL_HOOK_ENV}" ] || eval "${TOOL_HOOK_ENV}"',
                    "timeout": HOOK_TIMEOUT_SECONDS,
                }
            ],
        }
    ]
}


def tool_hook_command() -> str:
    """What the hook runs in a launch with shell rules.

    agy lets the call run when a hook fails, whatever its exit code; only a JSON denial blocks.
    """

    denial = json.dumps({"decision": "deny", "reason": HOOK_FAILED_MESSAGE})
    return f"{shlex.join((*evaluator_argv(), '--agy'))} || echo {shlex.quote(denial)}"


def _tool_hook_conflict(value: object) -> str | None:
    # When agy saves the file it adds a null for every other event, and ``enabled: false`` to a hook
    # the person turned off in ``/hooks``.
    entry = json_object(value)
    if (
        entry is not None
        and entry.get("PreToolUse") == _TOOL_HOOK_ENTRY["PreToolUse"]
        and entry.get("enabled") is not False
    ):
        return None
    return f"keeping the existing {_TOOL_HOOK_LABEL} hook, which is turned off or was changed"


def agy_tool_hook_settings() -> UserSettings:
    """The hook entry, for launches that have shell rules to enforce."""

    return UserSettings(
        get_home_path() / ".gemini" / "config" / "hooks.json",
        (ObjectEntry((_TOOL_HOOK_NAME,), _TOOL_HOOK_ENTRY, conflict=_tool_hook_conflict),),
        description="its tool-rule hook",
        problem_hint=(
            "agy still applies the agent's shell rules itself, but a hook that rewrites commands "
            "can get a denied one past them."
        ),
        strict_json=True,
    )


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
            strict_json=True,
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
