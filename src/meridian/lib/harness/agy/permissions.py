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
from typing import cast

import frontmatter  # pyright: ignore[reportMissingTypeStubs]  # python-frontmatter ships no types.

from meridian.lib.core.permission_policy import (
    CONSTRAINED_SANDBOX_MODES,
    Allow,
    EnforcementReport,
    Hosts,
    PermissionPolicy,
    ReportLine,
    complete_report,
    network_policy_element,
    rule_element,
)
from meridian.lib.core.tools import ToolAction, ToolRule
from meridian.lib.harness.agy.state import user_settings_path
from meridian.lib.harness.agy.user_settings import agy_tool_hook_settings
from meridian.lib.harness.projections.tool_extension_policy import (
    ExtensionPolicy,
    native_rules_hook_policy,
)
from meridian.lib.harness.user_settings import user_settings_problem
from meridian.lib.launch.launch_types import ResolvedLaunchSpec
from meridian.lib.launch.permissions import meridian_tool_report

# ``agy`` ignores ``ask`` under ``--dangerously-skip-permissions`` or ``always-proceed``.
_ASK_IGNORED = "agy ignores ask rules under --dangerously-skip-permissions"
_ASK_IGNORED_ALWAYS_PROCEED = "agy ignores ask rules under toolPermission: always-proceed"
_ALWAYS_PROCEED = "always-proceed"
_SKIP_APPROVALS = frozenset({"never", "yolo"})


@dataclass(frozen=True)
class AgyPermissions:
    """What a launch passes to ``agy``: CLI flags, ``--settings``, extra args, and report lines."""

    settings: str | None
    extra_args: tuple[str, ...]
    lines: tuple[ReportLine, ...]
    unsandboxed: bool
    cli_args: tuple[str, ...]
    # The carried shell rules again, for the user-level PreToolUse hook (``user_settings.py``).
    tool_hook: ExtensionPolicy | None = None


class AgyLaunchSpec(ResolvedLaunchSpec):
    # The roots beyond the working directory the session may use (``SpawnParams``): the
    # command adds them with ``--add-dir``.
    workspace_roots: tuple[Path, ...] = ()
    # Resolved once at bind (``bind_agy_spec``); argv and the report need a bound spec.
    permissions: AgyPermissions | None = None
    # Bound decision: the native agent carries the profile, rather than the first
    # message (spawns) or the hook (interactive launches).
    custom_agent: bool = True
    # Bound for spawns: the native agent file as the conversation's system prompt has it,
    # empty when it has none (or may have another version).
    agent_instructions: str = ""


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

    text = source if inline else (cwd / Path(source).expanduser()).read_text("utf-8-sig")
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


def _default_tool_permission(policy: PermissionPolicy, *, interactive: bool) -> str | None:
    """The ``toolPermission`` Meridian sets when the person's ``--settings`` sets none.

    ``always-proceed`` is the only mode that turns the terminal sandbox off and still runs
    commands; ``proceed-in-sandbox`` keeps it on without prompts nobody headless can answer.
    """

    if policy.approval != "default" and (interactive or policy.approval != "auto"):
        return None
    wants_network = isinstance(policy.network, Allow) or bool(
        policy.network.allow - policy.network.deny
    )
    constrained = policy.sandbox in CONSTRAINED_SANDBOX_MODES
    if policy.sandbox == "danger-full-access" or (constrained and wants_network):
        return _ALWAYS_PROCEED
    if constrained and not interactive and policy.approval == "default":
        return "proceed-in-sandbox"
    return None


def _approval_line(
    policy: PermissionPolicy, *, unsandboxed: bool, user_set: bool
) -> ReportLine | None:
    element = f"approval: {policy.approval}"
    if policy.approval in _SKIP_APPROVALS:
        return ReportLine(element, "native", "--dangerously-skip-permissions")
    if policy.approval != "auto":
        return None
    if not unsandboxed:
        return ReportLine(element, "native", "--mode auto")
    return ReportLine(
        element,
        "unsupported",
        "your --settings sets toolPermission=always-proceed, which overrides --mode auto"
        if user_set
        else "agy --mode auto forces the offline terminal sandbox on; headless uses "
        "--settings toolPermission=always-proceed instead",
    )


def _sandbox_line(
    policy: PermissionPolicy,
    *,
    interactive: bool,
    default: str | None,
    tool_permission: object,
    user_set: bool,
    unreadable: bool,
) -> ReportLine | None:
    """What the launch does with ``sandbox``; ``default`` is what Meridian wanted to set."""

    if policy.sandbox == "default":
        return None
    element = f"sandbox: {policy.sandbox}"
    full_access = policy.sandbox == "danger-full-access"
    if policy.approval in _SKIP_APPROVALS:
        return ReportLine(
            element,
            "native" if full_access else "unsupported",
            "--dangerously-skip-permissions disables agy's terminal sandbox",
        )
    if tool_permission == _ALWAYS_PROCEED:
        if user_set:
            note = (
                "your --settings sets toolPermission=always-proceed, which disables "
                "agy's terminal sandbox and skips approval prompts"
            )
        elif full_access:
            note = (
                "--settings toolPermission=always-proceed disables agy's terminal sandbox "
                "and skips approval prompts"
            )
        else:
            wanted = "network: allow" if isinstance(policy.network, Allow) else "network allowlist"
            note = (
                f"agy's terminal sandbox blocks all shell network; {wanted} sets "
                "--settings toolPermission=always-proceed, which disables the terminal "
                "sandbox and skips approval prompts"
            )
        return ReportLine(element, "partial" if full_access else "unsupported", note)
    if not full_access:
        how = (
            "--sandbox with --settings toolPermission=proceed-in-sandbox confines shell commands "
            "and auto-proceeds inside the sandbox without prompts (deny rules hold)"
            if tool_permission == "proceed-in-sandbox"
            else "--sandbox confines shell commands"
        )
        return ReportLine(
            element,
            "partial",
            f"{how}; /tmp and the project remain writable; file tools and BypassSandbox commands "
            "agy approves run outside it"
            + ("" if interactive else "; Meridian write commands cannot reach ~/.meridian"),
        )
    if default is not None:
        note = (
            "cannot merge toolPermission=always-proceed into unreadable --settings; "
            "agy's default sandbox remains on"
            if unreadable
            else f"your --settings sets toolPermission={tool_permission}; "
            "agy's terminal sandbox stays on"
        )
    elif policy.approval == "auto":
        note = (
            "agy --mode auto requires the terminal sandbox; use approval: never or leave "
            "approval unset for full access"
        )
    else:
        note = "agy has no unsandboxed mode that keeps approval: confirm"
    return ReportLine(element, "unsupported", note)


def _network_line(policy: PermissionPolicy) -> ReportLine:
    """What the terminal sandbox does with ``network`` while it is on."""

    network = policy.network
    blocked = isinstance(network, Hosts) and not network.allow - network.deny
    return ReportLine(
        network_policy_element(network),
        "partial" if blocked else "unsupported",
        "agy's terminal sandbox blocks shell network by default; "
        + (
            "settings.json read_url rules can still allow domains"
            if blocked
            else "Meridian does not project network rules for agy"
        ),
    )


def _hook_checks(rule: ToolRule, *, interactive: bool) -> bool:
    """Whether the ``PreToolUse`` hook checks a carried rule too.

    An interactive ask stays agy's alone: a later hook's ``allow`` drops a plain ``ask``, and
    ``force_ask`` takes agy's "always allow" choices away.
    """

    return (
        rule.capability == "bash"
        and rule.pattern is not None
        and (rule.action == "deny" or (rule.action == "ask" and not interactive))
    )


def _attaches_to_server(args: tuple[str, ...]) -> bool:
    flags = (arg.lstrip("-").partition("=") for arg in args if arg.startswith("-"))
    return any(name == "server" and value != "false" for name, _, value in flags)


def rules_shared_server_unhooks(spec: ResolvedLaunchSpec) -> tuple[str, ...]:
    """The denied commands only agy's own rules hold because the person passed ``--server``.

    The server's hooks don't get the launch's environment, so ours does nothing there. A
    ``sharedServer`` setting needs no such care: the launch overrides it (``STANDALONE_ENV``).
    """

    if not _attaches_to_server(spec.extra_args):
        return ()
    return tuple(
        rule_element(rule)
        for rule in spec.permission_policy.rules
        if rule.covered_by is None
        and rule.native_permission
        and _hook_checks(rule, interactive=spec.interactive)
    )


def _merge_settings(
    doc: dict[str, object],
    carried: dict[str, list[str]],
    tool_permission: str | None,
    cwd: Path,
) -> tuple[str, ReportLine | None]:
    """The person's ``--settings`` with our rules and ``toolPermission`` added.

    ``settings.json`` is read only when rules are carried. The line names one that could not
    be read.
    """

    merged = dict(doc)
    problem: ReportLine | None = None
    if any(carried.values()):
        sources = [doc]
        stored = user_settings_path()
        try:
            sources.append(_read_settings(str(stored), inline=False, cwd=cwd))
        except FileNotFoundError:
            pass
        except (OSError, ValueError) as exc:
            problem = ReportLine(
                "agy settings.json",
                "partial",
                f"cannot read {stored}: {exc}; your own deny and ask rules are not in --settings",
            )
        permissions = dict(_permissions_of(doc))
        for action, ours in carried.items():
            if not ours:
                continue
            # The source agy reads this list from: a later ``--settings`` replaces the key.
            empty: dict[str, object] = {}
            source = next((s for s in sources if action in _permissions_of(s)), empty)
            theirs = _strings(_permissions_of(source), action)
            permissions[action] = list(dict.fromkeys([*theirs, *ours]))
        merged["permissions"] = permissions
    if tool_permission is not None:
        merged["toolPermission"] = tool_permission
    return json.dumps(merged, separators=(",", ":")), problem


def compile_agy_permissions(
    spec: ResolvedLaunchSpec, cwd: Path, *, agent_file_text: str | None = None
) -> AgyPermissions:
    """Resolve ``agy``'s sandbox, approval, network, and tool-rule projection in one pass.

    Returns the permission CLI flags, the single ``--settings`` value (``None`` when nothing
    needs one), the remaining ``extra_args``, whether ``agy``'s terminal sandbox is off, and
    the report lines for every policy element this module decides.
    """

    policy = spec.permission_policy
    given, extra_args = _split_settings_arg(spec.extra_args)
    doc: dict[str, object] = {}
    given_error: OSError | ValueError | None = None
    if given is not None:
        try:
            doc = _read_settings(given, inline=given.lstrip().startswith("{"), cwd=cwd)
        except (OSError, ValueError) as exc:
            given_error = exc

    # A toolPermission the person passed in --settings always wins over Meridian's default.
    default = _default_tool_permission(policy, interactive=spec.interactive)
    user_set = "toolPermission" in doc
    ours = default if given_error is None and not user_set else None
    tool_permission = doc["toolPermission"] if user_set else ours

    # Both turn the sandbox off whatever else is passed, ``--sandbox`` and ``--mode auto``
    # included, so neither of those is passed with them.
    skip_permissions = policy.approval in _SKIP_APPROVALS
    unsandboxed = skip_permissions or tool_permission == _ALWAYS_PROCEED
    flags: list[str] = []
    if skip_permissions:
        flags.append("--dangerously-skip-permissions")
    elif policy.approval == "auto" and not unsandboxed:
        flags += ["--mode", "auto"]
    if policy.sandbox in CONSTRAINED_SANDBOX_MODES and not unsandboxed:
        flags.append("--sandbox")

    decided = (
        _approval_line(policy, unsandboxed=unsandboxed, user_set=user_set),
        _sandbox_line(
            policy,
            interactive=spec.interactive,
            default=default,
            tool_permission=tool_permission,
            user_set=user_set,
            unreadable=given_error is not None,
        ),
        # Unsandboxed, complete_report's unrestricted default applies.
        None if unsandboxed else _network_line(policy),
    )
    lines = [line for line in decided if line is not None]

    carried: dict[str, list[str]] = {"deny": [], "ask": []}
    hooked: list[tuple[str, str, ToolAction]] = []
    unhooked = rules_shared_server_unhooks(spec)
    hook_note = "a PreToolUse hook also checks the command before another hook changes it"
    if unhooked or user_settings_problem(agy_tool_hook_settings()) is not None:
        hook_note = "only agy's own rules hold it, after your hooks have changed the command"
    for rule in policy.rules:
        permissions = list(rule.native_permission)
        if rule.covered_by is not None or rule.action == "allow" or not permissions:
            continue
        if rule.action == "ask" and unsandboxed and spec.interactive:
            note = _ASK_IGNORED if skip_permissions else _ASK_IGNORED_ALWAYS_PROCEED
            lines.append(ReportLine(rule_element(rule), "unsupported", note))
            continue
        action = "deny" if rule.action == "ask" and not spec.interactive else rule.action
        carried[action].extend(permissions)
        if given_error is not None:
            lines.append(
                ReportLine(rule_element(rule), "unsupported", "your --settings cannot be read")
            )
            continue
        checked = _hook_checks(rule, interactive=spec.interactive)
        if checked and rule.pattern is not None and not unhooked:
            hooked.append((f"bash({rule.pattern})", rule.pattern, rule.action))
        lines.append(
            ReportLine(
                rule_element(rule),
                "partial" if action != rule.action else "native",
                f"--settings permissions.{action}: {', '.join(permissions)}"
                + (f"; {hook_note}" if checked else "")
                + (
                    "; ask becomes deny headless so the turn can continue"
                    if action != rule.action
                    else ""
                ),
            )
        )
    if agent_file_text is not None:
        raw_tools: object = frontmatter.loads(agent_file_text).get("tools")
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

    has_rules = any(carried.values())
    settings = given
    if given_error is not None:
        omitted = [
            *(["the agent's rules"] if has_rules else []),
            *([f"toolPermission={default}"] if default is not None else []),
        ]
        if omitted:
            lines.append(
                ReportLine(
                    "agy --settings",
                    "partial",
                    f"cannot read {given}: {given_error}; passed as given, "
                    f"without {' or '.join(omitted)}",
                )
            )
    elif has_rules or ours is not None:
        settings, problem = _merge_settings(doc, carried, ours, cwd)
        if problem is not None:
            lines.append(problem)
    if (
        user_set
        and default is not None
        and tool_permission not in (default, _ALWAYS_PROCEED)
        and policy.sandbox in CONSTRAINED_SANDBOX_MODES  # full access says so on its own line
    ):
        kept = (
            "agy's terminal sandbox stays on"
            if default == _ALWAYS_PROCEED
            else f"Meridian did not set {default}"
        )
        lines.append(
            ReportLine(
                "agy --settings",
                "partial",
                f"your --settings sets toolPermission={tool_permission}; {kept}",
            )
        )

    if settings is not None:
        flags += ["--settings", settings]
    return AgyPermissions(
        settings,
        extra_args,
        tuple(lines),
        unsandboxed=unsandboxed,
        cli_args=tuple(flags),
        tool_hook=native_rules_hook_policy(hooked, interactive=spec.interactive),
    )


def agy_permission_report(spec: ResolvedLaunchSpec) -> EnforcementReport:
    """The complete permission report for one bound ``agy`` launch."""

    assert isinstance(spec, AgyLaunchSpec) and spec.permissions is not None
    reported = [
        *spec.permissions.lines,
        meridian_tool_report(
            note="uses agy's user MCP config; interactive sessions also need the project hooks"
        ),
    ]
    return complete_report(spec.permission_policy, reported, harness="agy")
