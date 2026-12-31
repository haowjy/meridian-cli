"""Compile Meridian's permission policy to Claude's native launch controls.

Claude checks deny rules, then ask rules, then allow rules, whatever their specificity: its
order is Meridian's, so rules are emitted as written and a call's strictest match wins. One
exception is made: a plain ``Bash`` deny or ask would also block Meridian's completion
grants, so where the permission mode can stand in for it (``approval: default`` and
``confirm``) the rule becomes a gate, and the gated tool keeps no allow but the grants.
Every report line is read back from the emitted channels, so a rule that order shadows, or
that the compile left out, says so.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
from fnmatch import fnmatchcase
from typing import Literal

from meridian.lib.core.permission_policy import (
    Allow,
    EnforcementReport,
    PermissionPolicy,
    PlatformCommand,
    PlatformRule,
    PlatformRuleKind,
    ReportLine,
    ReportStatus,
    command_in_scope,
    complete_report,
    platform_element,
    rule_element,
    unscoped_action,
)
from meridian.lib.core.tools import (
    PLATFORM_ORIGIN,
    ToolAction,
    ToolRule,
    callable_tools,
    split_native,
    strictest,
)
from meridian.lib.harness.claude_mcp import MERIDIAN_MCP_TOOL
from meridian.lib.harness.projections.compaction import compaction_report
from meridian.lib.harness.projections.native_config import unsupported_native_config_report
from meridian.lib.harness.projections.network_claude import (
    CLAUDE_NETWORK_ALLOW_DOMAINS,
    ClaudeNetworkSettings,
    claude_network_line,
    project_claude_network,
)
from meridian.lib.harness.projections.tool_extension_policy import (
    ExtensionPolicy,
    native_rules_hook_policy,
)
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.permissions import shell_commands
from meridian.lib.launch.text_utils import dedupe_nonempty, split_csv_entries

type PermissionMode = Literal["acceptEdits", "auto", "manual", "dontAsk"]

_BUILTIN_AGENT_PATTERNS: tuple[str, ...] = (
    "Explore",
    "Plan",
    "General-purpose",
    "general-purpose",
)
# Claude runs a read-only class of these without asking in every permission mode.
_READ_ONLY_CLASS_CAPABILITIES = frozenset(("bash", "read", "glob", "grep", "list"))
_ALLOWED_TOOL_FLAGS = frozenset(("--allowedTools", "--allowed-tools"))
_DISALLOWED_TOOL_FLAGS = frozenset(("--disallowedTools", "--disallowed-tools"))
_BYPASS_FLAG = "--dangerously-skip-permissions"
_ALLOW_BYPASS_FLAG = "--allow-dangerously-skip-permissions"
_MODE_FLAG = "--permission-mode"
_SETTINGS_FLAG = "--settings"
# First Claude that applies an MCP rule with a parameter from ``--settings``; an older one
# ignores it without a word.
_MCP_PARAMETER_MIN_VERSION = (2, 1, 352)
_PASSTHROUGH_ALLOW_ELEMENT = "source: passthrough --allowedTools"


@dataclass(frozen=True)
class ClaudeSandboxSettings:
    """The Claude ``sandbox`` settings Meridian owns for one launch."""

    enabled: bool
    deny_write: tuple[str, ...] = ()
    auto_allow_bash: bool = False
    network: ClaudeNetworkSettings | None = None


@dataclass(frozen=True)
class ClaudeSettings:
    """The subset of Claude ``--settings`` Meridian owns for one launch."""

    allow: tuple[str, ...] = ()
    deny: tuple[str, ...] = ()
    ask: tuple[str, ...] = ()
    additional_directories: tuple[str, ...] = ()
    sandbox: ClaudeSandboxSettings | None = None
    # The scoped Bash rules again, for a PreToolUse hook: Claude checks its own after every
    # hook, so against what another hook made of the command.
    tool_hook: ExtensionPolicy | None = None

    @property
    def empty(self) -> bool:
        return not (
            self.allow
            or self.deny
            or self.ask
            or self.additional_directories
            or self.sandbox is not None
            or self.tool_hook is not None
        )


@dataclass(frozen=True)
class ClaudePermissions:
    """Complete native permission projection consumed by ``project_claude.py``."""

    skip_permission_prompts: bool = False
    permission_mode: PermissionMode | None = None
    permission_prompts: Literal["none"] | None = None
    restrict_tools: bool = False
    available_tools: tuple[str, ...] = ()
    disallowed_tools: tuple[str, ...] = ()
    settings: ClaudeSettings = ClaudeSettings()
    passthrough_args: tuple[str, ...] = ()


@dataclass(frozen=True)
class _Passthrough:
    """Passthrough args to forward, and the permission inputs the compile consumed."""

    args: tuple[str, ...]
    allowed: tuple[str, ...]
    disallowed: tuple[str, ...]

    def has(self, flag: str) -> bool:
        return any(token == flag or token.startswith(f"{flag}=") for token in self.args)

    def value(self, flag: str) -> str | None:
        """The last value given to ``flag``; Claude takes the last occurrence."""

        found: str | None = None
        for index, token in enumerate(self.args):
            if token == flag and index + 1 < len(self.args):
                found = self.args[index + 1]
            elif token.startswith(f"{flag}="):
                found = token.partition("=")[2]
        return found

    @property
    def overrides_mode(self) -> bool:
        return self.has(_BYPASS_FLAG) or self.value(_MODE_FLAG) is not None


@dataclass(frozen=True)
class _Gate:
    """A capability the permission mode restricts because no broad rule can."""

    capability: str | None
    base: str
    action: ToolAction  # the plain rule the mode stands in for


@dataclass(frozen=True)
class _Channels:
    allow: tuple[str, ...]
    deny: tuple[str, ...]
    ask: tuple[str, ...]
    disallowed: tuple[str, ...]
    gates: tuple[_Gate, ...]

    @property
    def gated_bases(self) -> frozenset[str]:
        return frozenset(gate.base for gate in self.gates)


def _is_agent_tool(name: str) -> bool:
    return split_native(name)[0] == "Agent"


def _builtin_agent_tool(name: str) -> bool:
    return name in {f"Agent({pattern})" for pattern in _BUILTIN_AGENT_PATTERNS}


def _is_mcp_parameter_rule(rule: ToolRule) -> bool:
    return any(
        native.startswith("mcp__") and split_native(native)[1] is not None for native in rule.native
    )


def _platform_rule(policy: PermissionPolicy, kind: PlatformRuleKind) -> PlatformRule | None:
    return next((rule for rule in policy.platform_rules if rule.kind == kind), None)


def _has_platform_agent_deny(policy: PermissionPolicy) -> bool:
    return any(
        rule.origin == PLATFORM_ORIGIN and rule.capability == "agent" for rule in policy.rules
    )


def _claude_policy(policy: PermissionPolicy) -> PermissionPolicy:
    """Apply Claude's one platform-rule quirk to the policy every reader below sees.

    Claude's generic ``Agent`` permission covers its built-in agents too. When they are
    enabled, the platform ``agent`` deny drops ``Agent`` (names and tools) and keeps Mars's
    separate messaging and listing tools, so the emitter, ``--tools`` and the report agree.
    """

    if _platform_rule(policy, "builtin-agents") is not None:
        return policy

    def adjusted(rule: ToolRule) -> ToolRule:
        if (
            rule.origin != PLATFORM_ORIGIN
            or rule.capability != "agent"
            or not any(
                split_native(n)[0] == "Agent" for n in (*rule.native, *(rule.native_tools or ()))
            )
        ):
            return rule
        return rule.model_copy(
            update={
                "native": tuple(n for n in rule.native if split_native(n)[0] != "Agent"),
                "native_tools": tuple(
                    t for t in rule.native_tools or () if split_native(t)[0] != "Agent"
                )
                if rule.native_tools is not None
                else None,
                "note": "generic Agent omitted: it cannot be denied without also disabling "
                "allowed built-in agents",
            }
        )

    return policy.model_copy(update={"rules": tuple(adjusted(rule) for rule in policy.rules)})


def _take_variadic_tool_values(args: tuple[str, ...], start: int) -> tuple[list[str], int]:
    values: list[str] = []
    index = start
    while index < len(args) and not args[index].startswith("-"):
        values.extend(split_csv_entries(args[index]))
        index += 1
    return values, index


def _read_passthrough(extra_args: tuple[str, ...]) -> _Passthrough:
    remaining: list[str] = []
    allowed: list[str] = []
    disallowed: list[str] = []
    index = 0
    while index < len(extra_args):
        token = extra_args[index]
        matched = False
        for flags, target in (
            (_ALLOWED_TOOL_FLAGS, allowed),
            (_DISALLOWED_TOOL_FLAGS, disallowed),
        ):
            if token in flags:
                values, next_index = _take_variadic_tool_values(extra_args, index + 1)
                target.extend(values)
                index = next_index
                matched = True
                break
            matching_prefix = next(
                (f"{flag}=" for flag in flags if token.startswith(f"{flag}=")), None
            )
            if matching_prefix is not None:
                target.extend(split_csv_entries(token.removeprefix(matching_prefix)))
                index += 1
                matched = True
                break
        if matched:
            continue
        remaining.append(token)
        index += 1

    return _Passthrough(
        args=tuple(remaining),
        allowed=tuple(dedupe_nonempty(allowed)),
        disallowed=tuple(dedupe_nonempty(disallowed)),
    )


def _command_natives(commands: tuple[PlatformCommand, ...]) -> tuple[str, ...]:
    return tuple(
        native
        for command in commands
        for native in (
            (f"Bash({command.command})",)
            if command.match == "exact"
            else (f"Bash({command.command})", f"Bash({command.command} *)")
        )
    )


_USER_SHELL_COMMANDS = shell_commands(
    primary=True, spawner=True, split_shell_and_tool_routes=True, include_help=False
)
CLAUDE_USER_ALLOWS: tuple[str, ...] = (
    MERIDIAN_MCP_TOOL,
    *_command_natives(_USER_SHELL_COMMANDS),
)
_CLAUDE_USER_ALLOW_SET = frozenset(CLAUDE_USER_ALLOWS)


def _meridian_shell(policy: PermissionPolicy) -> tuple[PlatformCommand, ...]:
    platform = _platform_rule(policy, "meridian-commands")
    return platform.commands if platform is not None else ()


def _filter_passthrough_allows(
    policy: PermissionPolicy,
    passthrough: _Passthrough,
    gated_bases: frozenset[str],
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """Split passthrough allows into kept and dropped: a profile allowlist owns its tools."""

    allowed = passthrough.allowed
    if policy.is_allowlist:
        return (), allowed

    generic_agent_denied = _has_platform_agent_deny(policy)
    builtins_denied = _platform_rule(policy, "builtin-agents") is not None
    kept: list[str] = []
    dropped: list[str] = []
    for native in allowed:
        drop = split_native(native)[0] in gated_bases
        if generic_agent_denied and _is_agent_tool(native):
            drop = drop or builtins_denied or not _builtin_agent_tool(native)
        (dropped if drop else kept).append(native)
    return tuple(dedupe_nonempty(kept)), tuple(dedupe_nonempty(dropped))


def _compile_channels(policy: PermissionPolicy, passthrough: _Passthrough) -> _Channels:
    meridian_tools = (MERIDIAN_MCP_TOOL, *_command_natives(_meridian_shell(policy)))
    allow: list[str] = []
    deny: list[str] = []
    ask: list[str] = []
    plain: list[tuple[ToolRule, str]] = []
    for rule in policy.rules:
        if rule.is_wildcard or rule.native_status != "known":
            continue
        for native in rule.native:
            if rule.action == "allow":
                allow.append(native)
            elif split_native(native)[1] is not None:
                (deny if rule.action == "deny" else ask).append(native)
            else:
                plain.append((rule, native))

    # A plain deny or ask on a tool Meridian grants commands for would shadow the grants, which
    # Claude checks after it. Where the mode already makes unmatched calls ask or refuses
    # them, the mode stands in for the rule; elsewhere the rule stays and shadows the grants,
    # and the grant line says so.
    skip_prompts, profile_mode = _policy_mode(policy, ())
    completion_gates_free = not skip_prompts and profile_mode in (None, "manual", "dontAsk")
    meridian_bases = {split_native(native)[0] for native in meridian_tools}
    gates: dict[tuple[str | None, str], _Gate] = {}
    disallowed: list[str] = []
    for rule, native in plain:
        if native in meridian_bases and completion_gates_free:
            key = (rule.capability, native)
            earlier = gates.get(key)
            action = strictest(a for a in (rule.action, earlier and earlier.action) if a)
            assert action is not None
            gates[key] = _Gate(rule.capability, native, action)
        elif rule.action == "deny":
            disallowed.append(native)
        else:
            ask.append(native)

    if _platform_rule(policy, "builtin-agents") is not None:
        disallowed.extend(f"Agent({pattern})" for pattern in _BUILTIN_AGENT_PATTERNS)

    gate_tuple = tuple(gates.values())
    gated_bases = frozenset(gate.base for gate in gate_tuple)
    # The mode refuses a gated tool's unmatched calls, so an allow for the tool would open
    # them: only the grants stay.
    allow = [native for native in allow if split_native(native)[0] not in gated_bases]
    allow.extend(meridian_tools)
    kept, _ = _filter_passthrough_allows(policy, passthrough, gated_bases)
    allow.extend(kept)
    disallowed.extend(passthrough.disallowed)
    denied = tuple(dedupe_nonempty(disallowed))
    compiled_deny = tuple(dedupe_nonempty(deny))
    compiled_ask = tuple(dedupe_nonempty(ask))
    blockers = frozenset((*denied, *compiled_deny, *compiled_ask))
    return _Channels(
        allow=tuple(
            native
            for native in dedupe_nonempty(allow)
            if native not in blockers and split_native(native)[0] not in blockers
        ),
        deny=compiled_deny,
        ask=compiled_ask,
        disallowed=denied,
        gates=gate_tuple,
    )


def _compile_tool_hook(channels: _Channels, *, interactive: bool) -> ExtensionPolicy | None:
    """The scoped Bash denies and asks as emitted."""

    channel_actions: tuple[tuple[tuple[str, ...], ToolAction], ...] = (
        ((*channels.disallowed, *channels.deny), "deny"),
        (channels.ask, "ask"),
    )
    rules: list[tuple[str, str, ToolAction]] = []
    for natives, action in channel_actions:
        for native in natives:
            base, pattern = split_native(native)
            if base == "Bash" and pattern is not None:
                # Claude's older spelling of a trailing ` *`, which a passthrough flag may use.
                if pattern.endswith(":*"):
                    pattern = pattern.removesuffix(":*") + " *"
                rules.append((native, pattern, action))
    return native_rules_hook_policy(rules, interactive=interactive)


def _available_tools(policy: PermissionPolicy) -> tuple[str, ...]:
    if not policy.is_allowlist:
        return ()
    shell = ("Bash",) if _meridian_shell(policy) else ()
    return tuple(dedupe_nonempty((*callable_tools(policy.rules), *shell)))


def _compile_sandbox(
    policy: PermissionPolicy,
    channels: _Channels,
    mode: PermissionMode | None,
    network: ClaudeNetworkSettings | None,
) -> ClaudeSandboxSettings | None:
    if policy.sandbox == "default":
        return None
    if policy.sandbox == "danger-full-access":
        return ClaudeSandboxSettings(enabled=False)
    # Sandbox auto-approval accepts unmatched Bash before any mode can refuse it.
    return ClaudeSandboxSettings(
        enabled=True,
        deny_write=policy.sandbox_write_roots if policy.sandbox == "read-only" else (),
        auto_allow_bash=mode == "auto" and not channels.ask,
        network=network,
    )


def _approval_mode(policy: PermissionPolicy) -> tuple[bool, PermissionMode | None]:
    """What ``approval`` alone compiles to."""

    if policy.approval in ("yolo", "never"):
        return True, None
    if policy.approval == "auto":
        return False, "auto"
    if policy.approval == "confirm":
        return False, "manual"
    return False, None


def _policy_mode(
    policy: PermissionPolicy, gates: tuple[_Gate, ...]
) -> tuple[bool, PermissionMode | None]:
    """The mode the profile needs: one that keeps its allowlists and gates authoritative."""

    if policy.is_allowlist:
        return False, "dontAsk"
    # Gated unmatched calls need approval; acceptEdits would run file commands.
    mode: PermissionMode | None = "manual" if gates else None
    if mode is None and policy.approval == "auto" and unscoped_action(policy.rules, "*") == "ask":
        # An unscoped ``*: ask`` decides every unmatched call; auto's classifier would.
        mode = "acceptEdits"
    return (False, mode) if mode is not None else _approval_mode(policy)


def _channel_of(native: str, permissions: ClaudePermissions) -> str | None:
    settings = permissions.settings
    if native in permissions.disallowed_tools:
        return "--disallowedTools"
    if native in settings.deny:
        return "--settings permissions.deny"
    if native in settings.ask:
        return "--settings permissions.ask"
    if native in settings.allow:
        return "--settings permissions.allow"
    return None


def _shadow(native: str, permissions: ClaudePermissions) -> str | None:
    """The emitted deny or ask Claude checks before this allow and that covers it."""

    base, scope = split_native(native)
    for blocker in (
        *permissions.disallowed_tools,
        *permissions.settings.deny,
        *permissions.settings.ask,
    ):
        blocker_base, blocker_scope = split_native(blocker)
        if blocker_base != base:
            continue
        if blocker_scope is None or (scope is not None and fnmatchcase(scope, blocker_scope)):
            return blocker
    return None


def _render_placed(placed: list[tuple[str, str]]) -> str:
    by_channel: dict[str, list[str]] = {}
    for channel, native in placed:
        by_channel.setdefault(channel, []).append(native)
    return "; ".join(f"{channel} {','.join(names)}" for channel, names in by_channel.items())


def _gate_note(
    permissions: ClaudePermissions,
    *,
    capability: str | None,
    bases: list[str],
    interactive: bool,
) -> str:
    names = ", ".join(bases)
    mode = permissions.permission_mode
    if mode is None:
        note = f"a passthrough permission flag decides unmatched {names} calls"
    elif mode == "dontAsk":
        note = f"dontAsk refuses unmatched {names} calls"
    else:
        note = f"unmatched {names} calls need approval under --permission-mode {mode}, " + (
            "so Claude prompts the human"
            if interactive
            else "and a spawn has no one to ask, so Claude refuses them"
        )
    if capability is None or capability in _READ_ONLY_CLASS_CAPABILITIES:
        note += (
            "; this does not stop calls Claude classifies as read-only (for Bash: echo, cat, ls, "
            "grep and the like): they run without asking"
        )
    if mode == "acceptEdits" and capability == "bash":
        note += (
            "; acceptEdits also runs file commands (mkdir, cp, mv, rm, sed -i, output "
            "redirection) on paths inside the working directories"
        )
    return note


def _gate_is_exact(gate: _Gate, permissions: ClaudePermissions, *, interactive: bool) -> bool:
    if permissions.permission_mode is None:
        return False
    if gate.capability is None or gate.capability in _READ_ONLY_CLASS_CAPABILITIES:
        return False
    # A primary's human answers the prompt: right for ask, a widening for deny.
    return not interactive or gate.action == "ask"


def _tool_rule_line(
    policy: PermissionPolicy,
    rule: ToolRule,
    permissions: ClaudePermissions,
    channels: _Channels,
    *,
    interactive: bool,
    version: tuple[int, int, int] | None,
) -> ReportLine | None:
    if rule.native_status != "known":
        return None
    element = rule_element(rule)
    if rule.is_wildcard:
        if rule.action == "deny" and permissions.restrict_tools:
            note = f"--tools {','.join(permissions.available_tools)} and dontAsk"
            if "Skill" not in permissions.available_tools:
                note += "; Skill is not in --tools, so on-demand skills cannot load"
            note += "; MCP tools stay listed and dontAsk refuses those not allowed"
            if "Bash" in permissions.available_tools and "Bash" not in callable_tools(policy.rules):
                note += (
                    "; Bash is listed only for Meridian's commands, and dontAsk also lets it run "
                    "calls Claude classifies as read-only (echo, cat, ls, grep and the like)"
                )
            return ReportLine(element, "native", note)
        return ReportLine(element, "unsupported", "Claude has no native wildcard permission rule")
    if not rule.native:
        return None

    placed: list[tuple[str, str]] = []
    notes: list[str] = []
    unconfirmed = False
    if _is_mcp_parameter_rule(rule):
        minimum = ".".join(map(str, _MCP_PARAMETER_MIN_VERSION))
        if version is None:
            notes.append(
                f"not confirmed: Claude Code applies a parameter rule from {minimum}, and "
                "this launch's version is unknown"
            )
            unconfirmed = True
        elif version < _MCP_PARAMETER_MIN_VERSION:
            return ReportLine(
                element,
                "unsupported",
                f"not enforced: Claude Code applies a parameter rule from {minimum}, and this "
                f"launch runs {'.'.join(map(str, version))}",
            )
    gates = {gate.base: gate for gate in channels.gates}
    gated = [native for native in rule.native if rule.action != "allow" and native in gates]
    partial = unconfirmed or not all(
        _gate_is_exact(gates[native], permissions, interactive=interactive) for native in gated
    )
    if gated:
        notes.append(
            f"no plain {', '.join(gated)} {rule.action} rule, since Claude checks it before "
            "Meridian's command grants, and no other allow for the tool; "
            + _gate_note(
                permissions, capability=rule.capability, bases=gated, interactive=interactive
            )
        )
    # ``_claude_policy`` noted the dropped Agent; ``complete_report`` renders the note.
    partial = partial or (rule.origin == PLATFORM_ORIGIN and bool(rule.note))
    for native in rule.native:
        if native in gated:
            continue
        channel = _channel_of(native, permissions)
        blocker = _shadow(native, permissions) if rule.action == "allow" else None
        if channel is None:
            notes.append(
                f"{native} omitted: Claude checks {blocker} first"
                if blocker is not None
                else f"{native} omitted"
            )
            partial = True
            continue
        placed.append((channel, native))
        if rule.action != "allow" and split_native(native)[0] == "Bash" and rule.is_scoped:
            notes.append("a PreToolUse hook also checks the command before another hook changes it")
        if blocker is not None:
            notes.append(f"Claude checks {blocker} first, so {native} never applies")
            partial = True
        if rule.action == "ask" and permissions.permission_mode == "dontAsk" and interactive:
            notes.append("dontAsk refuses it instead of asking the human")
            partial = True
    if rule.action == "ask" and placed and not interactive and not unconfirmed:
        notes.append("a spawn has no one to ask, so Claude refuses it")
    if rule.capability is None:
        notes.append("emitted as an older build wrote it")
        partial = True
    elif rule.native_tools is None and rule.action != "deny" and rule.is_scoped:
        # Claude scopes some tools through another's permission (Write through Edit(path)),
        # so the fallback can name the wrong tool for --tools and gating.
        notes.append(
            f"the launch snapshot predates per-rule tool names, so {','.join(rule.tools)} "
            "is read from the permission name"
        )
        partial = True
    note = "; ".join(part for part in (_render_placed(placed), *notes) if part)
    return ReportLine(element, "partial" if partial else "native", note)


def _meridian_commands_line(
    policy: PermissionPolicy, platform: PlatformRule, permissions: ClaudePermissions
) -> ReportLine:
    commands = _meridian_shell(policy)
    natives = _command_natives(commands)
    emitted = [native for native in natives if native in permissions.settings.allow]
    # Claude checks every deny and ask before any allow, so a deny or ask that matches a grant
    # keeps restricting it here and on no other harness.
    blocked: dict[str, list[str]] = {}
    for native in natives:
        blocker = _shadow(native, permissions)
        if native not in emitted or blocker is not None:
            blocked.setdefault(blocker or "", []).append(native)
    for command in commands:
        for rule in policy.rules:
            if rule.origin == PLATFORM_ORIGIN or rule.action == "allow":
                continue
            for native in rule.native:
                base, pattern = split_native(native)
                if base == "Bash" and pattern is not None and command_in_scope(command, pattern):
                    blocked.setdefault(native, []).append(
                        f"Bash({command.command}{' *' if command.match == 'prefix' else ''})"
                    )
    if blocked:
        problems = [
            f"{','.join(names)}: Claude checks {blocker} first, so the grant does not hold"
            if blocker
            else f"{','.join(names)} omitted, so the grant does not hold"
            for blocker, names in blocked.items()
        ]
        return ReportLine(platform_element(platform), "partial", "; ".join(problems))
    note = "--settings permissions.allow " + ",".join(emitted)
    if permissions.restrict_tools and "Bash" not in callable_tools(policy.rules):
        return ReportLine(
            platform_element(platform),
            "partial",
            f"{note}; adding Bash to --tools for them also lets dontAsk run other commands "
            "Claude classifies as read-only",
        )
    return ReportLine(platform_element(platform), "platform", note)


def _platform_lines(policy: PermissionPolicy, permissions: ClaudePermissions) -> list[ReportLine]:
    lines: list[ReportLine] = []
    for platform in policy.platform_rules:
        if platform.kind == "builtin-agents":
            names = ",".join(f"Agent({pattern})" for pattern in _BUILTIN_AGENT_PATTERNS)
            lines.append(
                ReportLine(platform_element(platform), "platform", f"--disallowedTools {names}")
            )
        elif platform.kind == "meridian-commands":
            lines.append(_meridian_commands_line(policy, platform, permissions))
    return lines


def _mode_note(skip_prompts: bool, mode: PermissionMode | None) -> str:
    if skip_prompts:
        return "--dangerously-skip-permissions"
    if mode is not None:
        return f"--permission-mode {mode}"
    return "Claude default"


def _approval_line(
    policy: PermissionPolicy,
    passthrough: _Passthrough,
    *,
    policy_mode: tuple[bool, PermissionMode | None],
) -> ReportLine:
    element = f"approval: {policy.approval}"
    compiled = _mode_note(*policy_mode)
    if passthrough.overrides_mode:
        return ReportLine(
            element,
            "partial",
            f"{compiled}, which a passthrough permission flag replaces",
        )
    if policy_mode == _approval_mode(policy):
        if policy_mode[1] == "auto":
            compiled += (
                "; Claude runs manual instead when the model or the account does not offer "
                "auto, and a spawn's report says so"
            )
        return ReportLine(element, "native", compiled)
    if policy.is_allowlist:
        return ReportLine(element, "partial", f"{compiled}; the allowlist decides every call")
    note = f"{compiled}, so unmatched calls of a restricted capability need approval"
    if policy_mode[1] == "manual":
        note += (
            "; acceptEdits would run its unmatched calls (edits, or file commands such as "
            "touch and rm), so edits the rules do not allow need approval too"
        )
    if policy.approval == "auto":
        note += (
            "; --permission-mode auto would let Claude's classifier approve those calls "
            "instead of leaving them to the rules"
        )
    if policy.approval in ("never", "yolo"):
        note += (
            "; other calls that need approval (most Bash commands, web and MCP tools) are "
            "refused in a spawn and prompt in a primary"
        )
    return ReportLine(element, "partial", note)


def _source_lines(
    policy: PermissionPolicy,
    permissions: ClaudePermissions,
    channels: _Channels,
    passthrough: _Passthrough,
    *,
    policy_mode: tuple[bool, PermissionMode | None],
    settings_allows: tuple[tuple[str, tuple[str, ...]], ...],
) -> list[ReportLine]:
    lines: list[ReportLine] = []
    if passthrough.allowed:
        kept, dropped = _filter_passthrough_allows(policy, passthrough, channels.gated_bases)
        emitted = frozenset(permissions.settings.allow)
        dropped = (*dropped, *(native for native in kept if native not in emitted))
        kept = tuple(native for native in kept if native in emitted)
        parts: list[str] = []
        if kept:
            parts.append("--settings permissions.allow " + ",".join(kept))
        if dropped:
            parts.append("dropped by profile/platform policy: " + ",".join(dropped))
        lines.append(
            ReportLine(
                _PASSTHROUGH_ALLOW_ELEMENT, "partial" if dropped else "native", "; ".join(parts)
            )
        )
    if policy.is_allowlist or channels.gates:
        for path, allows in settings_allows:
            # Meridian's own entries are its grants, which the CLI holds to the launch's.
            widening = tuple(
                entry
                for entry in allows
                if entry not in _CLAUDE_USER_ALLOW_SET
                and (
                    not permissions.restrict_tools
                    or split_native(entry)[0] in permissions.available_tools
                    or entry.startswith("mcp__")
                )
            )
            if widening:
                lines.append(
                    ReportLine(
                        f"source: Claude settings {path}",
                        "partial",
                        "Claude merges this file's permissions.allow into the launch, so "
                        "these run outside the profile allowlist: " + ",".join(widening),
                    )
                )
    if passthrough.has(_BYPASS_FLAG):
        lines.append(
            ReportLine(
                f"source: passthrough {_BYPASS_FLAG}",
                "partial",
                "bypasses Claude's permission mode, so the profile's mode and allowlists no "
                "longer decide unmatched calls; --tools, deny and ask rules still hold",
            )
        )
    if passthrough.has(_ALLOW_BYPASS_FLAG):
        lines.append(
            ReportLine(
                f"source: passthrough {_ALLOW_BYPASS_FLAG}",
                "partial",
                "lets the session switch to bypassPermissions, which overrides the profile's "
                "mode and allowlists",
            )
        )
    passthrough_mode = passthrough.value(_MODE_FLAG)
    if passthrough_mode is not None and policy_mode != (False, passthrough_mode):
        lines.append(
            ReportLine(
                f"source: passthrough {_MODE_FLAG}",
                "partial",
                f"--permission-mode {passthrough_mode} replaces the profile's "
                f"{_mode_note(*policy_mode)}; allowlists hold only where that mode refuses "
                "unmatched calls",
            )
        )
    if passthrough.has(_SETTINGS_FLAG) and not permissions.settings.empty:
        lines.append(
            ReportLine(
                f"source: passthrough {_SETTINGS_FLAG}",
                "partial",
                "Claude keeps only the last --settings, so Meridian's, which carries the "
                "profile policy, replaces it",
            )
        )
    return lines


def _sandbox_line(policy: PermissionPolicy, permissions: ClaudePermissions) -> ReportLine:
    sandbox = permissions.settings.sandbox
    assert sandbox is not None
    settings = "--settings sandbox.enabled=" + str(sandbox.enabled).lower()
    if policy.sandbox == "read-only":
        settings += " with filesystem.denyWrite on workspace roots"
    status: ReportStatus = "native"
    if policy.sandbox != "danger-full-access":
        status = "partial"
        settings += "; confines Bash subprocesses only, not Edit/Write"
        if permissions.permission_mode == "auto":
            settings += (
                "; under --permission-mode auto Claude's classifier, not acceptEdits, decides "
                "an Edit/Write outside the working directories, so it can run"
            )
    return ReportLine(f"sandbox: {policy.sandbox}", status, settings)


def compile_claude_permissions(
    spec: ResolvedLaunchSpec,
) -> tuple[ClaudePermissions, EnforcementReport]:
    """Compile one spec without deriving a Claude name from a capability."""

    policy = _claude_policy(spec.permission_policy)
    passthrough = _read_passthrough(spec.extra_args)
    channels = _compile_channels(policy, passthrough)
    network = project_claude_network(policy, native_config=spec.native_config)
    policy_mode = _policy_mode(policy, channels.gates)
    sandbox = _compile_sandbox(policy, channels, policy_mode[1], network.native)
    # A passthrough mode is the launcher's own choice; Claude takes the last one, so
    # Meridian omits its mode rather than silently overriding it.
    skip_prompts, permission_mode = (False, None) if passthrough.overrides_mode else policy_mode
    permissions = ClaudePermissions(
        skip_permission_prompts=skip_prompts,
        permission_mode=permission_mode,
        permission_prompts=None if spec.interactive else "none",
        restrict_tools=policy.is_allowlist,
        available_tools=_available_tools(policy),
        disallowed_tools=channels.disallowed,
        settings=ClaudeSettings(
            allow=channels.allow,
            deny=channels.deny,
            ask=channels.ask,
            additional_directories=tuple(root.as_posix() for root in spec.projected_roots),
            sandbox=sandbox,
            tool_hook=_compile_tool_hook(channels, interactive=spec.interactive),
        ),
        passthrough_args=passthrough.args,
    )

    interactive = spec.interactive
    lines = [
        line
        for rule in policy.rules
        if (
            line := _tool_rule_line(
                policy,
                rule,
                permissions,
                channels,
                interactive=interactive,
                version=spec.claude_runtime.version,
            )
        )
        is not None
    ]
    lines.extend(_platform_lines(policy, permissions))
    if policy.sandbox != "default":
        lines.append(_sandbox_line(policy, permissions))
    network_line = claude_network_line(
        policy,
        network,
        sandbox_enabled=bool(sandbox is not None and sandbox.enabled),
    )
    if permissions.permission_mode == "auto" and not isinstance(policy.network, Allow):
        network_line = replace(
            network_line,
            note=network_line.note
            + "; web tools (WebFetch, WebSearch) are outside this setting, and under "
            "--permission-mode auto Claude's classifier, not acceptEdits, decides them",
        )
    lines.append(network_line)
    if permissions.settings.additional_directories:
        lines.append(
            ReportLine(
                "workspace: projected roots",
                "native",
                "--settings permissions.additionalDirectories "
                + ",".join(permissions.settings.additional_directories),
            )
        )
    if policy.approval != "default":
        lines.append(_approval_line(policy, passthrough, policy_mode=policy_mode))
    lines.extend(
        _source_lines(
            policy,
            permissions,
            channels,
            passthrough,
            policy_mode=policy_mode,
            settings_allows=spec.claude_runtime.settings_allows,
        )
    )
    lines.extend(unsupported_native_config_report(spec.native_config, harness="Claude"))
    lines.extend(compaction_report(spec, harness="Claude"))
    return permissions, complete_report(
        policy,
        lines,
        harness="Claude",
        grants_first=False,
    )


__all__ = [
    "CLAUDE_NETWORK_ALLOW_DOMAINS",
    "CLAUDE_USER_ALLOWS",
    "ClaudeNetworkSettings",
    "ClaudePermissions",
    "ClaudeSandboxSettings",
    "ClaudeSettings",
    "compile_claude_permissions",
    "project_claude_network",
]
