"""Bind-time permission facts: the platform rules and the grants they depend on."""

from __future__ import annotations

from functools import cache

from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.lib.core.permission_policy import PlatformCommand, PlatformRule
from meridian.lib.core.tools import (
    PLATFORM_ORIGIN,
    ToolRule,
    legacy_platform_tool_rules,
    unscoped_action,
)


@cache
def shell_commands(
    *, primary: bool, spawner: bool, tool_available: bool = False
) -> tuple[PlatformCommand, ...]:
    """Project the catalog into native shell grants without opening a read group's writes."""

    descriptors = COMMAND_CATALOG.all_descriptors()
    groups = {
        path[:n]
        for descriptor in descriptors
        if (path := descriptor.command_path)
        for n in range(len(path))
    }
    commands: list[PlatformCommand] = []
    help_paths = set(groups)
    for descriptor in descriptors:
        path = descriptor.command_path
        command = " ".join(("meridian", *path))
        granted = descriptor.grant_for(primary=primary, spawner=spawner)
        limited_to = descriptor.spawn_capability_unless
        if not granted and limited_to is None:
            continue
        if descriptor.route == "tool" and tool_available:
            help_paths.add(path)
            continue
        if not granted and limited_to is not None:
            # The CLI checks the parsed option too: a spelling alone never grants a launch.
            command += f" --{limited_to.replace('_', '-')}"
            match = "prefix"
        elif descriptor.tool_excluded_options or (path in groups and limited_to is None):
            match = "exact"
        else:
            match = "prefix"
        commands.append(PlatformCommand(command=command, match=match))

    for path in sorted(help_paths):
        for flag in ("-h", "--help"):
            command = " ".join(("meridian", *path, flag))
            if not any(grant.matches(command) for grant in commands):
                commands.append(PlatformCommand(command=command, match="exact"))
    commands.extend(
        PlatformCommand(command=f"meridian {flag}", match="exact") for flag in ("-v", "--version")
    )
    return tuple(commands)


def _native_subagent_capabilities(
    *,
    tool_rules: tuple[ToolRule, ...],
    profile_tool_rules: tuple[ToolRule, ...],
    spawn: bool,
    native_agent_copy: bool,
) -> tuple[str, ...]:
    """Return the delegation capabilities the platform denies for this launch.

    ``agent`` is denied on every launch unless native agent copies are the project's
    delegation mechanism; no profile rule opts out of it. Spawns also deny ``task`` unless the
    profile has an explicit unscoped ``task: allow`` or ``ask`` (``*: allow`` does not count:
    it says nothing about delegation), or an unscoped rule already denies it. A ``*: deny``
    does not stand in for that rule: a platform deny is a rule of its own, so it holds under
    an allowlist too. ``profile_tool_rules`` are the profile-declared rules: only a profile
    can opt out, never a request-level rule.
    """

    capabilities: list[str] = []
    if not native_agent_copy:
        capabilities.append("agent")
    if (
        spawn
        and unscoped_action(profile_tool_rules, "task") not in {"allow", "ask"}
        and unscoped_action(tool_rules, "task") != "deny"
    ):
        capabilities.append("task")
    return tuple(capabilities)


def launch_permission_rules(
    *,
    tool_rules: tuple[ToolRule, ...],
    profile_tool_rules: tuple[ToolRule, ...],
    platform_tool_rules: tuple[ToolRule, ...],
    spawn: bool,
    primary: bool,
    has_spawn_capability: bool,
    native_agent_copy: bool,
    allow_builtin_agents: bool,
    tool_available: bool = False,
) -> tuple[tuple[ToolRule, ...], tuple[PlatformRule, ...]]:
    """Select platform denies and the catalog's command grants for a launch."""

    capabilities = _native_subagent_capabilities(
        tool_rules=tool_rules,
        profile_tool_rules=profile_tool_rules,
        spawn=spawn,
        native_agent_copy=native_agent_copy,
    )
    candidates = platform_tool_rules or legacy_platform_tool_rules()
    denies = tuple(
        rule.model_copy(update={"action": "deny", "origin": PLATFORM_ORIGIN})
        for rule in candidates
        if rule.capability in capabilities
    )

    rules: list[PlatformRule] = []
    if not allow_builtin_agents:
        rules.append(PlatformRule(kind="builtin-agents"))
    commands = shell_commands(
        primary=primary, spawner=has_spawn_capability, tool_available=tool_available
    )
    rules.append(PlatformRule(kind="meridian-commands", commands=commands))
    return denies, tuple(rules)


__all__ = ["launch_permission_rules", "shell_commands"]
