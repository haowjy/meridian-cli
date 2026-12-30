"""Interactive pre-launch Mars package preparation, governed by ``primary.auto_update``.

Runs once before ``begin_continue`` (so an open question never holds a continue lock) and owns
mandatory host syncs for interactive terminal launches, returning ``LaunchPackagePrep`` so the
launch pipeline does not sync a second time after a failure or Ctrl-C. Everything here prints to
stderr, because a launch's stdout may be parsed.
"""

from __future__ import annotations

import hashlib
import json
import select
import subprocess
import sys
import time
from contextlib import closing, suppress
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, TypeVar, cast

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from meridian.cli.invocation import get_global_options, placed_by_session
from meridian.cli.machine_prompt import is_terminal
from meridian.cli.mars_passthrough import (
    MarsPassthroughResult,
    execute_mars_passthrough,
    parse_mars_passthrough,
)
from meridian.lib.catalog.mars_cli import host_sync_reason
from meridian.lib.config.loader import load_config
from meridian.lib.config.project_root import resolve_project_root_resolution
from meridian.lib.harness.adapter import PackageSyncCacheImpact
from meridian.lib.harness.registry import HarnessRegistry, get_default_harness_registry
from meridian.lib.mars_launch import MARS_NOT_FOUND, mars_env, resolve_mars_executable
from meridian.lib.ops.mars import mars_root_report
from meridian.lib.ops.runtime import (
    plan_runtime_authority_for_write,
    resolve_runtime_authority_for_read,
)
from meridian.lib.ops.spawn.live_locks import OpenSession, open_sessions_in_project
from meridian.lib.platform import termios
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.launch_gate import LaunchGate
from meridian.lib.platform.locking import try_lock_file
from meridian.lib.platform.python_module import module_argv

# Unattended check/sync timeout: ~0.5s online and instant offline; only dropped packets hit it.
_CHECK_TIMEOUT_SECONDS = 10

# Background `mars outdated` refresh runs off the launch path and may talk to git remotes.
_BACKGROUND_OUTDATED_TIMEOUT_SECONDS = 30

# How long a cached `mars outdated` result is reused before a background refresh starts.
_OUTDATED_CACHE_TTL_SECONDS = 3600.0

# How long a declined upgrade offer stays suppressed before asking about the same version again.
_DECLINED_UPGRADE_TTL_SECONDS = 86400.0

# A launch nobody is watching must still start.
_ANSWER_TIMEOUT_SECONDS = 15

# Maximum open sessions listed individually before summarizing the rest.
_MAX_NAMED_SESSIONS = 6

_Answer = Literal["yes", "sync", "no"]
_ModelT = TypeVar("_ModelT", bound=BaseModel)


@dataclass(frozen=True)
class LaunchPackagePrep:
    """Outcome of interactive pre-launch package prep handed to ``launch_primary``."""

    host_sync_handled: bool = False


class _Move(BaseModel):
    name: str
    from_: str = Field(alias="from")
    to: str


class _TargetOutcome(BaseModel):
    name: str
    synced: int = 0
    removed: int = 0


class _MarsReport(BaseModel):
    """What ``mars sync [--diff] --json`` reports."""

    has_changes: bool
    installed: int = 0
    updated: int = 0
    removed: int = 0
    native_emitted: int = 0
    native_removed: int = 0
    hook_files_rewritten: int = 0
    mcp_files_changed: int = 0
    dropped_targets: tuple[str, ...] = ()
    dependencies_moved: tuple[_Move, ...] = ()
    targets: tuple[_TargetOutcome, ...] = ()


@dataclass(frozen=True)
class _MarsFailure:
    message: str


class _OutdatedMove(BaseModel):
    model_config = ConfigDict(frozen=True)

    name: str
    locked: str
    updateable: str


class _OutdatedCache(BaseModel):
    model_config = ConfigDict(frozen=True)

    checked_at: float
    lock_sha256: str | None = None
    updates: tuple[_OutdatedMove, ...] = ()


class _DeclinedUpgrade(BaseModel):
    model_config = ConfigDict(frozen=True)

    declined_at: float
    lock_sha256: str | None = None
    versions: dict[str, str] = Field(default_factory=dict)


class _MarsError(BaseModel):
    message: str


class _MarsDiagnostic(BaseModel):
    level: str = ""
    message: str = ""


class _FailurePayload(BaseModel):
    error: _MarsError | None = None
    diagnostics: tuple[_MarsDiagnostic, ...] = ()


@dataclass(frozen=True)
class _UpdatePlan:
    offers: tuple[_OutdatedMove, ...] = ()
    pinned_preview: _MarsReport | None = None
    newer_versions: tuple[_OutdatedMove, ...] = ()


def prepare_launch_packages(
    project_root: Path,
    *,
    harness_registry: HarnessRegistry | None = None,
) -> LaunchPackagePrep:
    """Handle mandatory host sync and ``primary.auto_update`` for an interactive launch.

    Returns ``LaunchPackagePrep(host_sync_handled=True)`` once interactive prep owns this project
    so ``try_mars_agent_inventory`` will not double-sync after a failure or Ctrl-C. Non-terminal
    and agent-placed launches return ``host_sync_handled=False`` and keep inventory-time host sync.
    """

    if not is_terminal() or placed_by_session(get_global_options()):
        return LaunchPackagePrep(host_sync_handled=False)
    project = resolve_project_root_resolution(project_root).project_root
    root = mars_root_report(project).root
    if root is None or root.kind != "project":
        return LaunchPackagePrep(host_sync_handled=False)
    try:
        # The config of the project whose packages change, which can enclose this directory.
        config = load_config(root.path)
    except ValueError as exc:
        _say(f"Skipped the check for Mars package updates: {exc}")
        return LaunchPackagePrep(host_sync_handled=True)

    registry = harness_registry or get_default_harness_registry()
    mode = config.primary.auto_update
    mandatory_reason = host_sync_reason(root, builtin_agents=config.builtin_agents)
    sessions = _sort_sessions(open_sessions_in_project(root.path), registry)
    has_warm = any(session.warm for session in sessions)

    try:
        if mandatory_reason is not None:
            synced_ok = _run_mandatory_host_sync(
                root.path,
                reason=mandatory_reason,
                sessions=sessions,
                registry=registry,
            )
            if mode == "sync":
                newer = _cached_outdated_updates(root.path, allow_stale=True)
                if newer:
                    _say(_format_newer_versions(newer))
            elif mode == "upgrade" and synced_ok:
                offers = _fresh_upgrade_offers(root.path)
                if offers:
                    _execute_plan(root.path, _UpdatePlan(offers=offers), sessions, registry)
            return LaunchPackagePrep(host_sync_handled=True)

        if mode == "off":
            return LaunchPackagePrep(host_sync_handled=True)

        if mode == "upgrade":
            offers = _fresh_upgrade_offers(root.path)
            if offers:
                sync_out = _run_mars_json(root.path, diff=True)
                if isinstance(sync_out, _MarsFailure):
                    _say(f"mars sync did not finish ({sync_out.message}). The launch goes on.")
                    return LaunchPackagePrep(host_sync_handled=True)
                pinned = sync_out if sync_out.has_changes else None
                if pinned is not None and pinned.dependencies_moved:
                    pinned_names = {move.name for move in pinned.dependencies_moved}
                    offers = tuple(move for move in offers if move.name not in pinned_names)
                    if offers and _offers_declined(root.path, offers):
                        offers = ()
                if offers:
                    _execute_plan(
                        root.path,
                        _UpdatePlan(offers=offers, pinned_preview=pinned),
                        sessions,
                        registry,
                    )
                    return LaunchPackagePrep(host_sync_handled=True)
                if pinned is not None:
                    if not has_warm:
                        _run_direct_sync(root.path, show_newer=False)
                    else:
                        _execute_plan(
                            root.path,
                            _UpdatePlan(pinned_preview=pinned),
                            sessions,
                            registry,
                        )
                return LaunchPackagePrep(host_sync_handled=True)

        show_newer = mode == "sync"
        if not has_warm:
            _run_direct_sync(root.path, show_newer=show_newer)
            return LaunchPackagePrep(host_sync_handled=True)

        plan = _gather_sync_plan(root.path, show_newer=show_newer)
        if plan is not None:
            _execute_plan(root.path, plan, sessions, registry)
    except KeyboardInterrupt:
        _say("Skipped the check for Mars package updates.")
    return LaunchPackagePrep(host_sync_handled=True)


def _fresh_upgrade_offers(root: Path) -> tuple[_OutdatedMove, ...]:
    """Fresh, non-declined upgrade offers from the hourly cache; triggers refresh if stale."""

    fresh = _cached_outdated_updates(root, allow_stale=False)
    if not fresh or _offers_declined(root, fresh):
        return ()
    return fresh


def _run_mandatory_host_sync(
    root: Path,
    *,
    reason: str,
    sessions: tuple[OpenSession, ...],
    registry: HarnessRegistry,
) -> bool:
    """Run the mandatory host sync without asking, naming any warm cache-losing sessions."""

    _say(f"{reason}; syncing Mars packages in {root}.")
    losing = tuple(
        s
        for s in sessions
        if s.warm and _cache_impact(registry, s.harness) is PackageSyncCacheImpact.LOSES
    )
    if losing:
        _say(_format_open_sessions(losing, registry=registry, mandatory=True))
    return _run_interactive(root, "sync")


def _run_direct_sync(root: Path, *, show_newer: bool) -> None:
    """Single-call ``mars sync --json`` used when pinned sync cannot prompt."""

    outcome = _run_mars_json(root, diff=False)
    if isinstance(outcome, _MarsFailure):
        _say(f"mars sync did not finish ({outcome.message}). The launch goes on.")
    elif outcome.has_changes:
        _say(f"Synced Mars packages in {root}: {_describe_changes(outcome, applied=True)}.")
        for move in outcome.dependencies_moved:
            _say(f"  {move.name} {move.from_} → {move.to}")
    if show_newer:
        newer_versions = _cached_outdated_updates(root, allow_stale=True)
        if newer_versions:
            _say(_format_newer_versions(newer_versions))


def _gather_sync_plan(root: Path, *, show_newer: bool) -> _UpdatePlan | None:
    """Preview pending pinned changes without mutating disk."""

    newer_versions = _cached_outdated_updates(root, allow_stale=True) if show_newer else ()
    outcome = _run_mars_json(root, diff=True)
    if isinstance(outcome, _MarsFailure):
        _say(f"mars sync did not finish ({outcome.message}). The launch goes on.")
        return None
    return _UpdatePlan(
        pinned_preview=outcome if outcome.has_changes else None,
        newer_versions=newer_versions,
    )


def _execute_plan(
    root: Path,
    plan: _UpdatePlan,
    sessions: tuple[OpenSession, ...],
    registry: HarnessRegistry,
) -> None:
    """Decide once and apply the gathered plan."""

    if plan.offers:
        if plan.pinned_preview is not None:
            _say(f"Package changes in {root}: {_describe_changes(plan.pinned_preview)}.")
            for move in plan.pinned_preview.dependencies_moved:
                _say(f"  {move.name} {move.from_} → {move.to}")
        _say(f"Mars package updates in {root}:")
        for move in plan.offers:
            _say(f"  {move.name} {move.locked} → {move.updateable}")
        if sessions:
            _say(_format_open_sessions(sessions, registry=registry))
        answer = _ask("Upgrade before launching?", allow_sync_only=plan.pinned_preview is not None)
        if answer == "yes":
            lock_before = _lock_sha256(root)
            if _run_interactive(root, "upgrade") and _lock_sha256(root) == lock_before:
                _clear_outdated_cache(root)
        elif answer == "sync":
            _run_interactive(root, "sync")
            _record_declined_offers(root, plan.offers)
        else:
            _record_declined_offers(root, plan.offers)
        return

    if plan.pinned_preview is not None:
        _say(f"Package changes in {root}: {_describe_changes(plan.pinned_preview)}.")
        for move in plan.pinned_preview.dependencies_moved:
            _say(f"  {move.name} {move.from_} → {move.to}")
        if plan.newer_versions:
            _say(_format_newer_versions(plan.newer_versions))
        if sessions:
            _say(_format_open_sessions(sessions, registry=registry))
        if _ask("Install before launching?", allow_sync_only=False) == "yes":
            _run_interactive(root, "sync")
        return

    if plan.newer_versions:
        _say(_format_newer_versions(plan.newer_versions))


def _app_name(registry: HarnessRegistry, harness: str) -> str:
    adapter = registry.find(harness)
    if adapter is not None and adapter.contract.display_name:
        return adapter.contract.display_name
    return harness or "session"


def _cache_impact(registry: HarnessRegistry, harness: str) -> PackageSyncCacheImpact:
    adapter = registry.find(harness)
    if adapter is None:
        return PackageSyncCacheImpact.UNKNOWN
    return adapter.contract.package_sync_cache_impact


def _sort_sessions(
    sessions: tuple[OpenSession, ...], registry: HarnessRegistry
) -> tuple[OpenSession, ...]:
    order = {
        PackageSyncCacheImpact.LOSES: 0,
        PackageSyncCacheImpact.UNKNOWN: 1,
        PackageSyncCacheImpact.KEEPS: 2,
    }
    return tuple(
        sorted(
            sessions,
            key=lambda s: (
                0 if s.warm else 1,
                order[_cache_impact(registry, s.harness)],
                _app_name(registry, s.harness),
                s.label,
            ),
        )
    )


def _describe_changes(report: _MarsReport, *, applied: bool = False) -> str:
    install = "installed" if applied else "to install"
    update = "updated" if applied else "to update"
    remove = "removed" if applied else "to remove"
    write = "written" if applied else "to write"
    parts: list[str] = []
    if report.installed:
        parts.append(_plural(report.installed, f"item {install}", f"items {install}"))
    if report.updated:
        parts.append(_plural(report.updated, f"item {update}", f"items {update}"))
    if report.removed:
        parts.append(_plural(report.removed, f"item {remove}", f"items {remove}"))
    if report.hook_files_rewritten:
        parts.append(
            _plural(report.hook_files_rewritten, f"hook file {update}", f"hook files {update}")
        )
    if report.mcp_files_changed:
        parts.append(
            _plural(report.mcp_files_changed, f"MCP config {update}", f"MCP configs {update}")
        )
    if report.dropped_targets:
        verb = "removed" if applied else "remove"
        parts.append(f"{verb} {', '.join(report.dropped_targets)}")
    if not parts:
        native_total = report.native_emitted + report.native_removed
        if native_total:
            parts.append(
                _plural(
                    native_total,
                    f"native agent file {update}",
                    f"native agent files {update}",
                )
            )
        target_synced = sum(target.synced for target in report.targets)
        target_removed = sum(target.removed for target in report.targets)
        if target_synced:
            parts.append(_plural(target_synced, f"target file {write}", f"target files {write}"))
        if target_removed:
            parts.append(_plural(target_removed, f"target file {remove}", f"target files {remove}"))
    if parts:
        return ", ".join(parts)
    return "package changes applied" if applied else "pending package changes"


def _plural(count: int, singular: str, plural: str) -> str:
    return f"{count} {singular if count == 1 else plural}"


def _format_newer_versions(updates: tuple[_OutdatedMove, ...]) -> str:
    label = "Newer version available" if len(updates) == 1 else "Newer versions available"
    items = ", ".join(f"{move.name} {move.locked} → {move.updateable}" for move in updates)
    return f"{label}: {items}. To upgrade, run `meridian mars upgrade`."


def _format_open_sessions(
    sessions: tuple[OpenSession, ...],
    *,
    registry: HarnessRegistry,
    mandatory: bool = False,
) -> str:
    count = len(sessions)
    header = (
        "1 other session is open here" if count == 1 else f"{count} other sessions are open here"
    )
    warm_losing: list[OpenSession] = []
    warm_keeping: list[OpenSession] = []
    warm_other: list[OpenSession] = []
    cold: list[OpenSession] = []
    for session in sessions:
        if not session.warm:
            cold.append(session)
            continue
        impact = _cache_impact(registry, session.harness)
        if impact is PackageSyncCacheImpact.LOSES:
            warm_losing.append(session)
        elif impact is PackageSyncCacheImpact.KEEPS:
            warm_keeping.append(session)
        else:
            warm_other.append(session)

    clauses: list[str] = []
    if warm_losing or warm_other:
        clauses.append(_join_session_names(tuple(warm_losing + warm_other), registry))
    if warm_keeping:
        names = _join_session_names(tuple(warm_keeping), registry)
        verb = "keeps its cache" if len(warm_keeping) == 1 else "keep their cache"
        sep = " — " if not clauses and not cold else " "
        clauses.append(f"{names}{sep}{verb}")
    if cold:
        names = _join_session_names(tuple(cold), registry)
        if not clauses:
            state = "cache already cold" if count == 1 else "caches already cold"
            return f"{header} ({names} — {state})."
        clauses.append(f"{names} cold")

    details = "; ".join(clauses)
    if mandatory:
        effect = (
            "If its skills or agents change, it re-sends its whole conversation once."
            if count == 1
            else "If their skills or agents change, each re-sends its whole conversation once."
        )
        return f"{header} ({details}). {effect}"

    if not warm_losing:
        return f"{header} ({details}). Installing now updates installed files on disk while open."

    if len(warm_losing) == count:
        effect = (
            "Installing now changes its skills or agents, so it re-sends its whole "
            "conversation once."
            if count == 1
            else "Installing now changes their skills or agents, so each re-sends its whole "
            "conversation once."
        )
    else:
        apps = tuple(dict.fromkeys(_app_name(registry, s.harness) for s in warm_losing))
        apps_text = _join_words(apps)
        re_send = (
            f"{apps_text} re-sends its conversation once."
            if len(apps) == 1
            else f"{apps_text} each re-send their conversation once."
        )
        effect = f"Installing now changes skills or agents, so {re_send}"
    return f"{header} ({details}). {effect}"


def _join_session_names(sessions: tuple[OpenSession, ...], registry: HarnessRegistry) -> str:
    shown = [f"{_app_name(registry, s.harness)} {s.label}" for s in sessions[:_MAX_NAMED_SESSIONS]]
    remaining = len(sessions) - len(shown)
    if remaining > 0:
        shown.append(f"+{remaining} more")
    return ", ".join(shown)


def _join_words(words: tuple[str, ...]) -> str:
    if len(words) <= 1:
        return words[0] if words else ""
    if len(words) == 2:
        return f"{words[0]} and {words[1]}"
    return f"{', '.join(words[:-1])}, and {words[-1]}"


def _project_cache_path(mars_root: Path, filename: str) -> Path | None:
    try:
        runtime_root = resolve_runtime_authority_for_read(mars_root).runtime_root
        if runtime_root is None:
            runtime_root = plan_runtime_authority_for_write(mars_root).runtime_root
    except (OSError, ValueError):
        return None
    return runtime_root / filename if runtime_root is not None else None


def _lock_sha256(mars_root: Path) -> str | None:
    try:
        data = (mars_root / "mars.lock").read_bytes()
    except OSError:
        return None
    return hashlib.sha256(data).hexdigest()


def _read_project_json(path: Path | None, model_cls: type[_ModelT]) -> _ModelT | None:
    if path is None:
        return None
    try:
        return model_cls.model_validate_json(path.read_bytes())
    except (OSError, ValidationError):
        return None


def _write_project_json(path: Path | None, model: BaseModel) -> None:
    if path is None:
        return
    with suppress(OSError):
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_write_text(
            path,
            model.model_dump_json() + "\n",
            durable=False,
            permissions=PRIVATE_FILE_MODE,
        )


def _offers_declined(mars_root: Path, offers: tuple[_OutdatedMove, ...]) -> bool:
    """Whether every offer in *offers* was declined within 24 hours for the current
    ``mars.lock``."""

    if not offers:
        return False
    record = _read_project_json(
        _project_cache_path(mars_root, "mars-declined-upgrade.json"), _DeclinedUpgrade
    )
    if record is None or record.lock_sha256 != _lock_sha256(mars_root):
        return False
    if (time.time() - record.declined_at) >= _DECLINED_UPGRADE_TTL_SECONDS:
        return False
    return all(record.versions.get(move.name) == move.updateable for move in offers)


def _record_declined_offers(mars_root: Path, offers: tuple[_OutdatedMove, ...]) -> None:
    """Remember declined optional upgrade versions for 24 hours, keyed by ``mars.lock``."""

    if not offers:
        return
    _write_project_json(
        _project_cache_path(mars_root, "mars-declined-upgrade.json"),
        _DeclinedUpgrade(
            declined_at=time.time(),
            lock_sha256=_lock_sha256(mars_root),
            versions={move.name: move.updateable for move in offers},
        ),
    )


def _clear_outdated_cache(mars_root: Path) -> None:
    cache_path = _project_cache_path(mars_root, "mars-outdated-cache.json")
    if cache_path is None:
        return
    with suppress(OSError):
        cache_path.unlink(missing_ok=True)


def _cached_outdated_updates(
    mars_root: Path, *, allow_stale: bool = True
) -> tuple[_OutdatedMove, ...]:
    """Read cached ``mars outdated`` results without blocking; refresh in background if stale.

    When *allow_stale* is False (``upgrade`` mode), missing or stale records return ``()`` so
    the launch starts a background refresh and does not prompt from an expired check.
    """

    cache_path = _project_cache_path(mars_root, "mars-outdated-cache.json")
    if cache_path is None:
        return ()
    lock_hash = _lock_sha256(mars_root)
    cache = _read_project_json(cache_path, _OutdatedCache)
    lock_matches = cache is not None and cache.lock_sha256 == lock_hash
    is_fresh = (
        lock_matches
        and cache is not None
        and (time.time() - cache.checked_at) < _OUTDATED_CACHE_TTL_SECONDS
    )
    if not is_fresh:
        _spawn_outdated_refresh(mars_root, cache_path)
    if is_fresh and cache is not None:
        return cache.updates
    return cache.updates if allow_stale and lock_matches and cache is not None else ()


def _spawn_outdated_refresh(mars_root: Path, cache_path: Path) -> None:
    """Start a detached worker that refreshes *cache_path* without delaying this launch."""

    argv = module_argv(
        "meridian.cli.package_update",
        "--refresh-outdated",
        mars_root.as_posix(),
        cache_path.as_posix(),
    )
    with suppress(OSError):
        subprocess.Popen(
            argv,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
            close_fds=True,
            env=_unattended_env(mars_env()),
        )


def _run_outdated_refresh(mars_root: Path, cache_path: Path) -> None:
    """Background worker entrypoint: run ``mars outdated --json`` and cache updateable packages."""

    try:
        cache_path.parent.mkdir(parents=True, exist_ok=True)
    except OSError:
        return
    with try_lock_file(cache_path.with_suffix(".lock"), reentrant=False) as handle:
        if handle is None:
            return
        executable = resolve_mars_executable()
        if executable is None:
            return
        lock_hash = _lock_sha256(mars_root)
        try:
            result = _run_gated(
                [executable, "--root", mars_root.as_posix(), "outdated", "--json"],
                cwd=mars_root,
                env=mars_env(),
                timeout=_BACKGROUND_OUTDATED_TIMEOUT_SECONDS,
            )
        except (OSError, subprocess.TimeoutExpired):
            return
        if result.returncode != 0:
            return
        updates = _parse_outdated_moves(result.stdout)
        if updates is None or _lock_sha256(mars_root) != lock_hash:
            return
        _write_project_json(
            cache_path,
            _OutdatedCache(checked_at=time.time(), lock_sha256=lock_hash, updates=updates),
        )


def _parse_outdated_moves(stdout: str) -> tuple[_OutdatedMove, ...] | None:
    try:
        payload = json.loads(stdout)
    except (json.JSONDecodeError, ValueError):
        return None
    if not isinstance(payload, list):
        return None
    moves: list[_OutdatedMove] = []
    seen: set[str] = set()
    for row_obj in cast("list[object]", payload):
        if not isinstance(row_obj, dict):
            continue
        row = cast("dict[str, object]", row_obj)
        constraint = row.get("constraint")
        if isinstance(constraint, str) and constraint.strip().upper() == "HEAD":
            continue
        fields = tuple(row.get(k) for k in ("source", "locked", "updateable", "latest"))
        if not all(isinstance(v, str) for v in fields):
            continue
        name, locked_s, updateable_s, latest_s = (cast("str", v).strip() for v in fields)
        if (
            not name
            or not locked_s
            or not updateable_s
            or not latest_s
            or "?" in (locked_s, updateable_s, latest_s)
            or "-" in (locked_s, updateable_s)
            or locked_s == updateable_s
            or name in seen
        ):
            continue
        seen.add(name)
        moves.append(_OutdatedMove(name=name, locked=locked_s, updateable=updateable_s))
    return tuple(moves)


def _unattended_env(base_env: dict[str, str]) -> dict[str, str]:
    return base_env | {
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_ASKPASS": "",
        "SSH_ASKPASS_REQUIRE": "never",
    }


def _say(line: str) -> None:
    print(line, file=sys.stderr, flush=True)


def _run_interactive(root: Path, subcommand: Literal["sync", "upgrade"]) -> bool:
    """Run ``meridian mars sync`` or ``upgrade`` with Mars's own output on stderr."""

    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), subcommand], executable=_executable()
        )
        result = execute_mars_passthrough(request, stdout=sys.stderr)
        if result.returncode == 0:
            return True
        failure = f"exit code {result.returncode}, see above"
    except KeyboardInterrupt:
        _say("")
        failure = "interrupted"
    except SystemExit:
        failure = "see above"
    except (ValueError, OSError) as exc:
        failure = str(exc)
    _say(f"mars {subcommand} did not finish ({failure}). The launch goes on.")
    return False


def _executable() -> str:
    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError(MARS_NOT_FOUND)
    return executable


def _run_mars_json(root: Path, *, diff: bool) -> _MarsReport | _MarsFailure:
    """Run ``mars sync [--diff] --json`` unattended and return a typed outcome."""

    argv = ["--root", root.as_posix(), "sync"]
    if diff:
        argv.append("--diff")
    try:
        request = parse_mars_passthrough(argv, executable=_executable(), output_format="json")
        result = execute_mars_passthrough(request, run=_run_unattended)
        if result.returncode == 0:
            return _MarsReport.model_validate_json(result.stdout_text)
        return _MarsFailure(message=_failure_line(result))
    except subprocess.TimeoutExpired:
        return _MarsFailure(message=f"timed out after {_CHECK_TIMEOUT_SECONDS}s")
    except SystemExit:
        return _MarsFailure(message="Mars refused the command")
    except ValidationError:
        return _MarsFailure(message="Mars's answer was not readable.")
    except (ValueError, OSError) as exc:
        return _MarsFailure(message=str(exc))


def _failure_line(result: MarsPassthroughResult) -> str:
    try:
        payload = _FailurePayload.model_validate_json(result.stdout_text)
    except ValidationError:
        payload = None
    message = ""
    if payload is not None:
        if payload.error is not None:
            message = payload.error.message
        else:
            # A sync that ran but could not write or remove a file exits 3 with `"ok": false`
            # and reports each failure in an error-level diagnostic rather than `error`.
            message = "; ".join(
                diag.message
                for diag in payload.diagnostics
                if diag.level == "error" and diag.message
            )
    return next(iter(message.splitlines()), "") or f"exit code {result.returncode}"


def _run_unattended(
    command: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    **_: object,
) -> subprocess.CompletedProcess[str]:
    """``subprocess.run`` for a check or silent sync nobody asked for by name."""

    return _run_gated(command, cwd=cwd, env=env, timeout=_CHECK_TIMEOUT_SECONDS)


def _run_gated(
    command: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    timeout: float,
) -> subprocess.CompletedProcess[str]:
    """Run *command* unattended behind a ``LaunchGate`` so child ``git`` stops with ``mars``."""

    gate = LaunchGate()
    unattended = _unattended_env(env)
    with (
        closing(gate),
        subprocess.Popen(
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            **gate.spawn_kwargs(command, unattended, cwd=cwd),
        ) as process,
        # Closed before Popen waits for the child, because closing is what stops it.
        closing(gate),
    ):
        gate.adopt(process.pid)
        gate.open()
        stdout, _stderr = process.communicate(timeout=timeout)
        gate.stop()
    return subprocess.CompletedProcess(command, process.returncode, stdout, "")


def _ask(question: str, *, allow_sync_only: bool) -> _Answer:
    """Enter means yes, and so does ``--yes``. Ctrl-C, Ctrl-D and timeout mean no."""

    if get_global_options().yes:
        return "yes"
    if allow_sync_only:
        prompt = f"{question} [Y/s/n] (s = sync pinned only; no in {_ANSWER_TIMEOUT_SECONDS}s) "
    else:
        prompt = f"{question} [Y/n] (no in {_ANSWER_TIMEOUT_SECONDS}s) "
    while True:
        # Keys pressed before the question are not an answer to it.
        _discard_typed_keys()
        print(prompt, end="", file=sys.stderr, flush=True)
        try:
            if not select.select([sys.stdin], [], [], _ANSWER_TIMEOUT_SECONDS)[0]:
                # An answer typed without Enter would otherwise reach the harness.
                _discard_typed_keys()
                _say("\nNo answer, so nothing was changed; the launch goes on.")
                return "no"
            line = sys.stdin.readline()
        except KeyboardInterrupt:
            line = ""
        if not line:
            _say("")
            return "no"
        answer = line.strip().lower()
        if answer in ("", "y", "yes"):
            return "yes"
        if allow_sync_only and answer in ("s", "sync"):
            return "sync"
        if answer in ("n", "no"):
            return "no"


def _discard_typed_keys() -> None:
    with suppress(OSError, termios.error):
        termios.tcflush(sys.stdin, termios.TCIFLUSH)


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--refresh-outdated":
        _run_outdated_refresh(Path(sys.argv[2]), Path(sys.argv[3]))


__all__ = ["LaunchPackagePrep", "prepare_launch_packages"]
