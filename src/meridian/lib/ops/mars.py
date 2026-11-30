from __future__ import annotations

import json
import logging
import subprocess
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, cast

from pydantic import BaseModel, ConfigDict

from meridian.lib.catalog.mars_cli import (
    MARS_AGENT_NOT_FOUND_CODES,
    MarsAgentNotFoundError,
    MarsLocation,
    MarsRoot,
    legacy_user_root,
    mars_content_args,
    mars_location,
    parse_mars_root,
)
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.mars_launch import mars_env, resolve_mars_executable

_logger = logging.getLogger(__name__)


class UpgradeAvailability(BaseModel):
    """Update availability summary for pinned Mars dependencies."""

    model_config = ConfigDict(frozen=True)

    within_constraint: tuple[str, ...] = ()
    beyond_constraint: tuple[str, ...] = ()

    @property
    def count(self) -> int:
        return len(self.within_constraint) + len(self.beyond_constraint)


class MarsRoute(BaseModel):
    """What an agent runs on, as ``mars agents list`` (``default``) and ``show`` (``selected``)
    report it. Fields Meridian does not read (``route_trace``) pass through to ``--json``."""

    model_config = ConfigDict(frozen=True, extra="allow")

    model: str | None = None
    # None for an alias a cold catalog cannot resolve.
    model_id: str | None = None
    harness: str | None = None
    effort: str | None = None
    # `{layer, path}`: the file that wrote the list's default.
    decided_by: dict[str, str | None] | None = None
    # The alias's guide to briefing the model, and its note.
    prompting: str | None = None
    note: str | None = None
    # Only when the list's default had no eligible route: the default `model` replaces.
    fell_back_from: str | None = None
    # Only when no route exists (`harness` is then None): Mars's words for why.
    error: str | None = None


class MarsReason(BaseModel):
    """Why an entry is not what it looks like. ``passed_over`` and its details pass through."""

    model_config = ConfigDict(frozen=True, extra="allow")

    code: str
    message: str


class MarsModelRow(MarsRoute):
    """One entry of an agent's model list, evaluated as ``-m <entry>`` would launch it."""

    role: str = ""
    when: str | None = None
    description: str | None = None
    runs: bool = True
    reason: MarsReason | None = None


class MarsAgentView(BaseModel):
    """``mars agents show NAME``: the route a spawn started now gets, and every list entry."""

    model_config = ConfigDict(frozen=True)

    name: str
    # A primary's route is the one `meridian -a` launches, not a spawn's.
    mode: Literal["primary", "subagent"] = "subagent"
    selected: MarsRoute
    models: tuple[MarsModelRow, ...]
    # Mars's stderr: notices such as a project list replacing the user's.
    warnings: tuple[str, ...] = ()


class MarsAgentEntry(BaseModel):
    """One Mars agent inventory entry with content-layer provenance."""

    model_config = ConfigDict(frozen=True)

    name: str
    scope: Literal["root", "fallback", "provided"] = "root"
    source_path: str | None = None
    description: str = ""
    mode: Literal["primary", "subagent"] = "subagent"
    # The profile's advisory `subagents:` list.
    subagents: tuple[str, ...] = ()
    model_invocable: bool = True
    # Harnesses the last sync installed the agent into natively.
    native_harnesses: tuple[str, ...] = ()
    # None from a Mars older than 0.42, which reports no route.
    default: MarsRoute | None = None

    def native_copy_on(self, harness: str) -> bool:
        """A caller on ``harness`` may use its own agent tool for this agent."""

        return harness in self.native_harnesses


def _is_head_constraint(value: object) -> bool:
    if not isinstance(value, str):
        return False
    return value.strip().upper() == "HEAD"


def check_upgrade_availability(project_root: Path | None = None) -> UpgradeAvailability | None:
    """Classify dependency upgrades from ``mars outdated --json``.

    Returns ``None`` when the check cannot be completed (missing binary, command
    failure, malformed JSON, timeout). HEAD-constrained rows are ignored because
    they track moving refs and would produce noisy perpetual updates. Up-to-date
    rows are ignored, and malformed or unchecked (``?``) rows are skipped.
    """

    executable = resolve_mars_executable()
    if executable is None:
        return None

    location = mars_location(project_root)
    try:
        result = subprocess.run(
            location.command(executable, "outdated", "--json"),
            cwd=location.cwd,
            check=False,
            capture_output=True,
            text=True,
            timeout=60,
            env=mars_env(),
        )
    except (FileNotFoundError, OSError, subprocess.TimeoutExpired):
        return None

    if result.returncode != 0:
        return None

    try:
        payload = json.loads(result.stdout)
    except (json.JSONDecodeError, ValueError):
        return None

    if not isinstance(payload, list):
        return None

    within_constraint: list[str] = []
    beyond_constraint: list[str] = []
    seen: set[str] = set()
    for row_obj in cast("list[object]", payload):
        if not isinstance(row_obj, dict):
            continue
        row = cast("dict[str, object]", row_obj)
        source = row.get("source")
        if not isinstance(source, str):
            continue
        normalized_source = source.strip()
        if not normalized_source:
            continue
        if _is_head_constraint(row.get("constraint")):
            continue

        locked = row.get("locked")
        updateable = row.get("updateable")
        latest = row.get("latest")
        if (
            not isinstance(locked, str)
            or not isinstance(updateable, str)
            or not isinstance(latest, str)
        ):
            continue
        locked_s = locked.strip()
        updateable_s = updateable.strip()
        latest_s = latest.strip()
        if not locked_s or not updateable_s or not latest_s:
            continue
        # Mars prints "?" for versions it did not check (overridden or
        # plugin-selected dependency, or version listing failed) and "-" for no lock.
        if "?" in (updateable_s, latest_s) or locked_s == "-":
            continue
        if normalized_source in seen:
            continue
        if locked_s != updateable_s:
            seen.add(normalized_source)
            within_constraint.append(normalized_source)
            continue
        # Intentionally use normalized string equality, not semver ordering.
        # Rare lockfiles manually moved ahead of upstream may emit a noisy hint.
        if locked_s != latest_s:
            seen.add(normalized_source)
            beyond_constraint.append(normalized_source)

    return UpgradeAvailability(
        within_constraint=tuple(within_constraint),
        beyond_constraint=tuple(beyond_constraint),
    )


def _entry_scope(value: object) -> Literal["root", "fallback", "provided"]:
    if value == "fallback":
        return "fallback"
    if value == "provided":
        return "provided"
    return "root"


def _mars_agent_row(
    project_root: Path,
    name: str,
    exclude_harnesses: Sequence[str] = (),
) -> tuple[dict[str, object], tuple[str, ...]]:
    """``mars agents show NAME --json`` for the profile Mars resolves, with Mars's warnings.

    Raises ``MarsAgentNotFoundError`` when no content layer has it, with Mars's message, and
    ``ValueError`` when Mars cannot answer.
    """

    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError("mars agents show failed: mars is not installed")
    location = mars_location(project_root)
    try:
        result = _run_agents_command(executable, location, ("show", name), exclude_harnesses)
    except (FileNotFoundError, OSError, subprocess.TimeoutExpired) as exc:
        raise ValueError(f"mars agents show failed: {exc}") from exc
    try:
        payload = json.loads(result.stdout)
    except (json.JSONDecodeError, ValueError):
        payload = None
    row = cast("dict[str, object]", payload) if isinstance(payload, dict) else {}
    error = row.get("error")
    if isinstance(error, dict):
        error_row = cast("dict[str, object]", error)
        message = str(error_row.get("message") or f"agent `{name}` not found")
        code = str(error_row.get("code"))
        if code in MARS_AGENT_NOT_FOUND_CODES:
            raise MarsAgentNotFoundError(code, message, project=project_root)
        raise ValueError(f"mars agents show failed: {message}")
    source_path = row.get("source_path")
    if result.returncode != 0 or not isinstance(source_path, str) or not source_path.strip():
        detail = (result.stderr or "").strip() or f"exit code {result.returncode}"
        raise ValueError(f"mars agents show failed: {detail}")
    return row, _stderr_warnings(result)


def _run_agents_command(
    executable: str,
    location: MarsLocation,
    subcommand: tuple[str, ...],
    exclude_harnesses: Sequence[str],
) -> subprocess.CompletedProcess[str]:
    """Run ``mars agents <subcommand> --json`` with *exclude_harnesses* ruled out of its routes.

    A Mars older than 0.42 rejects ``--exclude-harness`` here; it is run again without, and
    reports no routes. Drop the retry when the pinned Mars is 0.42.
    """

    def run(flags: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            location.command(
                executable, "agents", *subcommand, "--json", *flags, *mars_content_args()
            ),
            cwd=location.cwd,
            check=False,
            capture_output=True,
            text=True,
            timeout=60,
            env=mars_env(),
        )

    exclude = [arg for harness in exclude_harnesses for arg in ("--exclude-harness", harness)]
    result = run(exclude)
    if exclude and result.returncode != 0 and "--exclude-harness" in (result.stderr or ""):
        result = run([])
    return result


def _stderr_warnings(result: subprocess.CompletedProcess[str]) -> tuple[str, ...]:
    """Mars's warnings (a project list replacing the user's) from a call that succeeded.

    The caller decides who sees them: a launch reads the inventory on every run and shows none.
    """

    if result.returncode != 0:
        return ()
    lines = (
        line.strip().removeprefix("warning:").strip() for line in (result.stderr or "").splitlines()
    )
    return tuple(line for line in lines if line)


def mars_resolve_agent(project_root: Path, name: str) -> Path:
    """The profile file Mars resolves for agent *name*, the one a launch bundle reads."""

    return Path(cast("str", _mars_agent_row(project_root, name)[0]["source_path"]))


def mars_agent_view(
    project_root: Path,
    name: str,
    exclude_harnesses: Sequence[str] = (),
) -> MarsAgentView:
    """What agent *name* runs on and what else it could, evaluated as a launch would.

    Raises ``ValueError`` when Mars is too old to report routes, besides the errors of
    ``mars_resolve_agent``.
    """

    row, warnings = _mars_agent_row(project_root, name, exclude_harnesses)
    if exclude_harnesses and row.get("mode") == "primary":
        # `meridian -a` runs a primary without a spawn's exclusions.
        row, warnings = _mars_agent_row(project_root, name)
    if not isinstance(row.get("selected"), dict) or not isinstance(row.get("models"), list):
        raise ValueError(
            "this Mars is too old to show what an agent runs on: it needs 0.42 or later. "
            "Upgrade Meridian (for uv tools: uv tool upgrade meridian-cli); it prefers its "
            "bundled Mars over PATH."
        )
    return MarsAgentView.model_validate(
        {
            "name": row.get("name", name),
            "mode": "primary" if row.get("mode") == "primary" else "subagent",
            "selected": row["selected"],
            "models": row["models"],
            "warnings": warnings,
        }
    )


class MarsAgentInventory(BaseModel):
    """``mars agents list``: every agent the lookup layers hold, and the root Mars chose."""

    model_config = ConfigDict(frozen=True)

    root: MarsRoot
    agents: tuple[MarsAgentEntry, ...]
    # Mars's stderr; only `spawn subagents` shows it.
    warnings: tuple[str, ...] = ()

    def installs_natively(self, harness: str) -> bool:
        """Whether the last sync installed at least one agent natively into ``harness``."""

        return any(harness in agent.native_harnesses for agent in self.agents)


def _list_payload(
    executable: str,
    location: MarsLocation,
    exclude_harnesses: Sequence[str],
) -> tuple[dict[str, object], tuple[str, ...]]:
    """``mars agents list --json``'s object and Mars's warnings; ``ValueError`` when it fails."""

    try:
        result = _run_agents_command(executable, location, ("list",), exclude_harnesses)
    except (FileNotFoundError, OSError, subprocess.TimeoutExpired) as exc:
        raise ValueError(f"mars agents list failed: {exc}") from exc
    try:
        payload: object = json.loads(result.stdout)
    except (json.JSONDecodeError, ValueError) as exc:
        if result.returncode == 0:
            raise ValueError(f"mars agents list returned malformed JSON: {exc}") from exc
        payload = None
    if result.returncode != 0:
        # Under --json, Mars prints its error as `{"error": {"message": ...}}` on stdout.
        error = (
            cast("dict[str, object]", payload).get("error") if isinstance(payload, dict) else None
        )
        message = (
            cast("dict[str, object]", error).get("message") if isinstance(error, dict) else None
        )
        detail = (
            message
            if isinstance(message, str) and message.strip()
            else (result.stderr or "").strip() or f"exit code {result.returncode}"
        )
        raise ValueError(f"mars agents list failed: {detail}")
    if not isinstance(payload, dict) or not isinstance(
        cast("dict[str, object]", payload).get("agents"), list
    ):
        raise ValueError("mars agents list returned no `agents` array")
    return cast("dict[str, object]", payload), _stderr_warnings(result)


def mars_agent_inventory(
    project_root: Path | None,
    exclude_harnesses: Sequence[str] = (),
) -> MarsAgentInventory:
    """List every agent profile via ``mars agents list``, each with the route a launch
    would pick (``default``) with *exclude_harnesses* ruled out.

    A primary agent keeps the route it has without the exclusions: ``meridian -a`` applies none.

    Raises ``ValueError`` when Mars cannot answer: the listing is the caller's whole
    result, so an empty answer would be a wrong one.
    """

    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError("mars agents list failed: mars is not installed")
    location = mars_location(project_root)
    payload, warnings = _list_payload(executable, location, exclude_harnesses)
    primary_defaults: dict[str, object] = {}
    has_primary = any(
        isinstance(row, dict) and cast("dict[str, object]", row).get("mode") == "primary"
        for row in cast("list[object]", payload["agents"])
    )
    if exclude_harnesses and has_primary:
        unrestricted, _ = _list_payload(executable, location, ())
        for row_obj in cast("list[object]", unrestricted["agents"]):
            if isinstance(row_obj, dict):
                row = cast("dict[str, object]", row_obj)
                if row.get("mode") == "primary":
                    primary_defaults[str(row.get("name"))] = row.get("default")
    entries: list[MarsAgentEntry] = []
    seen: set[str] = set()
    for row_obj in cast("list[object]", payload["agents"]):
        if not isinstance(row_obj, dict):
            continue
        row = cast("dict[str, object]", row_obj)
        name = row.get("name")
        if not isinstance(name, str) or not name.strip() or name.strip() in seen:
            continue
        normalized = name.strip()
        seen.add(normalized)
        source_path = row.get("source_path")
        description = row.get("description")
        default = primary_defaults.get(normalized, row.get("default"))
        entries.append(
            MarsAgentEntry(
                name=normalized,
                scope=_entry_scope(row.get("scope")),
                source_path=source_path.strip()
                if isinstance(source_path, str) and source_path.strip()
                else None,
                description=description.strip() if isinstance(description, str) else "",
                mode="primary" if row.get("mode") == "primary" else "subagent",
                subagents=_string_tuple(row.get("subagents")),
                model_invocable=row.get("model-invocable") is not False,
                native_harnesses=_string_tuple(row.get("native-harnesses")),
                default=MarsRoute.model_validate(default) if isinstance(default, dict) else None,
            )
        )
    root = parse_mars_root(cast("object", payload))
    if root is None:
        raise ValueError("mars agents list reported no `root`")
    return MarsAgentInventory(
        root=root,
        agents=tuple(sorted(entries, key=lambda entry: entry.name)),
        warnings=warnings,
    )


def try_mars_agent_inventory(project_root: Path | None) -> MarsAgentInventory | None:
    """``mars_agent_inventory`` for a launch, which goes on without it when Mars cannot answer."""

    try:
        return mars_agent_inventory(project_root)
    except ValueError:
        _logger.debug("mars agents list unavailable", exc_info=True)
        return None


@dataclass(frozen=True)
class MarsRootReport:
    """What ``meridian config``, ``context`` and ``doctor`` report about Mars here."""

    root: MarsRoot | None
    # ``~/.meridian/mars`` while lookups still read it as ``--fallback-root``.
    fallback: Path | None
    # Why Mars could not say which root it uses (no binary, or Mars's own error); None with a root.
    error: str | None = None

    @property
    def fallback_label(self) -> Literal["active", "n/a"]:
        return "n/a" if self.fallback is None else "active"

    @property
    def user_root(self) -> Path | None:
        """The fallback beneath a project; None at the user level ("same as primary")."""

        return None if self.root is not None and self.root.kind == "user" else self.fallback


def mars_root_report(project_root: Path | None) -> MarsRootReport:
    fallback = legacy_user_root()
    try:
        inventory = mars_agent_inventory(project_root)
    except ValueError as exc:
        return MarsRootReport(root=None, fallback=fallback, error=str(exc))
    return MarsRootReport(root=inventory.root, fallback=fallback)


def _string_tuple(value: object) -> tuple[str, ...]:
    if not isinstance(value, list):
        return ()
    return tuple(item.strip() for item in cast("list[object]", value) if isinstance(item, str))


def format_upgrade_availability(
    availability: UpgradeAvailability,
    *,
    project: Path,
    style: Literal["hint", "warning"] = "hint",
) -> tuple[str, ...]:

    lines: list[str] = []
    with_prefix = style == "hint"
    if availability.within_constraint:
        within_count = len(availability.within_constraint)
        within_noun = "update" if within_count == 1 else "updates"
        within_deps = ", ".join(availability.within_constraint)
        if with_prefix:
            prefix = "hint: " if not lines else "      "
        else:
            prefix = "" if not lines else "      "
        lines.append(
            f"{prefix}{within_count} {within_noun} available within your pinned "
            f"constraint: {within_deps}."
        )
        upgrade = command_for_reader("meridian mars upgrade", project=project)
        lines.append(f"      Run `{upgrade}` to apply.")
    if availability.beyond_constraint:
        beyond_count = len(availability.beyond_constraint)
        beyond_noun = "version" if beyond_count == 1 else "versions"
        beyond_deps = ", ".join(availability.beyond_constraint)
        if with_prefix:
            prefix = "hint: " if not lines else "      "
        else:
            prefix = "" if not lines else "      "
        lines.append(
            f"{prefix}{beyond_count} newer {beyond_noun} available beyond your pinned "
            f"constraint: {beyond_deps}."
        )
        sync = command_for_reader("meridian mars sync", project=project)
        lines.append(f"      Edit mars.toml to bump the version, then run `{sync}`.")
    return tuple(lines)


__all__ = [
    "MarsAgentEntry",
    "MarsAgentInventory",
    "MarsAgentView",
    "MarsModelRow",
    "MarsReason",
    "MarsRootReport",
    "MarsRoute",
    "UpgradeAvailability",
    "check_upgrade_availability",
    "format_upgrade_availability",
    "mars_agent_inventory",
    "mars_agent_view",
    "mars_resolve_agent",
    "mars_root_report",
    "try_mars_agent_inventory",
]
