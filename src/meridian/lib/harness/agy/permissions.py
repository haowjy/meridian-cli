"""Compile Meridian's permission policy for ``agy``: CLI flags, ``--settings``, and report.

This module is the single owner of ``agy``'s sandbox, network, approval, and tool-rule
projection. Each launch resolves one sandbox/approval outcome once at bind, emits the exact
CLI flags from that outcome, and builds the permission report from the same state.

Mars decides what ``agy`` can carry: a rule it spells as ``agy`` permission strings
(``command(git reset --hard)``) arrives with them in ``native_permission`` and a ``note`` on
what ``agy`` does not catch. This module groups those strings by
action and adds each list to the one ``agy`` would have used without Meridian: the list in a
``--settings`` the person passed, else the one in their ``settings.json``. Both are needed
because ``--settings`` replaces a list key by key and ``agy`` uses the last ``--settings`` only.
Every list Meridian doesn't add to (``allow``, ``deny`` when no rule is carried) is left as
``agy`` would read it, so the person's own settings behave as they would without Meridian.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol, cast, runtime_checkable

import frontmatter  # pyright: ignore[reportMissingTypeStubs]  # python-frontmatter ships no types.

from meridian.lib.core.permission_policy import (
    Allow,
    EnforcementReport,
    Hosts,
    ReportLine,
    complete_report,
    network_policy_element,
    rule_element,
)
from meridian.lib.harness.agy.state import user_settings_path
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.permissions import meridian_tool_report

# ``agy`` ignores ``ask`` under ``--dangerously-skip-permissions`` or ``always-proceed``.
_ASK_IGNORED = "agy ignores ask rules under --dangerously-skip-permissions"
_ASK_IGNORED_ALWAYS_PROCEED = "agy ignores ask rules under toolPermission: always-proceed"
_FULL_ACCESS = "sandbox: danger-full-access"


@dataclass(frozen=True)
class AgyPermissions:
    """What a launch passes to ``agy``: CLI flags, ``--settings``, extra args, and report lines."""

    settings: str | None
    extra_args: tuple[str, ...]
    lines: tuple[ReportLine, ...]
    unsandboxed: bool = False
    cli_args: tuple[str, ...] = ()


@runtime_checkable
class _HasAgyPermissions(Protocol):
    permissions: AgyPermissions | None


# agy parses flags Go-style, so one dash works as well as two.
_SETTINGS_FLAGS = ("--settings", "-settings")
_SETTINGS_PREFIXES = ("--settings=", "-settings=")


def _split_settings_arg(args: tuple[str, ...]) -> tuple[str | None, tuple[str, ...]]:
    """The last ``--settings`` value in ``args`` (``agy`` uses the last) and the rest."""

    value: str | None = None
    rest: list[str] = []
    i = 0
    while i < len(args):
        arg = args[i]
        if arg in _SETTINGS_FLAGS and i + 1 < len(args):
            value = args[i + 1]
            i += 2
            continue
        if arg.startswith(_SETTINGS_PREFIXES):
            value = arg.partition("=")[2]
            i += 1
            continue
        rest.append(arg)
        i += 1
    return value, tuple(rest)


def _read_settings(source: str, *, inline: bool, cwd: Path) -> dict[str, object]:
    """A settings document: inline JSON (``--settings`` value) or the file at ``source``."""

    text = source if inline else (cwd / Path(source).expanduser()).read_text()
    doc: object = json.loads(text)
    if not isinstance(doc, dict):
        raise ValueError("not a JSON object")
    permissions = cast("dict[str, object]", doc).get("permissions", {})
    if not isinstance(permissions, dict):
        raise ValueError("permissions is not an object")
    return cast("dict[str, object]", doc)


def _permissions_of(doc: dict[str, object]) -> dict[str, object]:
    return cast("dict[str, object]", doc.get("permissions", {}))


def _strings(permissions: dict[str, object], action: str) -> list[str]:
    entries = permissions.get(action, [])
    return (
        [e for e in cast("list[object]", entries) if isinstance(e, str)]
        if isinstance(entries, list)
        else []
    )


def _build_cli_args(
    *,
    skip_permissions: bool,
    emit_mode_auto: bool,
    emit_sandbox: bool,
    settings: str | None,
) -> tuple[str, ...]:
    args: list[str] = []
    if skip_permissions:
        args.append("--dangerously-skip-permissions")
    elif emit_mode_auto:
        args.extend(("--mode", "auto"))
    if emit_sandbox:
        args.append("--sandbox")
    if settings is not None:
        args.extend(("--settings", settings))
    return tuple(args)


def compile_agy_permissions(
    spec: ResolvedLaunchSpec, cwd: Path, *, agent_file: Path | None = None
) -> AgyPermissions:
    """Resolve ``agy``'s sandbox, approval, network, and tool-rule projection in one pass.

    Returns the permission CLI flags, the single ``--settings`` value (``None`` when nothing
    needs one), the remaining ``extra_args``, whether ``agy``'s terminal sandbox is off, and
    the report lines for every policy element this module decides.
    """

    policy = spec.permission_policy
    skip_permissions = policy.approval in {"never", "yolo"}
    is_auto = policy.approval == "auto"
    is_default_approval = policy.approval == "default"
    is_confirm = policy.approval == "confirm"
    is_constrained_sandbox = policy.sandbox in {"workspace-write", "read-only"}
    is_full_access = policy.sandbox == "danger-full-access"

    wants_outbound_network = isinstance(policy.network, Allow) or bool(
        policy.network.allow - policy.network.deny
    )
    can_use_always_proceed = is_default_approval or (not spec.interactive and is_auto)
    wants_unsandbox_for_full_access = is_full_access and can_use_always_proceed
    wants_unsandbox_for_network = (
        is_constrained_sandbox and wants_outbound_network and can_use_always_proceed
    )
    wants_always_proceed = wants_unsandbox_for_full_access or wants_unsandbox_for_network
    wants_proceed_in_sandbox = (
        not spec.interactive
        and is_default_approval
        and is_constrained_sandbox
        and not wants_outbound_network
    )
    default_tool_permission: str | None = (
        "always-proceed"
        if wants_always_proceed
        else "proceed-in-sandbox"
        if wants_proceed_in_sandbox
        else None
    )

    given, extra_args = _split_settings_arg(spec.extra_args)
    doc: dict[str, object] = {}
    given_error: OSError | ValueError | None = None
    if given is not None:
        try:
            doc = _read_settings(given, inline=given.lstrip().startswith("{"), cwd=cwd)
        except (OSError, ValueError) as exc:
            given_error = exc

    # A toolPermission the person passed in --settings always wins over Meridian's default.
    user_has_tool_permission = given_error is None and "toolPermission" in doc
    user_tool_permission = doc.get("toolPermission") if user_has_tool_permission else None
    effective_tool_permission = (
        user_tool_permission
        if user_has_tool_permission
        else (default_tool_permission if given_error is None else None)
    )

    unsandboxed_by_skip = skip_permissions
    unsandboxed_by_tool_permission = (
        given_error is None and effective_tool_permission == "always-proceed"
    )
    unsandboxed = unsandboxed_by_skip or unsandboxed_by_tool_permission
    auto_overridden = (
        is_auto and not spec.interactive and wants_always_proceed and unsandboxed_by_tool_permission
    )
    emit_mode_auto = is_auto and not auto_overridden
    emit_sandbox = is_constrained_sandbox and not unsandboxed

    lines: list[ReportLine] = []

    # 1. Approval report line.
    if skip_permissions:
        lines.append(
            ReportLine(f"approval: {policy.approval}", "native", "--dangerously-skip-permissions")
        )
    elif is_auto:
        if auto_overridden:
            lines.append(
                ReportLine(
                    "approval: auto",
                    "unsupported",
                    "agy --mode auto forces the offline terminal sandbox on; headless uses "
                    "--settings toolPermission=always-proceed instead",
                )
            )
        else:
            lines.append(ReportLine("approval: auto", "native", "--mode auto"))

    # 2. Sandbox report line.
    if is_constrained_sandbox:
        if unsandboxed_by_skip:
            lines.append(
                ReportLine(
                    f"sandbox: {policy.sandbox}",
                    "unsupported",
                    "--dangerously-skip-permissions disables agy's terminal sandbox",
                )
            )
        elif unsandboxed_by_tool_permission:
            if wants_unsandbox_for_network and not user_has_tool_permission:
                network_label = (
                    "network: allow" if isinstance(policy.network, Allow) else "network allowlist"
                )
                lines.append(
                    ReportLine(
                        f"sandbox: {policy.sandbox}",
                        "unsupported",
                        f"agy's terminal sandbox blocks all shell network; {network_label} sets "
                        "--settings toolPermission=always-proceed, which disables the terminal "
                        "sandbox and skips approval prompts",
                    )
                )
            else:
                lines.append(
                    ReportLine(
                        f"sandbox: {policy.sandbox}",
                        "unsupported",
                        "your --settings sets toolPermission=always-proceed, which disables "
                        "agy's terminal sandbox and skips approval prompts",
                    )
                )
        elif effective_tool_permission == "proceed-in-sandbox":
            lines.append(
                ReportLine(
                    f"sandbox: {policy.sandbox}",
                    "partial",
                    "--sandbox with --settings toolPermission=proceed-in-sandbox confines shell "
                    "commands and auto-proceeds inside the sandbox without prompts (deny rules "
                    "hold); /tmp and the project remain writable; file tools are unverified"
                    + (
                        "; Meridian write commands cannot reach ~/.meridian"
                        if not spec.interactive
                        else ""
                    ),
                )
            )
        else:
            lines.append(
                ReportLine(
                    f"sandbox: {policy.sandbox}",
                    "partial",
                    "--sandbox confines shell commands; /tmp and the project remain writable; "
                    "file tools are unverified"
                    + (
                        "; Meridian write commands cannot reach ~/.meridian"
                        if not spec.interactive
                        else ""
                    ),
                )
            )
    elif is_full_access:
        if unsandboxed_by_skip:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "native",
                    "--dangerously-skip-permissions disables agy's terminal sandbox",
                )
            )
        elif unsandboxed_by_tool_permission:
            if wants_unsandbox_for_full_access and not user_has_tool_permission:
                lines.append(
                    ReportLine(
                        _FULL_ACCESS,
                        "partial",
                        "--settings toolPermission=always-proceed disables agy's terminal sandbox "
                        "and skips approval prompts",
                    )
                )
            else:
                lines.append(
                    ReportLine(
                        _FULL_ACCESS,
                        "partial",
                        "your --settings sets toolPermission=always-proceed, which disables "
                        "agy's terminal sandbox and skips approval prompts",
                    )
                )
        elif wants_unsandbox_for_full_access and given_error is not None:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "unsupported",
                    "cannot merge toolPermission=always-proceed into unreadable --settings; "
                    "agy's default sandbox remains on",
                )
            )
        elif wants_unsandbox_for_full_access and user_has_tool_permission:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "unsupported",
                    f"your --settings sets toolPermission={user_tool_permission}; "
                    "agy's terminal sandbox stays on",
                )
            )
        elif is_auto:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "unsupported",
                    "agy --mode auto requires the terminal sandbox; use approval: never or leave "
                    "approval unset for full access",
                )
            )
        elif is_confirm:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "unsupported",
                    "agy has no unsandboxed mode that keeps approval: confirm",
                )
            )

    # 3. Network report line (when unsandboxed, complete_report's unrestricted default applies).
    if not unsandboxed:
        network = policy.network
        if isinstance(network, Hosts) and not network.allow - network.deny:
            lines.append(
                ReportLine(
                    network_policy_element(policy.network),
                    "partial",
                    "agy's terminal sandbox blocks shell network by default; "
                    "settings.json read_url rules can still allow domains",
                )
            )
        else:
            lines.append(
                ReportLine(
                    network_policy_element(policy.network),
                    "unsupported",
                    "agy's terminal sandbox blocks shell network by default; "
                    "Meridian does not project network rules for agy",
                )
            )

    # 4. Scoped tool rules and native agent whole-tool denies.
    carried: dict[str, list[str]] = {"deny": [], "ask": []}
    for rule in policy.rules:
        permissions = list(rule.native_permission)
        if rule.covered_by is not None or rule.action == "allow" or not permissions:
            continue
        if rule.action == "ask" and unsandboxed and spec.interactive:
            note = _ASK_IGNORED if unsandboxed_by_skip else _ASK_IGNORED_ALWAYS_PROCEED
            lines.append(ReportLine(rule_element(rule), "unsupported", note))
            continue
        action = "deny" if rule.action == "ask" and not spec.interactive else rule.action
        carried[action].extend(permissions)
        if given_error is not None:
            lines.append(
                ReportLine(rule_element(rule), "unsupported", "your --settings cannot be read")
            )
            continue
        lines.append(
            ReportLine(
                rule_element(rule),
                "partial" if action != rule.action else "native",
                f"--settings permissions.{action}: {', '.join(permissions)}"
                + (
                    "; ask becomes deny headless so the turn can continue"
                    if action != rule.action
                    else ""
                ),
            )
        )
    if agent_file is not None and agent_file.is_file():
        raw_tools: object = frontmatter.loads(agent_file.read_text()).get("tools")
        tools = (
            {tool for tool in cast("list[object]", raw_tools) if isinstance(tool, str)}
            if isinstance(raw_tools, list)
            and all(isinstance(tool, str) for tool in cast("list[object]", raw_tools))
            else None
        )
        for rule in policy.rules:
            if rule.action != "deny" or rule.is_scoped or rule.covered_by is not None:
                continue
            if tools is not None and (rule.tools or rule.is_wildcard):
                allowed = {tool for r in policy.rules if r.action == "allow" for tool in r.tools}
                enforced = (tools <= allowed) if rule.is_wildcard else not (set(rule.tools) & tools)
                lines.append(
                    ReportLine(
                        rule_element(rule),
                        "native" if enforced else "partial",
                        "agent tools list omits the tool"
                        if enforced
                        else "agent file still allows the tool; run `meridian mars sync`",
                    )
                )

    # 5. Merge --settings (only reading settings.json when rules are carried).
    has_rules = any(carried.values())
    need_default_tool_permission = (
        default_tool_permission is not None and not user_has_tool_permission
    )
    if given_error is not None:
        if has_rules or default_tool_permission is not None:
            if has_rules and default_tool_permission is not None:
                omitted = f"without the agent's rules or toolPermission={default_tool_permission}"
            elif has_rules:
                omitted = "without the agent's rules"
            else:
                omitted = f"without toolPermission={default_tool_permission}"
            lines.append(
                ReportLine(
                    "agy --settings",
                    "partial",
                    f"cannot read {given}: {given_error}; passed as given, {omitted}",
                )
            )
        return AgyPermissions(
            given,
            extra_args,
            tuple(lines),
            unsandboxed=unsandboxed,
            cli_args=_build_cli_args(
                skip_permissions=skip_permissions,
                emit_mode_auto=emit_mode_auto,
                emit_sandbox=emit_sandbox,
                settings=given,
            ),
        )

    if (
        default_tool_permission is not None
        and user_has_tool_permission
        and user_tool_permission != default_tool_permission
        and not wants_unsandbox_for_full_access
        and not unsandboxed_by_tool_permission
    ):
        note = (
            f"your --settings sets toolPermission={user_tool_permission}; "
            "agy's terminal sandbox stays on"
            if wants_unsandbox_for_network
            else f"your --settings sets toolPermission={user_tool_permission}; "
            "Meridian did not set proceed-in-sandbox"
        )
        lines.append(ReportLine("agy --settings", "partial", note))

    if not has_rules and not need_default_tool_permission:
        return AgyPermissions(
            given,
            extra_args,
            tuple(lines),
            unsandboxed=unsandboxed,
            cli_args=_build_cli_args(
                skip_permissions=skip_permissions,
                emit_mode_auto=emit_mode_auto,
                emit_sandbox=emit_sandbox,
                settings=given,
            ),
        )

    sources: list[dict[str, object]] = []
    problems: list[str] = []
    if has_rules:
        stored = user_settings_path()
        try:
            sources.append(_read_settings(str(stored), inline=False, cwd=cwd))
        except FileNotFoundError:
            pass
        except (OSError, ValueError) as exc:
            problems.append(f"cannot read {stored}: {exc}")
    if given is not None:
        sources.append(doc)
    for problem in problems:
        lines.append(
            ReportLine(
                "agy settings.json",
                "partial",
                f"{problem}; your own deny and ask rules are not in --settings",
            )
        )

    merged = dict(doc)
    if has_rules:
        permissions = dict(cast("dict[str, object]", doc.get("permissions", {})))
        for action, ours in carried.items():
            if not ours:
                continue
            # The source agy reads this list from: a later ``--settings`` replaces the key.
            empty: dict[str, object] = {}
            source = next((s for s in reversed(sources) if action in _permissions_of(s)), empty)
            theirs = _strings(_permissions_of(source), action)
            permissions[action] = list(dict.fromkeys([*theirs, *ours]))
        merged["permissions"] = permissions
    if need_default_tool_permission and default_tool_permission is not None:
        merged["toolPermission"] = default_tool_permission

    settings_json = json.dumps(merged, separators=(",", ":"))
    return AgyPermissions(
        settings_json,
        extra_args,
        tuple(lines),
        unsandboxed=unsandboxed,
        cli_args=_build_cli_args(
            skip_permissions=skip_permissions,
            emit_mode_auto=emit_mode_auto,
            emit_sandbox=emit_sandbox,
            settings=settings_json,
        ),
    )


def agy_permission_report(spec: ResolvedLaunchSpec) -> EnforcementReport:
    """Build the complete permission report for one ``agy`` launch from its compiled permissions."""

    compiled = (
        spec.permissions
        if isinstance(spec, _HasAgyPermissions) and spec.permissions is not None
        else compile_agy_permissions(spec, Path.cwd())
    )
    reported = [
        *compiled.lines,
        meridian_tool_report(
            note="uses agy's user MCP config; interactive sessions also need the project hooks"
        ),
    ]
    return complete_report(spec.permission_policy, reported, harness="agy")
