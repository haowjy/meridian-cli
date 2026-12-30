"""The package update a launch by hand runs first, as ``primary.auto_update`` says.

It runs before the launch pipeline and hands it nothing: the pipeline reads what Mars installed.
The pipeline's own sync of a stale host row in ``.mars/machine.lock`` finds nothing to do after a
sync or upgrade here, which both leave a current row. Everything here prints to stderr, because a
launch's stdout may be parsed.
"""

from __future__ import annotations

import hashlib
import json
import os
import select
import subprocess
import sys
import time
from collections.abc import Generator
from contextlib import closing, contextmanager, suppress
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Literal, cast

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
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.mars_launch import MARS_NOT_FOUND, mars_env, resolve_mars_executable
from meridian.lib.ops.mars import mars_root_report
from meridian.lib.ops.runtime import (
    plan_runtime_authority_for_write,
    resolve_runtime_authority_for_read,
)
from meridian.lib.ops.spawn.idle import row_idle
from meridian.lib.platform import termios
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.launch_gate import LaunchGate
from meridian.lib.platform.locking import try_lock_file
from meridian.lib.platform.python_module import module_argv
from meridian.lib.state.launch_lock import shared_try
from meridian.lib.state.machine_ids import recent_claim_roots
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import SpawnStateQuarantined, read_state
from meridian.lib.state.user_paths import project_lifetime_lock_path

# Ask before syncing pinned changes only when another open session is estimated warm.
# Flip to False to ask before every sync even when no warm session is open.
_ASK_BEFORE_SYNC_ONLY_WITH_OPEN_SESSIONS = True

# Every launch by hand waits for the check. It takes about half a second online and
# fails at once with no network; only a network that swallows packets reaches the limit.
_CHECK_TIMEOUT_SECONDS = 10

# Background `mars outdated` refresh runs off the launch path and may talk to git remotes.
_BACKGROUND_OUTDATED_TIMEOUT_SECONDS = 30

# How long a cached `mars outdated` result is reused before a background refresh starts.
_OUTDATED_CACHE_TTL_SECONDS = 3600.0

# How long a declined upgrade offer stays suppressed before asking about the same version again.
_DECLINED_UPGRADE_TTL_SECONDS = 86400.0

# A launch nobody is watching must still start.
_ANSWER_TIMEOUT_SECONDS = 15

# Mars's exit code for a source, I/O, HTTP or git failure; 2 is a config or resolution error.
_MARS_SOURCE_FAILURE = 3

# Maximum open sessions listed individually before summarizing the rest.
_MAX_NAMED_SESSIONS = 6

# Window during which a brand-new spawn may exist before taking the project lifetime lock.
_NEW_CLAIM_WINDOW_SECONDS = 120.0

_CACHE_LOSING_HARNESSES = frozenset({"agy", "opencode"})
_CACHE_KEEPING_HARNESSES = frozenset({"claude", "pi"})
_HARNESS_DISPLAY_NAMES: dict[str, str] = {
    "agy": "Antigravity",
    "opencode": "OpenCode",
    "claude": "Claude Code",
    "pi": "Pi",
    "codex": "Codex",
}

_Answer = Literal["yes", "sync", "no"]


class _Move(BaseModel):
    name: str
    from_: str = Field(alias="from")
    to: str
    # A sync would keep the locked version, so declining an upgrade can refuse this move.
    optional: bool


class _TargetOutcome(BaseModel):
    name: str
    synced: int = 0
    removed: int = 0


class _Preview(BaseModel):
    """What a Mars ``--diff --json`` says an upgrade or a sync would change."""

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


class _Failure(BaseModel):
    error: _MarsError


@dataclass(frozen=True)
class _OpenSession:
    label: str
    harness: str
    warm: bool = True

    @property
    def app_name(self) -> str:
        return _HARNESS_DISPLAY_NAMES.get(self.harness, self.harness or "session")

    @property
    def display(self) -> str:
        return f"{self.app_name} {self.label}"


def update_packages(project_root: Path) -> None:
    """Sync or upgrade the project's Mars packages when a person at a terminal placed this
    launch. Never raises for a Mars failure or Ctrl-C: the launch goes on with what is installed.
    """

    if not is_terminal() or placed_by_session(get_global_options()):
        return
    project = resolve_project_root_resolution(project_root).project_root
    root = mars_root_report(project).root
    if root is None or root.kind != "project":
        return
    try:
        # The config of the project whose packages change, which can enclose this directory.
        config = load_config(root.path)
    except ValueError as exc:
        _say(f"Skipped the check for Mars package updates: {exc}")
        return
    mode = config.primary.auto_update
    if mode == "off":
        return
    sync_reason = host_sync_reason(root, builtin_agents=config.builtin_agents)
    try:
        if mode == "sync":
            _handle_sync_mode(root.path, mandatory_sync_reason=sync_reason)
            return
        _handle_upgrade_mode(root.path, mandatory_sync_reason=sync_reason)
    except KeyboardInterrupt:
        _say("Skipped the check for Mars package updates.")


def _run_mandatory_host_sync(
    root: Path,
    *,
    reason: str,
    newer_versions: tuple[_OutdatedMove, ...] = (),
) -> None:
    """Run the mandatory host sync once up front without asking a question the pipeline would
    overrule, naming any open warm sessions that lose their prompt cache."""

    _say(f"{reason}; syncing Mars packages in {root}.")
    if newer_versions:
        _say(_format_newer_versions(newer_versions))
    losing = tuple(
        s for s in _open_sessions(root) if s.warm and s.harness in _CACHE_LOSING_HARNESSES
    )
    if losing:
        _say(_format_mandatory_sync_cache_notice(losing))
    _run(root, "sync")


def _apply_pinned_sync(
    root: Path,
    preview: _Preview,
    *,
    newer_versions: tuple[_OutdatedMove, ...] = (),
) -> None:
    sessions = _open_sessions(root)
    warm_sessions = tuple(s for s in sessions if s.warm)
    should_ask = (not _ASK_BEFORE_SYNC_ONLY_WITH_OPEN_SESSIONS) or bool(warm_sessions)
    if not should_ask:
        if newer_versions:
            _say(_format_newer_versions(newer_versions))
        _run(root, "sync")
        return
    _say(f"Package changes in {root}: {_describe_changes(preview)}.")
    for move in preview.dependencies_moved:
        _say(f"  {move.name} {move.from_} → {move.to}")
    if newer_versions:
        _say(_format_newer_versions(newer_versions))
    if sessions:
        _say(_format_open_sessions(sessions))
    if _ask("Install before launching?", allow_sync_only=False) == "yes":
        _run(root, "sync")


def _handle_sync_mode(root: Path, *, mandatory_sync_reason: str | None = None) -> None:
    newer_versions = _cached_outdated_updates(root)
    if mandatory_sync_reason is not None:
        _run_mandatory_host_sync(root, reason=mandatory_sync_reason, newer_versions=newer_versions)
        return
    preview = _preview(root, "sync")
    if preview is None:
        return
    if not preview.has_changes:
        if newer_versions:
            _say(_format_newer_versions(newer_versions))
        return
    _apply_pinned_sync(root, preview, newer_versions=newer_versions)


def _handle_upgrade_mode(root: Path, *, mandatory_sync_reason: str | None = None) -> None:
    preview = _preview(
        root, "upgrade", progress="Checking for Mars package updates (Ctrl-C to skip)…"
    )
    if preview is None or not preview.has_changes:
        if mandatory_sync_reason is not None:
            _run_mandatory_host_sync(root, reason=mandatory_sync_reason)
        return
    moves = preview.dependencies_moved
    offers = tuple(move for move in moves if move.optional)
    if not offers:
        if mandatory_sync_reason is not None:
            _run_mandatory_host_sync(root, reason=mandatory_sync_reason)
            return
        _apply_pinned_sync(root, preview)
        return

    if _offers_declined(root, offers):
        if mandatory_sync_reason is not None:
            _run_mandatory_host_sync(root, reason=mandatory_sync_reason)
            return
        sync_preview = _preview(root, "sync", quiet_source_failure=True)
        if sync_preview is not None and sync_preview.has_changes:
            _apply_pinned_sync(root, sync_preview)
        return

    sessions = _open_sessions(root)
    if mandatory_sync_reason is not None:
        _say(f"{mandatory_sync_reason}; Mars packages in {root} must be synced.")
        _say(f"Mars package updates in {root}:")
        for move in offers:
            _say(f"  {move.name} {move.from_} → {move.to}")
        if sessions:
            _say(_format_open_sessions(sessions))
        answer = _ask(
            "Upgrade before launching?",
            allow_sync_only=False,
            no_action_note="n = sync without upgrading",
            timeout_note="No answer, so syncing without upgrading; the launch goes on.",
        )
        if answer == "yes":
            _run(root, "upgrade")
        else:
            _run(root, "sync")
            _record_declined_offers(root, offers)
        return

    sync_preview = _preview(root, "sync", quiet_source_failure=True)
    has_pinned_changes = (sync_preview is not None and sync_preview.has_changes) or (
        offers != moves
    )
    if has_pinned_changes:
        summary = (
            _describe_changes(sync_preview)
            if sync_preview is not None and sync_preview.has_changes
            else "pinned dependency updates"
        )
        _say(f"Package changes in {root}: {summary}.")
    _say(f"Mars package updates in {root}:")
    for move in offers:
        _say(f"  {move.name} {move.from_} → {move.to}")
    if sessions:
        _say(_format_open_sessions(sessions))
    answer = _ask("Upgrade before launching?", allow_sync_only=has_pinned_changes)
    if answer == "yes":
        _run(root, "upgrade")
    elif answer == "sync":
        _run(root, "sync")
        _record_declined_offers(root, offers)
    else:
        _record_declined_offers(root, offers)


def _describe_changes(preview: _Preview) -> str:
    parts: list[str] = []
    if preview.installed:
        parts.append(_plural(preview.installed, "item to install", "items to install"))
    if preview.updated:
        parts.append(_plural(preview.updated, "item to update", "items to update"))
    if preview.removed:
        parts.append(_plural(preview.removed, "item to remove", "items to remove"))
    if preview.hook_files_rewritten:
        parts.append(
            _plural(preview.hook_files_rewritten, "hook file to update", "hook files to update")
        )
    if preview.mcp_files_changed:
        parts.append(
            _plural(preview.mcp_files_changed, "MCP config to update", "MCP configs to update")
        )
    if preview.dropped_targets:
        parts.append(f"remove {', '.join(preview.dropped_targets)}")
    if not parts:
        native_total = preview.native_emitted + preview.native_removed
        if native_total:
            parts.append(
                _plural(native_total, "native agent file to update", "native agent files to update")
            )
        target_synced = sum(target.synced for target in preview.targets)
        target_removed = sum(target.removed for target in preview.targets)
        if target_synced:
            parts.append(_plural(target_synced, "target file to write", "target files to write"))
        if target_removed:
            parts.append(_plural(target_removed, "target file to remove", "target files to remove"))
    return ", ".join(parts) if parts else "pending package changes"


def _plural(count: int, singular: str, plural: str) -> str:
    return f"{count} {singular if count == 1 else plural}"


def _format_newer_versions(updates: tuple[_OutdatedMove, ...]) -> str:
    label = "Newer version available" if len(updates) == 1 else "Newer versions available"
    items = ", ".join(f"{move.name} {move.locked} → {move.updateable}" for move in updates)
    return f"{label}: {items}. To upgrade, run `meridian mars upgrade`."


def _has_recent_claim(runtime_root: Path) -> bool:
    try:
        resolved = runtime_root.resolve()
        return any(
            root.resolve() == resolved for root in recent_claim_roots(_NEW_CLAIM_WINDOW_SECONDS)
        )
    except OSError:
        return True


def _project_has_no_live_sessions(runtime_root: Path) -> bool:
    """Fast O(1) check via the project lifetime lock; returns True only when provably empty."""

    lifetime_lock = project_lifetime_lock_path(runtime_root)
    if not lifetime_lock.exists():
        return False
    try:
        with try_lock_file(lifetime_lock, reentrant=False, read_only_existing=True) as handle:
            if handle is None:
                return False
    except OSError:
        return False
    return not _has_recent_claim(runtime_root)


def _session_cache_cold(runtime_root: Path, row: SpawnRecord, now: datetime) -> bool:
    """Return True only when the idle estimate explicitly marks *row* cold.

    Uses ``row_idle`` (the same ``spawn_idle`` + ``cache_deadline`` computation ``meridian live``
    shows). Active turns, missing idle records, missing cache TTLs, and read errors return False
    so the session is treated as warm.
    """

    try:
        idle = row_idle(runtime_root, row)
    except (OSError, ValueError):
        return False
    if idle is None or idle.warm_until is None:
        return False
    try:
        warm_until = datetime.fromisoformat(idle.warm_until.replace("Z", "+00:00"))
    except ValueError:
        return False
    return now >= warm_until


def _open_sessions(project_root: Path) -> tuple[_OpenSession, ...]:
    """Live sessions currently open in *project_root*, without opening or building SQLite.

    Uses the project lifetime lock for an O(1) empty fast path and scans per-spawn
    ``launch.lock`` files directly, reading ``state.json`` and idle state only for exclusively
    held runners.
    """

    try:
        runtime_root = resolve_runtime_authority_for_read(project_root).runtime_root
    except (OSError, ValueError):
        return ()
    if runtime_root is None or not runtime_root.is_dir():
        return ()
    spawns_dir = runtime_root / "spawns"
    if not spawns_dir.is_dir():
        return ()
    if _project_has_no_live_sessions(runtime_root):
        return ()

    now = datetime.now(UTC)
    by_label: dict[str, _OpenSession] = {}
    try:
        with os.scandir(spawns_dir) as entries:
            for entry in entries:
                if entry.name.startswith(".") or not entry.is_dir():
                    continue
                try:
                    if shared_try(Path(entry.path) / "launch.lock") is not False:
                        continue
                    row = read_state(spawns_dir, entry.name, include_prompt=False)
                except SpawnStateQuarantined as exc:
                    label = (exc.report.current_chat_id or exc.report.chat_id or entry.name).strip()
                    if label:
                        existing = by_label.get(label)
                        by_label[label] = _OpenSession(
                            label=label,
                            harness=existing.harness if existing else "",
                            warm=True,
                        )
                    continue
                except OSError:
                    continue
                if row is None or not is_active_spawn_status(row.status):
                    continue
                label = (row.continue_chat_id or row.id).strip()
                if not label:
                    continue
                harness = (row.harness or "").strip().lower()
                warm = not _session_cache_cold(runtime_root, row, now)
                existing = by_label.get(label)
                if existing is not None:
                    by_label[label] = _OpenSession(
                        label=label,
                        harness=existing.harness or harness,
                        warm=existing.warm or warm,
                    )
                else:
                    by_label[label] = _OpenSession(label=label, harness=harness, warm=warm)
    except OSError:
        return ()

    def _sort_key(session: _OpenSession) -> tuple[int, int, str, str]:
        if session.harness in _CACHE_LOSING_HARNESSES or not session.harness:
            bucket = 0
        elif session.harness in _CACHE_KEEPING_HARNESSES:
            bucket = 2
        else:
            bucket = 1
        return (0 if session.warm else 1, bucket, session.app_name, session.label)

    sessions = list(by_label.values())
    sessions.sort(key=_sort_key)
    return tuple(sessions)


def _format_mandatory_sync_cache_notice(losing: tuple[_OpenSession, ...]) -> str:
    count = len(losing)
    header = (
        "1 other session is open here" if count == 1 else f"{count} other sessions are open here"
    )
    names = _join_session_names(losing)
    effect = (
        "If its skills or agents change, it re-sends its whole conversation once."
        if count == 1
        else "If their skills or agents change, each re-sends its whole conversation once."
    )
    return f"{header} ({names}). {effect}"


def _format_open_sessions(sessions: tuple[_OpenSession, ...]) -> str:
    count = len(sessions)
    warm_losing = tuple(s for s in sessions if s.warm and s.harness in _CACHE_LOSING_HARNESSES)
    warm_keeping = tuple(s for s in sessions if s.warm and s.harness in _CACHE_KEEPING_HARNESSES)
    warm_other = tuple(
        s
        for s in sessions
        if s.warm
        and s.harness not in _CACHE_LOSING_HARNESSES
        and s.harness not in _CACHE_KEEPING_HARNESSES
    )
    cold = tuple(s for s in sessions if not s.warm)
    header = (
        "1 other session is open here" if count == 1 else f"{count} other sessions are open here"
    )

    if warm_losing and not warm_keeping and not warm_other and not cold:
        names = _join_session_names(warm_losing)
        effect = (
            "Installing now changes its skills or agents, so it re-sends its whole "
            "conversation once."
            if count == 1
            else "Installing now changes their skills or agents, so each re-sends its whole "
            "conversation once."
        )
        return f"{header} ({names}). {effect}"

    if warm_keeping and not warm_losing and not warm_other and not cold:
        names = _join_session_names(warm_keeping)
        verb = "keeps its cache" if count == 1 else "keep their cache"
        return (
            f"{header} ({names} — {verb}). "
            "Installing now updates installed files on disk while open."
        )

    if cold and not warm_losing and not warm_keeping and not warm_other:
        names = _join_session_names(cold)
        state = "cache already cold" if count == 1 else "caches already cold"
        return f"{header} ({names} — {state})."

    if warm_losing:
        affected_list = tuple(dict.fromkeys(s.app_name for s in warm_losing))
        affected_apps = _join_words(affected_list)
        parts = [_join_session_names(warm_losing + warm_other)]
        if warm_keeping:
            verb = "keeps its cache" if len(warm_keeping) == 1 else "keep their cache"
            parts.append(f"{_join_session_names(warm_keeping)} {verb}")
        if cold:
            parts.append(f"{_join_session_names(cold)} cold")
        re_send = (
            f"{affected_apps} re-sends its conversation once."
            if len(affected_list) == 1
            else f"{affected_apps} each re-send their conversation once."
        )
        return (
            f"{header} ({'; '.join(parts)}). Installing now changes skills or agents, so {re_send}"
        )

    parts: list[str] = []
    if warm_other:
        parts.append(_join_session_names(warm_other))
    if warm_keeping:
        verb = "keeps its cache" if len(warm_keeping) == 1 else "keep their cache"
        parts.append(f"{_join_session_names(warm_keeping)} {verb}")
    if cold:
        parts.append(f"{_join_session_names(cold)} cold")
    return (
        f"{header} ({'; '.join(parts)}). Installing now updates installed files on disk while open."
    )


def _join_session_names(sessions: tuple[_OpenSession, ...]) -> str:
    shown = [session.display for session in sessions[:_MAX_NAMED_SESSIONS]]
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
    if runtime_root is None:
        return None
    return runtime_root / filename


def _outdated_cache_path(mars_root: Path) -> Path | None:
    return _project_cache_path(mars_root, "mars-outdated-cache.json")


def _declined_upgrade_path(mars_root: Path) -> Path | None:
    return _project_cache_path(mars_root, "mars-declined-upgrade.json")


def _lock_sha256(mars_root: Path) -> str | None:
    try:
        data = (mars_root / "mars.lock").read_bytes()
    except OSError:
        return None
    return hashlib.sha256(data).hexdigest()


def _offers_declined(mars_root: Path, offers: tuple[_Move, ...]) -> bool:
    """Whether every offer in *offers* was declined within 24 hours for the current
    ``mars.lock``."""

    if not offers:
        return False
    record_path = _declined_upgrade_path(mars_root)
    if record_path is None:
        return False
    try:
        record = _DeclinedUpgrade.model_validate_json(record_path.read_text(encoding="utf-8"))
    except (OSError, ValidationError):
        return False
    if record.lock_sha256 != _lock_sha256(mars_root):
        return False
    if (time.time() - record.declined_at) >= _DECLINED_UPGRADE_TTL_SECONDS:
        return False
    return all(record.versions.get(move.name) == move.to for move in offers)


def _record_declined_offers(mars_root: Path, offers: tuple[_Move, ...]) -> None:
    """Remember declined optional upgrade versions for 24 hours, keyed by ``mars.lock``."""

    if not offers:
        return
    record_path = _declined_upgrade_path(mars_root)
    if record_path is None:
        return
    payload = _DeclinedUpgrade(
        declined_at=time.time(),
        lock_sha256=_lock_sha256(mars_root),
        versions={move.name: move.to for move in offers},
    )
    with suppress(OSError):
        record_path.parent.mkdir(parents=True, exist_ok=True)
        atomic_write_text(
            record_path,
            payload.model_dump_json() + "\n",
            durable=False,
            permissions=PRIVATE_FILE_MODE,
        )


def _cached_outdated_updates(mars_root: Path) -> tuple[_OutdatedMove, ...]:
    """Read cached ``mars outdated`` results without blocking; refresh in background if stale."""

    cache_path = _outdated_cache_path(mars_root)
    if cache_path is None:
        return ()
    lock_hash = _lock_sha256(mars_root)
    cache: _OutdatedCache | None = None
    try:
        raw = cache_path.read_text(encoding="utf-8")
        cache = _OutdatedCache.model_validate_json(raw)
    except (OSError, ValidationError):
        cache = None

    now = time.time()
    lock_matches = cache is not None and cache.lock_sha256 == lock_hash
    is_fresh = (
        lock_matches
        and cache is not None
        and (now - cache.checked_at) < _OUTDATED_CACHE_TTL_SECONDS
    )
    if not is_fresh:
        _spawn_outdated_refresh(mars_root, cache_path)
    if lock_matches and cache is not None:
        return cache.updates
    return ()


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
    lock_path = cache_path.with_suffix(".lock")
    with try_lock_file(lock_path, reentrant=False) as handle:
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
        if updates is None:
            return
        # If mars.lock changed while `mars outdated` ran, drop the now-stale snapshot.
        if _lock_sha256(mars_root) != lock_hash:
            return
        payload = _OutdatedCache(
            checked_at=time.time(),
            lock_sha256=lock_hash,
            updates=updates,
        )
        with suppress(OSError):
            atomic_write_text(
                cache_path,
                payload.model_dump_json() + "\n",
                durable=False,
                permissions=PRIVATE_FILE_MODE,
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
        source = row.get("source")
        locked = row.get("locked")
        updateable = row.get("updateable")
        latest = row.get("latest")
        if (
            not isinstance(source, str)
            or not isinstance(locked, str)
            or not isinstance(updateable, str)
            or not isinstance(latest, str)
        ):
            continue
        name = source.strip()
        locked_s = locked.strip()
        updateable_s = updateable.strip()
        latest_s = latest.strip()
        if not name or not locked_s or not updateable_s or not latest_s:
            continue
        if (
            "?" in (locked_s, updateable_s, latest_s)
            or "-" in (locked_s, updateable_s)
            or locked_s == updateable_s
        ):
            continue
        if name in seen:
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


def _run(root: Path, subcommand: Literal["sync", "upgrade"]) -> None:
    """Run ``meridian mars sync`` or ``upgrade`` with Mars's own output."""

    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), subcommand], executable=_executable()
        )
        result = execute_mars_passthrough(request, stdout=sys.stderr)
        if result.returncode == 0:
            return
        failure = f"exit code {result.returncode}, see above"
    except KeyboardInterrupt:
        _say("")
        failure = "interrupted"
    except SystemExit:
        # The passthrough printed why.
        failure = "see above"
    except (ValueError, OSError) as exc:
        failure = str(exc)
    _say(f"mars {subcommand} did not finish ({failure}). The launch goes on.")


def _executable() -> str:
    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError(MARS_NOT_FOUND)
    return executable


def _preview(
    root: Path,
    subcommand: Literal["sync", "upgrade"],
    *,
    progress: str = "",
    quiet_source_failure: bool | None = None,
) -> _Preview | None:
    """What a sync or an upgrade would change, or None when the check did not finish.

    When *quiet_source_failure* is True (the default for ``upgrade``), network/source failures and
    timeouts stay silent so an offline launch doesn't nag. When False (top-level ``sync``), cached
    packages need no network, so a source failure or timeout means a required package could not be
    downloaded and is reported before the launch goes on.
    """

    quiet = (subcommand == "upgrade") if quiet_source_failure is None else quiet_source_failure
    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), subcommand, "--diff"],
            executable=_executable(),
            output_format="json",
        )
        with _progress_line(progress):
            result = execute_mars_passthrough(request, run=_run_unattended)
        if result.returncode == 0:
            return _Preview.model_validate_json(result.stdout_text)
        if quiet and result.returncode == _MARS_SOURCE_FAILURE:
            return None
        failure = _failure_line(result)
    except subprocess.TimeoutExpired:
        if quiet:
            return None
        failure = f"timed out after {_CHECK_TIMEOUT_SECONDS}s"
    except SystemExit:
        return None
    except ValidationError:
        failure = "Mars's answer was not readable."
    except (ValueError, OSError) as exc:
        failure = str(exc)
    if not quiet:
        _say(f"mars sync did not finish ({failure}). The launch goes on.")
    else:
        _say(f"Could not check for Mars package updates: {failure}")
    return None


@contextmanager
def _progress_line(text: str) -> Generator[None]:
    """Show *text* on the terminal while the check runs. At the end the line is cleared, with
    any ``^C`` the terminal echoed on it."""

    if not text:
        yield
        return
    print(text, end="", file=sys.stderr, flush=True)
    try:
        yield
    finally:
        print("\r\x1b[K", end="", file=sys.stderr, flush=True)


def _failure_line(result: MarsPassthroughResult) -> str:
    try:
        message = _Failure.model_validate_json(result.stdout_text).error.message
    except ValidationError:
        message = ""
    return next(iter(message.splitlines()), "") or f"exit code {result.returncode}"


def _run_unattended(
    command: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    **_: object,
) -> subprocess.CompletedProcess[str]:
    """``subprocess.run`` for a check nobody asked for by name."""

    return _run_gated(command, cwd=cwd, env=env, timeout=_CHECK_TIMEOUT_SECONDS)


def _run_gated(
    command: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    timeout: float,
) -> subprocess.CompletedProcess[str]:
    """Run *command* unattended behind a ``LaunchGate`` so child ``git`` stops with ``mars``.

    Never asks for a password: no terminal, and git and ssh get no askpass program. The gate stops
    Mars and its git together, with SIGTERM first so git removes a half-made clone from Mars's
    cache, then SIGKILL. It does so on timeout, on early exit, and when Meridian dies, so nothing
    is left holding ``.mars/sync.lock``.
    """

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


def _ask(
    question: str,
    *,
    allow_sync_only: bool,
    no_action_note: str | None = None,
    timeout_note: str = "No answer, so nothing was changed; the launch goes on.",
) -> _Answer:
    """Enter means yes, and so does ``--yes``. Ctrl-C, Ctrl-D and no answer in time mean no: they
    skip the update, not the launch."""

    if get_global_options().yes:
        return "yes"
    if allow_sync_only:
        prompt = f"{question} [Y/s/n] (s = sync pinned only; no in {_ANSWER_TIMEOUT_SECONDS}s) "
    elif no_action_note:
        prompt = f"{question} [Y/n] ({no_action_note}; no in {_ANSWER_TIMEOUT_SECONDS}s) "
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
                _say(f"\n{timeout_note}")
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


__all__ = ["update_packages"]
