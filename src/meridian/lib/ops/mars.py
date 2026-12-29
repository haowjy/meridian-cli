from __future__ import annotations

import io
import json
import logging
import subprocess
import sys
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, cast

from pydantic import BaseModel, ConfigDict, ValidationError

from meridian.lib.catalog.agent import AgentProfile, parse_agent_profile
from meridian.lib.catalog.mars_cli import (
    MARS_AGENT_NOT_FOUND_CODE,
    MARS_UPGRADE_HINT,
    MarsAgentNotFoundError,
    MarsLocation,
    MarsRoot,
    MarsTooOldError,
    host_sync_needed,
    is_project_not_found,
    mars_content_args,
    mars_location,
    mars_unknown_flag,
    parse_mars_root,
    require_mars_version,
)
from meridian.lib.config.loader import load_config
from meridian.lib.config.project_root import resolve_project_root_resolution
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.mars_launch import MARS_NOT_FOUND, mars_env, resolve_mars_executable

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
    # Only when the list's default was replaced: the default `model` replaces.
    fell_back_from: str | None = None
    # Why the default was replaced: "no_route", "model_disabled" or "cross_family_lab".
    fell_back_reason: str | None = None
    # With "model_disabled": the `disabled-models` entry and the file it is in.
    fell_back_message: str | None = None
    # Only when no route exists (`harness` is then None): Mars's words for why.
    error: str | None = None


class MarsReason(BaseModel):
    """Why an entry is not what it looks like: routing's reason code and Mars's words for it."""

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


class MarsAgentEntry(BaseModel):
    """One Mars agent inventory entry with content-layer provenance."""

    model_config = ConfigDict(frozen=True)

    name: str
    scope: Literal["root", "fallback", "provided"] = "root"
    source_path: str | None = None
    description: str = ""
    mode: Literal["primary", "subagent"] = "subagent"
    # The agents it is offered, with the config layers' `[agents.<name>] subagents` applied.
    subagents: tuple[str, ...] = ()
    model_invocable: bool = True
    # Harnesses the last sync installed the agent into natively.
    native_harnesses: tuple[str, ...] = ()
    default: MarsRoute | None = None
    # Every entry of the agent's model list, from the same walk as `default`.
    models: tuple[MarsModelRow, ...] = ()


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
    *,
    spawner_model: str | None = None,
) -> tuple[dict[str, object], tuple[str, ...]]:
    """``mars agents show NAME --json`` for the profile Mars resolves, with Mars's warnings.

    Raises ``MarsAgentNotFoundError`` when no content layer has it, with Mars's message, and
    ``ValueError`` when Mars cannot answer.
    """

    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError("mars agents show failed: mars is not installed")
    require_mars_version(executable)
    location = mars_location(project_root)
    try:
        result = _run_agents_command(
            executable,
            location,
            _content_args(project_root),
            ("show", name),
            exclude_harnesses,
            spawner_model=spawner_model,
        )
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
        if error_row.get("code") == MARS_AGENT_NOT_FOUND_CODE:
            raise MarsAgentNotFoundError(
                message, project=project_root, warnings=_json_warnings(row)
            )
        raise ValueError(f"mars agents show failed: {message}")
    source_path = row.get("source_path")
    if result.returncode != 0 or not isinstance(source_path, str) or not source_path.strip():
        detail = (result.stderr or "").strip() or f"exit code {result.returncode}"
        if (unknown_flag := mars_unknown_flag(detail)) is not None:
            raise ValueError(
                f"The installed Mars does not accept {unknown_flag}. {MARS_UPGRADE_HINT}"
            )
        raise ValueError(f"mars agents show failed: {detail}")
    return row, _json_warnings(row)


def _content_args(project_root: Path | None) -> tuple[str, ...]:
    """Meridian's bundle for a lookup, minus what this project's ``spawn.builtin_agents`` drops.

    A malformed config raises ``ValueError``, which callers already treat as Mars not answering.
    """

    config = load_config(resolve_project_root_resolution(project_root).project_root)
    return mars_content_args(builtin_agents=config.builtin_agents)


def _run_agents_command(
    executable: str,
    location: MarsLocation,
    content: tuple[str, ...],
    subcommand: tuple[str, ...],
    exclude_harnesses: Sequence[str],
    *,
    spawner_model: str | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run ``mars agents <subcommand> --json`` with *exclude_harnesses* and *spawner_model*."""

    exclude = [arg for harness in exclude_harnesses for arg in ("--exclude-harness", harness)]
    spawner = ("--spawner-model", spawner_model) if spawner_model else ()
    return subprocess.run(
        location.command(executable, "agents", *subcommand, "--json", *exclude, *spawner, *content),
        cwd=location.cwd,
        check=False,
        capture_output=True,
        text=True,
        timeout=60,
        env=mars_env(),
    )


def _json_warnings(payload: dict[str, object]) -> tuple[str, ...]:
    """Mars's ``warnings`` array (a broken agent file, a project list replacing the user's).

    The caller decides who sees them: a launch reads the inventory on every run and shows none.
    """

    return tuple(line.strip() for line in _string_tuple(payload.get("warnings")) if line.strip())


@dataclass(frozen=True)
class MarsAgentView:
    """``mars agents show NAME``'s row, Mars's warnings, and (for a primary agent queried
    with spawn options) what a spawn from this session would select."""

    row: dict[str, object]
    warnings: tuple[str, ...] = ()
    spawn_selected: MarsRoute | None = None

    @property
    def profile(self) -> AgentProfile:
        """The agent's profile, as a launch bundle for it would give."""

        return parse_agent_profile(
            Path(cast("str", self.row["source_path"])),
            subagents=_string_tuple(self.row.get("subagents")),
        )


def mars_agent_view(
    project_root: Path,
    name: str,
    exclude_harnesses: Sequence[str] = (),
    *,
    spawner_model: str | None = None,
) -> MarsAgentView:
    """``mars agents show NAME``'s row, what agent *name* runs on and what else it could,
    evaluated as a launch would, with Mars's warnings.

    Raises what ``_mars_agent_row`` raises.
    """

    row, warnings = _mars_agent_row(
        project_root, name, exclude_harnesses, spawner_model=spawner_model
    )
    spawn_selected: MarsRoute | None = None
    if (exclude_harnesses or spawner_model) and row.get("mode") == "primary":
        # `meridian -a` runs a primary without a spawn's exclusions or spawner model; keep the
        # first query's selection so the view can say when a spawn from this session differs.
        selected_raw = row.get("selected")
        if isinstance(selected_raw, dict):
            spawn_selected = MarsRoute.model_validate(selected_raw)
        row, warnings = _mars_agent_row(project_root, name)
    return MarsAgentView(row=row, warnings=warnings, spawn_selected=spawn_selected)


class MarsAgentInventory(BaseModel):
    """``mars agents list``: every agent the lookup layers hold, and the root Mars chose."""

    model_config = ConfigDict(frozen=True)

    root: MarsRoot
    agents: tuple[MarsAgentEntry, ...]
    # Mars's `warnings`; only `spawn subagents` shows them.
    warnings: tuple[str, ...] = ()
    # Why the sync a launch ran before this listing failed; the launch shows it.
    sync_error: str | None = None
    # What that sync left out because another item has its name; the launch shows it.
    sync_left_out: tuple[str, ...] = ()

    def installs_natively(self, harness: str) -> bool:
        """Whether the last sync installed at least one agent natively into ``harness``."""

        return any(harness in agent.native_harnesses for agent in self.agents)


def _list_payload(
    executable: str,
    location: MarsLocation,
    content: tuple[str, ...],
    exclude_harnesses: Sequence[str],
    *,
    spawner_model: str | None = None,
) -> tuple[dict[str, object], tuple[str, ...]]:
    """``mars agents list --json``'s object and Mars's warnings; ``ValueError`` when it fails."""

    try:
        result = _run_agents_command(
            executable,
            location,
            content,
            ("list",),
            exclude_harnesses,
            spawner_model=spawner_model,
        )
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
        if (unknown_flag := mars_unknown_flag(detail)) is not None:
            raise ValueError(
                f"The installed Mars does not accept {unknown_flag}. {MARS_UPGRADE_HINT}"
            )
        raise ValueError(f"mars agents list failed: {detail}")
    if not isinstance(payload, dict) or not isinstance(
        cast("dict[str, object]", payload).get("agents"), list
    ):
        raise ValueError("mars agents list returned no `agents` array")
    return cast("dict[str, object]", payload), _json_warnings(cast("dict[str, object]", payload))


def mars_agent_inventory(
    project_root: Path | None,
    exclude_harnesses: Sequence[str] = (),
    *,
    spawner_model: str | None = None,
) -> MarsAgentInventory:
    """List every agent profile via ``mars agents list``, each with the route a launch
    would pick (``default``) with *exclude_harnesses* ruled out and *spawner_model* applied.

    A primary agent keeps the route it has without the exclusions or spawner model:
    ``meridian -a`` applies neither.

    Raises ``ValueError`` when Mars cannot answer: the listing is the caller's whole
    result, so an empty answer would be a wrong one.
    """

    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError("mars agents list failed: mars is not installed")
    require_mars_version(executable)
    location = mars_location(project_root)
    content = _content_args(project_root)
    payload, warnings = _list_payload(
        executable, location, content, exclude_harnesses, spawner_model=spawner_model
    )
    # A primary's whole row from the listing without exclusions or spawner model, so its
    # `default` and `models` come from one walk.
    primary_rows: dict[str, dict[str, object]] = {}
    has_primary = any(
        isinstance(row, dict) and cast("dict[str, object]", row).get("mode") == "primary"
        for row in cast("list[object]", payload["agents"])
    )
    if (exclude_harnesses or spawner_model) and has_primary:
        unrestricted, _ = _list_payload(executable, location, content, ())
        for row_obj in cast("list[object]", unrestricted["agents"]):
            if isinstance(row_obj, dict):
                row = cast("dict[str, object]", row_obj)
                name = row.get("name")
                if row.get("mode") == "primary" and isinstance(name, str):
                    primary_rows[name.strip()] = row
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
        routed = primary_rows.get(normalized, row)
        default = routed.get("default")
        models = routed.get("models")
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
                models=tuple(
                    MarsModelRow.model_validate(model)
                    for model in cast("list[object]", models)
                    if isinstance(model, dict)
                )
                if isinstance(models, list)
                else (),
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


@dataclass(frozen=True)
class MarsSyncOutcome:
    """Result of an automatic ``meridian mars sync`` run.

    ``ran`` is False when no Mars project encloses the directory (nothing to sync).
    """

    command: str
    ran: bool
    error: str | None = None
    # Mars's warnings for items another item's name kept out. Mars prints these only when they
    # change, so dropping them here would lose them; it repeats its other warnings.
    left_out: tuple[str, ...] = ()


def _diagnostics(payload: object) -> list[dict[str, object]]:
    if not isinstance(payload, dict):
        return []
    diagnostics = cast("dict[str, object]", payload).get("diagnostics")
    if not isinstance(diagnostics, list):
        return []
    return [
        cast("dict[str, object]", item)
        for item in cast("list[object]", diagnostics)
        if isinstance(item, dict)
    ]


def _left_out_warnings(payload: object) -> tuple[str, ...]:
    return tuple(
        str(row.get("message"))
        for row in _diagnostics(payload)
        if row.get("code") == "provided-shadowed" and row.get("level") == "warning"
    )


def _sync_failure(payload: object) -> str:
    """What a failed ``mars sync --json`` says went wrong, or "" when it says nothing."""

    # A sync that ran but could not write or remove a file exits 3 with `"ok": false` and names
    # each path in an error-level diagnostic, not in `error`.
    failures = [
        str(row.get("message")) for row in _diagnostics(payload) if row.get("level") == "error"
    ]
    error = cast("dict[str, object]", payload).get("error") if isinstance(payload, dict) else None
    message = cast("dict[str, object]", error).get("message") if isinstance(error, dict) else None
    return message if isinstance(message, str) else "; ".join(failures)


def sync_mars_project(project_root: Path) -> MarsSyncOutcome:
    """Run ``meridian mars sync`` against *project_root* through the passthrough.

    Used whenever Meridian syncs a project automatically (config change on a sync key,
    or a launch whose ``.mars/machine.lock`` host row is missing or stale).
    """

    from meridian.cli.mars_passthrough import execute_mars_passthrough, parse_mars_passthrough

    command = command_for_reader("meridian mars sync", project=project_root)
    executable = resolve_mars_executable()
    if executable is None:
        return MarsSyncOutcome(command=command, ran=True, error=MARS_NOT_FOUND)
    request = parse_mars_passthrough(
        ["--root", project_root.as_posix(), "sync"], executable=executable, output_format="json"
    )
    print(f"Syncing Mars packages in {project_root}...", file=sys.stderr, flush=True)
    # The passthrough reports its own refusals and a missing binary on stderr, then exits.
    refusal = io.StringIO()
    try:
        result = execute_mars_passthrough(request, stderr=refusal)
    except SystemExit:
        detail = refusal.getvalue().strip().removeprefix("error: ")
        return MarsSyncOutcome(command=command, ran=True, error=detail or "Mars did not run")
    try:
        payload: object = json.loads(result.stdout_text)
    except ValueError:
        payload = None
    if result.returncode == 0:
        return MarsSyncOutcome(command=command, ran=True, left_out=_left_out_warnings(payload))
    if is_project_not_found(payload):
        return MarsSyncOutcome(command=command, ran=False)
    detail = _sync_failure(payload) or result.stderr_text.strip()
    return MarsSyncOutcome(
        command=command, ran=True, error=detail or f"exit code {result.returncode}"
    )


class PackageAgent(BaseModel):
    """The agent a project's packages say to start in, and the package that says it."""

    model_config = ConfigDict(frozen=True)

    agent: str
    source: str


class _PackageAgentReport(BaseModel):
    root: MarsRoot
    primary: PackageAgent | None = None


def mars_package_agent(project_root: Path) -> PackageAgent | Literal["sync-pending"] | None:
    """What ``mars list --json`` reports as ``primary``, which the last sync worked out.

    None when no package names one, no Mars project encloses *project_root*, or Mars cannot
    answer. ``sync-pending`` when a launch here would sync first and could find one.
    """

    executable = resolve_mars_executable()
    if executable is None:
        return None
    location = mars_location(project_root)
    try:
        result = subprocess.run(
            # `primary` is there whatever the kind; hooks are the shortest list.
            location.command(executable, "list", "--json", "--kind", "hooks"),
            cwd=location.cwd,
            check=False,
            capture_output=True,
            text=True,
            timeout=60,
            env=mars_env(),
        )
        report = _PackageAgentReport.model_validate_json(result.stdout)
    except (OSError, subprocess.TimeoutExpired, ValidationError):
        _logger.debug("mars list unavailable", exc_info=True)
        return None
    if report.root.kind != "project":
        return None
    if report.primary is None and _launch_syncs(report.root):
        return "sync-pending"
    return report.primary


def _launch_syncs(root: MarsRoot) -> bool:
    """Whether a launch in this project syncs first: its ``.mars/machine.lock`` is missing or
    from another build."""

    try:
        # The config the sync reads (that of the Mars root it runs at), not this project's:
        # a mismatch would sync on every launch without ever matching.
        config = load_config(root.path)
        return host_sync_needed(root, builtin_agents=config.builtin_agents)
    except ValueError:
        return False


def try_mars_agent_inventory(
    project_root: Path | None,
    *,
    sync_if_stale: bool = False,
) -> MarsAgentInventory | None:
    """``mars_agent_inventory`` for a launch, which goes on without it when Mars cannot answer.

    When *sync_if_stale* is True and Mars resolved a project root whose ``.mars/machine.lock``
    host row is missing or stale, runs ``meridian mars sync`` once and refreshes the inventory so
    the launch reads current host winners and native-harness state.
    """

    try:
        inventory = mars_agent_inventory(project_root)
    except ValueError:
        _logger.debug("mars agents list unavailable", exc_info=True)
        return None
    if sync_if_stale and inventory.root.kind == "project" and _launch_syncs(inventory.root):
        has_prior_sync = (inventory.root.store / "machine.lock").is_file()
        outcome = sync_mars_project(inventory.root.path)
        if outcome.error is not None:
            if has_prior_sync:
                sync_error = (
                    "This project's last Mars sync predates this Meridian build or its "
                    f"spawn.builtin_agents, and '{outcome.command}' failed, so this "
                    f"launch uses the agents that sync recorded: {outcome.error}"
                )
            else:
                sync_error = (
                    f"This project has not been synced with Mars yet, and '{outcome.command}' "
                    f"failed, so the agents its packages provide are missing: {outcome.error}"
                )
            return inventory.model_copy(update={"sync_error": sync_error})
        elif outcome.ran:
            try:
                inventory = mars_agent_inventory(project_root)
            except ValueError:
                _logger.debug("mars agents list unavailable after sync", exc_info=True)
                return None
            return inventory.model_copy(update={"sync_left_out": outcome.left_out})
    return inventory


@dataclass(frozen=True)
class MarsRootReport:
    """What ``meridian config``, ``context`` and ``doctor`` report about Mars here."""

    root: MarsRoot | None
    error: str | None = None


def mars_root_report(project_root: Path | None) -> MarsRootReport:
    try:
        inventory = mars_agent_inventory(project_root)
    except (ValueError, MarsTooOldError) as exc:
        return MarsRootReport(root=None, error=str(exc))
    return MarsRootReport(root=inventory.root)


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
    "MarsSyncOutcome",
    "PackageAgent",
    "UpgradeAvailability",
    "check_upgrade_availability",
    "format_upgrade_availability",
    "mars_agent_inventory",
    "mars_agent_view",
    "mars_package_agent",
    "mars_root_report",
    "sync_mars_project",
    "try_mars_agent_inventory",
]
