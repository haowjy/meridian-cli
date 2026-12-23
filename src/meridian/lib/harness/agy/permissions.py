"""The agent's scoped tool rules as ``agy`` permissions, passed inline with ``--settings``.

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

from meridian.lib.core.permission_policy import Allow, ReportLine, rule_element
from meridian.lib.harness.agy.state import user_settings_path
from meridian.lib.launch.launch_types import ResolvedLaunchSpec

# ``agy`` ignores ``ask`` under ``--dangerously-skip-permissions`` (approval ``never``).
_ASK_IGNORED = "agy ignores ask rules under --dangerously-skip-permissions"
_ASK_IGNORED_ALWAYS_PROCEED = "agy ignores ask rules under toolPermission: always-proceed"
_FULL_ACCESS = "sandbox: danger-full-access"


@dataclass(frozen=True)
class AgyPermissions:
    """What a launch passes to ``agy``: one ``--settings`` value and the arguments around it."""

    settings: str | None
    extra_args: tuple[str, ...]
    lines: tuple[ReportLine, ...]
    unsandboxed: bool = False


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


def compile_agy_permissions(
    spec: ResolvedLaunchSpec, cwd: Path, *, agent_file: Path | None = None
) -> AgyPermissions:
    """The one ``--settings`` value (``None`` when nothing needs one), the other extra args and
    report lines.

    The lines name each carried rule, a rule ``approval: never`` or ``toolPermission:
    always-proceed`` leaves out, ``sandbox: danger-full-access`` or ``network: allow``
    unsandboxing under ``approval: default``,
    and a settings source of the person's that could not be merged (their ``--settings``
    stays as they gave it, and ``settings.json`` is left out of ours).
    """

    policy = spec.permission_policy
    unsandbox_for_full_access = (
        policy.sandbox == "danger-full-access" and policy.approval == "default"
    )
    unsandbox_for_network = (
        policy.sandbox in {"workspace-write", "read-only"}
        and isinstance(policy.network, Allow)
        and policy.approval == "default"
    )
    unsandbox_via_always_proceed = unsandbox_for_full_access or unsandbox_for_network
    given, extra_args = _split_settings_arg(spec.extra_args)
    doc: dict[str, object] = {}
    given_error: OSError | ValueError | None = None
    if given is not None:
        try:
            doc = _read_settings(given, inline=given.lstrip().startswith("{"), cwd=cwd)
        except (OSError, ValueError) as exc:
            given_error = exc
    # A toolPermission the person passed in --settings is theirs to keep.
    tool_permission = doc.get("toolPermission", "always-proceed")
    unsandboxed = (
        unsandbox_via_always_proceed and given_error is None and tool_permission == "always-proceed"
    )
    ask_ignored = policy.approval == "never" or unsandboxed
    carried: dict[str, list[str]] = {"deny": [], "ask": []}
    lines: list[ReportLine] = []
    for rule in policy.rules:
        permissions = list(rule.native_permission)
        if rule.covered_by is not None or rule.action == "allow" or not permissions:
            continue
        if rule.action == "ask" and ask_ignored and spec.interactive:
            note = _ASK_IGNORED_ALWAYS_PROCEED if unsandboxed else _ASK_IGNORED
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
    has_rules = any(carried.values())
    if not has_rules and not unsandbox_via_always_proceed:
        return AgyPermissions(given, extra_args, tuple(lines))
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
    if given_error is not None:
        if has_rules and unsandbox_via_always_proceed:
            omitted = "without the agent's rules or toolPermission=always-proceed"
        elif has_rules:
            omitted = "without the agent's rules"
        else:
            omitted = "without toolPermission=always-proceed"
        lines.append(
            ReportLine(
                "agy --settings",
                "partial",
                f"cannot read {given}: {given_error}; passed as given, {omitted}",
            )
        )
        if unsandbox_for_full_access:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "unsupported",
                    "cannot merge toolPermission=always-proceed into unreadable --settings; "
                    "agy's default sandbox remains on",
                )
            )
        return AgyPermissions(given, extra_args, tuple(lines))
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
    if unsandbox_via_always_proceed:
        merged["toolPermission"] = tool_permission
        if unsandbox_for_full_access:
            lines.append(
                ReportLine(
                    _FULL_ACCESS,
                    "partial",
                    "--settings toolPermission=always-proceed disables agy's terminal sandbox "
                    "and skips approval prompts",
                )
                if unsandboxed
                else ReportLine(
                    _FULL_ACCESS,
                    "unsupported",
                    f"your --settings sets toolPermission={tool_permission}; "
                    "agy's terminal sandbox stays on",
                )
            )
        elif unsandboxed:
            lines.append(
                ReportLine(
                    f"sandbox: {policy.sandbox}",
                    "unsupported",
                    "agy's terminal sandbox blocks all shell network; network: allow sets "
                    "--settings toolPermission=always-proceed, which disables the terminal "
                    "sandbox and skips approval prompts",
                )
            )
        else:
            lines.append(
                ReportLine(
                    "agy --settings",
                    "partial",
                    f"your --settings sets toolPermission={tool_permission}; "
                    "agy's terminal sandbox stays on",
                )
            )
    return AgyPermissions(
        json.dumps(merged, separators=(",", ":")),
        extra_args,
        tuple(lines),
        unsandboxed=unsandboxed,
    )
