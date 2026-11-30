"""Bind-time permission facts: the platform rules and the grants they depend on."""

from __future__ import annotations

from meridian.lib.core.permission_policy import (
    INBOX_PLATFORM_COMMAND,
    MESSAGE_PLATFORM_COMMAND,
    OUTSIDE_SANDBOX_COMMANDS,
    SPAWN_PLATFORM_COMMAND,
    PlatformCommand,
    PlatformRule,
)
from meridian.lib.core.tools import (
    PLATFORM_ORIGIN,
    ToolRule,
    legacy_platform_tool_rules,
    unscoped_action,
)


def _exact(command: str) -> PlatformCommand:
    return PlatformCommand(command=command, match="exact")


def _prefix(command: str) -> PlatformCommand:
    return PlatformCommand(command=command, match="prefix")


# What a child runs inside itself to answer Meridian's completion confirmation (the inherited
# spawn id targets it). A child without these commands cannot reject a premature completion; it
# closes only when its completion window runs out. They write only the spawn's runtime state,
# which a launch's sandbox can write wherever its harness can make the runtime roots writable;
# Codex lets them out of its sandbox with its ``meridian spawn`` rules file.
_COMPLETION_COMMANDS: tuple[PlatformCommand, ...] = (
    _prefix("meridian spawn done"),
    _prefix("meridian spawn rearm"),
)

# Commands whose registered behavior reads or reports without mutating project/runtime authority.
# Mars model-catalog reads may refresh their local caches while preserving that authority.
# Keep the read-only task-dir surface exact. Work lifecycle mutations have separate grants.
# CLI help used by the injected guidance is listed explicitly.
_READ_ONLY_COMMANDS: tuple[PlatformCommand, ...] = (
    _exact("meridian -h"),
    _exact("meridian --help"),
    _exact("meridian -v"),
    _exact("meridian --version"),
    _exact("meridian spawn -h"),
    _exact("meridian spawn --help"),
    _exact("meridian session -h"),
    _exact("meridian session --help"),
    _exact("meridian work -h"),
    _exact("meridian work --help"),
    _exact("meridian context -h"),
    _exact("meridian context --help"),
    _exact("meridian kg -h"),
    _exact("meridian kg --help"),
    _exact("meridian mars -h"),
    _exact("meridian mars --help"),
    _exact("meridian mars models -h"),
    _exact("meridian mars models --help"),
    _exact("meridian mermaid -h"),
    _exact("meridian mermaid --help"),
    _exact("meridian notify -h"),
    _exact("meridian notify --help"),
    _exact("meridian task-dir -h"),
    _exact("meridian task-dir --help"),
    _exact("meridian work task-dir -h"),
    _exact("meridian work task-dir --help"),
    _prefix("meridian artifact list"),
    _prefix("meridian completion bash"),
    _prefix("meridian completion fish"),
    _prefix("meridian completion zsh"),
    _prefix("meridian config get"),
    _prefix("meridian config show"),
    _prefix("meridian context"),
    _prefix("meridian ext commands"),
    _prefix("meridian ext list"),
    _prefix("meridian ext show"),
    _prefix("meridian hooks check"),
    _prefix("meridian hooks list"),
    _prefix("meridian idle config"),
    _prefix("meridian idle mod-path"),
    _prefix("meridian idle status"),
    _prefix("meridian kg check"),
    _prefix("meridian kg graph"),
    _prefix("meridian mars models list"),
    _prefix("meridian mars models prompting"),
    _prefix("meridian mermaid check"),
    _prefix("meridian qi check"),
    _prefix("meridian qi graph"),
    _prefix("meridian qi list"),
    _prefix("meridian session export"),
    _prefix("meridian session log"),
    _prefix("meridian session search"),
    _prefix("meridian skills"),
    _prefix("meridian spawn children"),
    _prefix("meridian spawn list"),
    _prefix("meridian spawn report search"),
    _prefix("meridian spawn report show"),
    _prefix("meridian spawn show"),
    _prefix("meridian spawn stats"),
    _prefix("meridian spawn status"),
    _prefix("meridian spawn subagents"),
    _prefix("meridian spawn wait"),
    _exact("meridian task-dir"),
    _prefix("meridian telemetry query"),
    _prefix("meridian telemetry status"),
    _prefix("meridian telemetry tail"),
    _exact("meridian work"),
    _prefix("meridian work current"),
    _prefix("meridian work list"),
    _prefix("meridian work root"),
    _prefix("meridian work sessions"),
    _prefix("meridian work show"),
)

# Preparing a delegated brief is part of spawn capability. ``work path`` may create parent
# directories beneath the active work directory, so it is intentionally not a general read grant.
_SPAWN_WORK_PATH_COMMAND = next(
    command for command in OUTSIDE_SANDBOX_COMMANDS if command.command == "meridian work path"
)
_STATE_COMMANDS = tuple(
    command
    for command in OUTSIDE_SANDBOX_COMMANDS
    if command
    not in (
        SPAWN_PLATFORM_COMMAND,
        MESSAGE_PLATFORM_COMMAND,
        INBOX_PLATFORM_COMMAND,
        _SPAWN_WORK_PATH_COMMAND,
    )
)


def _covered(command: PlatformCommand, by: tuple[PlatformCommand, ...]) -> bool:
    return any(
        other.match == "prefix" and command.command.startswith(f"{other.command} ") for other in by
    )


def _user_wide_commands() -> tuple[PlatformCommand, ...]:
    every = (
        *_COMPLETION_COMMANDS,
        *_READ_ONLY_COMMANDS,
        *OUTSIDE_SANDBOX_COMMANDS,
    )
    return tuple(command for command in every if not _covered(command, every))


def _grants(command: PlatformCommand, invoked: str) -> bool:
    return invoked == command.command or (
        command.match == "prefix" and invoked.startswith(f"{command.command} ")
    )


# Commands that touch only the caller's own children, which a session that may not spawn has
# none of; Claude's spawn-watch hook runs them in every interactive session.
_OWN_CHILDREN_COMMANDS: tuple[PlatformCommand, ...] = (
    _prefix("meridian spawn collect"),
    _prefix("meridian spawn ack"),
)


def needs_spawn_capability(invoked: str, *, primary: bool) -> bool:
    """Whether the launch rules grant *invoked* (``meridian spawn cancel``) to this session only
    if it may spawn, so the command refuses it to one that may not."""

    grants: list[tuple[PlatformCommand, ...]] = []
    for may_spawn in (True, False):
        _, rules = launch_permission_rules(
            tool_rules=(),
            profile_tool_rules=(),
            platform_tool_rules=(),
            spawn=not primary,
            primary=primary,
            has_spawn_capability=may_spawn,
            native_agent_copy=False,
            allow_builtin_agents=False,
        )
        grants.append(tuple(command for rule in rules for command in rule.commands))
    with_spawn, without_spawn = grants
    return any(_grants(command, invoked) for command in with_spawn) and not any(
        _grants(command, invoked) for command in (*without_spawn, *_OWN_CHILDREN_COMMANDS)
    )


# What a harness's user settings grant every session of it, Meridian's or not: every command
# any launch may be granted, without those another prefix in the set already covers. A
# session's own profile no longer narrows these where a harness reads them (Claude); the
# CLI's caller check still holds each launch to its own spawn capability.
USER_WIDE_COMMANDS: tuple[PlatformCommand, ...] = _user_wide_commands()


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
) -> tuple[tuple[ToolRule, ...], tuple[PlatformRule, ...]]:
    """Select ordinary platform denies and the remaining mechanism rules for a launch.

    Every launch gets Meridian's completion, read, work lifecycle and notify commands.
    A primary, or a launch whose profile can spawn, also gets ``meridian message`` and
    ``meridian inbox``: every primary is told of waiting messages and offers.
    Only a launch whose profile can spawn gets ``meridian spawn`` and ``meridian work path``.
    A harness's own defaults can close the shell to a headless child even without tool rules,
    so these grants cannot depend on the profile's shell rules. A compile whose shell is
    already open has nothing to add for them.
    """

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
    commands = (*_COMPLETION_COMMANDS, *_READ_ONLY_COMMANDS, *_STATE_COMMANDS)
    if has_spawn_capability:
        commands = (*commands, _SPAWN_WORK_PATH_COMMAND, SPAWN_PLATFORM_COMMAND)
    if primary or has_spawn_capability:
        commands = (*commands, MESSAGE_PLATFORM_COMMAND, INBOX_PLATFORM_COMMAND)
    rules.append(PlatformRule(kind="meridian-commands", commands=commands))
    return denies, tuple(rules)


__all__ = [
    "USER_WIDE_COMMANDS",
    "launch_permission_rules",
    "needs_spawn_capability",
]
