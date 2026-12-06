"""Bind-time permission facts: the platform rules and the grants they depend on."""

from __future__ import annotations

from functools import cache

from meridian.cli.startup.catalog import COMMAND_CATALOG, CommandDescriptor
from meridian.lib.core.permission_policy import PlatformCommand, PlatformRule, ReportLine
from meridian.lib.core.tools import (
    PLATFORM_ORIGIN,
    ToolRule,
    legacy_platform_tool_rules,
    unscoped_action,
)


def _flag(parameter: str) -> str:
    return f"--{parameter.rstrip('_').replace('_', '-')}"


def _tool_form(descriptor: CommandDescriptor) -> str:
    """The command the tool admits, with the options it requires."""
    return " ".join(
        ("meridian", *descriptor.command_path, *map(_flag, descriptor.tool_required_options))
    )


@cache
def shell_commands(
    *,
    primary: bool,
    spawner: bool,
    split_shell_and_tool_routes: bool = False,
    include_help: bool = True,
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
        command = _tool_form(descriptor)
        if not descriptor.grant_for(primary=primary, spawner=spawner):
            continue
        if descriptor.route == "tool" and split_shell_and_tool_routes:
            help_paths.add(path)
            continue
        match = (
            "exact"
            if descriptor.tool_excluded_options or (path in groups and descriptor.route != "tool")
            else "prefix"
        )
        commands.append(PlatformCommand(command=command, match=match))

    if not include_help:
        return tuple(commands)

    for path in sorted(help_paths):
        for flag in ("-h", "--help"):
            command = " ".join(("meridian", *path, flag))
            if not any(grant.matches(command) for grant in commands):
                commands.append(PlatformCommand(command=command, match="exact"))
    commands.extend(
        PlatformCommand(command=f"meridian {flag}", match="exact") for flag in ("-v", "--version")
    )
    return tuple(commands)


def meridian_tool_report(*, note: str) -> ReportLine:
    commands = [
        _tool_form(descriptor)
        + (
            " (without " + ", ".join(map(_flag, descriptor.tool_excluded_options)) + ")"
            if descriptor.tool_excluded_options
            else ""
        )
        for descriptor in COMMAND_CATALOG.all_descriptors()
        if descriptor.tool_allowed
    ]
    admitted = ", ".join(("help and version", *commands))
    return ReportLine(f"platform: Meridian MCP admission ({admitted})", "platform", note)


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
    shell_routes: bool,
    split_shell_and_tool_routes: bool,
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
    if shell_routes:
        commands = shell_commands(
            primary=primary,
            spawner=has_spawn_capability,
            split_shell_and_tool_routes=split_shell_and_tool_routes,
        )
        rules.append(PlatformRule(kind="meridian-commands", commands=commands))
    return denies, tuple(rules)


__all__ = ["launch_permission_rules", "meridian_tool_report", "shell_commands"]
