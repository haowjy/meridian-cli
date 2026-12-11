"""Content-addressed storage for resolved launch policy snapshots.

Policies live under ``<runtime_root>/policies/<sha256>.json`` so ``sessions.jsonl``
and ``spawns/*/state.json`` store a 64-byte hash instead of repeating ~22 KB of
inline skill and profile markdown on every turn.
"""

from __future__ import annotations

import hashlib
import json
import re
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path
from typing import cast

from pydantic import ValidationError

from meridian.lib.core.domain import TERMINAL_SPAWN_STATUSES
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.platform.atomic import (
    PRIVATE_FILE_MODE,
    atomic_replace,
    atomic_write_text,
    iter_atomic_temp_paths,
)
from meridian.lib.state.history_changes import HistoryChanges, HistorySource
from meridian.lib.state.paths import RuntimePaths
from meridian.lib.state.session_fold import SUPPORTED_SESSION_EVENT_VERSIONS
from meridian.lib.utils.json_shapes import json_object

_POLICY_HASH_RE = re.compile(r"^[0-9a-f]{64}$")
_INLINE_SNAPSHOT_NEEDLE = b'"launch_policy_snapshot"'
_SCAN_CHUNK_BYTES = 1024 * 1024
_POLICY_JOURNAL_EVENTS = frozenset({"start", "update"})


class LaunchPolicyUnavailable(ValueError):
    """A recorded ``launch_policy_hash`` could not be resolved to a verified snapshot."""


class _NoCompactionNeeded(Exception):
    """Internal control flow to abort an ``atomic_replace`` without modifying the target."""


def policy_path(runtime_root: Path, digest: str) -> Path:
    if not _POLICY_HASH_RE.fullmatch(digest):
        raise ValueError(f"Invalid launch policy hash: {digest!r}")
    return RuntimePaths.from_root_dir(runtime_root).policies_dir / f"{digest}.json"


def canonical_policy_json(snapshot: LaunchPolicySnapshot) -> str:
    return (
        json.dumps(
            snapshot.model_dump(mode="json"),
            separators=(",", ":"),
            sort_keys=True,
        )
        + "\n"
    )


def policy_digest(snapshot: LaunchPolicySnapshot) -> str:
    return hashlib.sha256(canonical_policy_json(snapshot).encode("utf-8")).hexdigest()


def _has_unknown_keys(raw: object, dumped: object) -> bool:
    """Return True if ``raw`` carries any nested dict key absent from ``dumped``."""
    if isinstance(raw, dict):
        if not isinstance(dumped, dict):
            return True
        raw_map = cast("dict[object, object]", raw)
        dumped_map = cast("dict[object, object]", dumped)
        for key, value in raw_map.items():
            if key not in dumped_map:
                return True
            if _has_unknown_keys(value, dumped_map[key]):
                return True
        return False
    if isinstance(raw, list):
        if not isinstance(dumped, list):
            return True
        raw_list = cast("list[object]", raw)
        dumped_list = cast("list[object]", dumped)
        if len(raw_list) != len(dumped_list):
            return True
        return any(_has_unknown_keys(a, b) for a, b in zip(raw_list, dumped_list, strict=True))
    return False


def write_policy(runtime_root: Path, snapshot: LaunchPolicySnapshot) -> str:
    """Persist ``snapshot`` atomically under ``policies/<sha256>.json`` and return its digest.

    Rewrites any existing file whose bytes do not hash to ``digest``.
    """
    payload = canonical_policy_json(snapshot)
    digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    path = policy_path(runtime_root, digest)
    needs_write = True
    try:
        existing = path.read_bytes()
    except OSError:
        existing = None
    if existing is not None and hashlib.sha256(existing).hexdigest() == digest:
        needs_write = False
    if needs_write:
        atomic_write_text(path, payload, permissions=PRIVATE_FILE_MODE)
    return digest


def read_policy(runtime_root: Path, digest: str | None) -> LaunchPolicySnapshot | None:
    """Read and digest-verify one content-addressed launch policy snapshot."""
    if not digest or not _POLICY_HASH_RE.fullmatch(digest):
        return None
    path = RuntimePaths.from_root_dir(runtime_root).policies_dir / f"{digest}.json"
    try:
        raw = path.read_bytes()
    except OSError:
        return None
    if hashlib.sha256(raw).hexdigest() != digest:
        return None
    try:
        return LaunchPolicySnapshot.model_validate_json(raw)
    except (ValidationError, ValueError):
        return None


def resolve_policy(
    runtime_root: Path,
    *,
    policy_hash: str | None,
    inline: LaunchPolicySnapshot | None,
    strict: bool = False,
) -> LaunchPolicySnapshot | None:
    """Resolve a stored policy, verifying its digest when referenced by hash.

    When ``strict=True`` and a ``policy_hash`` was recorded but no verified blob or
    inline copy is recoverable, raises ``LaunchPolicyUnavailable`` instead of
    silently pretending the launch had no policy.
    """
    if policy_hash is None:
        return inline
    resolved = read_policy(runtime_root, policy_hash)
    if resolved is not None:
        return resolved
    if inline is not None and (not strict or policy_digest(inline) == policy_hash):
        return inline
    if strict:
        expected = RuntimePaths.from_root_dir(runtime_root).policies_dir / f"{policy_hash}.json"
        raise LaunchPolicyUnavailable(
            f"Recorded launch policy {policy_hash} is missing or failed integrity check at "
            f"{expected}; exact policy replay cannot continue."
        )
    return None


def _file_contains_needle(path: Path, needle: bytes) -> bool:
    overlap = len(needle) - 1
    tail = b""
    try:
        with path.open("rb") as handle:
            while chunk := handle.read(_SCAN_CHUNK_BYTES):
                if needle in (tail + chunk):
                    return True
                tail = chunk[-overlap:] if overlap > 0 else b""
    except OSError:
        return False
    return False


@dataclass(frozen=True)
class PolicyCompactionStats:
    session_rows: int = 0
    spawn_files: int = 0
    deferred_spawns: int = 0
    deferred_session_rows: int = 0
    conflicting_spawns: int = 0
    conflicting_session_rows: int = 0

    @property
    def total(self) -> int:
        return self.session_rows + self.spawn_files

    @property
    def conflicting_total(self) -> int:
        return self.conflicting_spawns + self.conflicting_session_rows


def compact_inline_policies(runtime_root: Path) -> PolicyCompactionStats:
    """Extract legacy inline ``launch_policy_snapshot`` blobs into ``policies/<sha256>.json``.

    Crash-safe and live-writer-safe:
    - Only terminal spawns whose launch lock is uncontended are compacted, so a running
      older-build runner never has its own row upgraded to state v5 under it.
    - Open session generations and chats belonging to active/busy spawns are left inline
      in ``sessions.jsonl`` until they finish.
    - Unrecognized, unsupported-version, lossy, corrupt, or hash-conflicting rows are
      copied verbatim.
    - Staged ``sessions.jsonl`` rewrites are created mode ``0600`` before writing byte 1.
    """
    spawn_files, deferred_spawns, conflicting_spawns, protected_chats = _compact_spawn_states(
        runtime_root
    )
    session_rows, deferred_session_rows, conflicting_session_rows = _compact_sessions_journal(
        runtime_root,
        protected_chats=protected_chats,
    )
    return PolicyCompactionStats(
        session_rows=session_rows,
        spawn_files=spawn_files,
        deferred_spawns=deferred_spawns,
        deferred_session_rows=deferred_session_rows,
        conflicting_spawns=conflicting_spawns,
        conflicting_session_rows=conflicting_session_rows,
    )


def _open_session_chats(runtime_root: Path) -> set[str]:
    """Return chat IDs with any open generation under the authoritative session fold."""
    from meridian.lib.state import session_store

    return {
        record.chat_id
        for record in session_store.list_session_generations(runtime_root)
        if record.stopped_at is None
    }


def _active_or_busy_spawn_chats(runtime_root: Path) -> set[str]:
    """Collect chat IDs owned by any active or launch-locked spawn, regardless of inline policy."""
    from meridian.lib.state.launch_lock import try_exclusive
    from meridian.lib.state.spawn.repository import scan_spawn_ids

    spawns_dir = RuntimePaths.from_root_dir(runtime_root).spawns_dir
    if not spawns_dir.is_dir():
        return set()
    protected: set[str] = set()
    for spawn_id in scan_spawn_ids(spawns_dir):
        state_path = spawns_dir / spawn_id / "state.json"
        with try_exclusive(runtime_root, spawn_id) as locked:
            if locked is False:
                protected.update(_lenient_spawn_chats(state_path))
                continue
            try:
                parsed = json_object(json.loads(state_path.read_text(encoding="utf-8")))
            except (OSError, ValueError):
                continue
            if parsed is None:
                continue
            status = parsed.get("status")
            if not isinstance(status, str) or status not in TERMINAL_SPAWN_STATUSES:
                for field in ("chat_id", "current_chat_id", "owner_chat_id"):
                    value = parsed.get(field)
                    if isinstance(value, str) and value:
                        protected.add(value)
    return protected


def _lenient_spawn_chats(state_path: Path) -> set[str]:
    chats: set[str] = set()
    try:
        parsed = json_object(json.loads(state_path.read_text(encoding="utf-8")))
    except (OSError, ValueError):
        return chats
    if parsed is None:
        return chats
    for field in ("chat_id", "current_chat_id", "owner_chat_id"):
        value = parsed.get(field)
        if isinstance(value, str) and value:
            chats.add(value)
    return chats


def _compact_sessions_journal(
    runtime_root: Path,
    *,
    protected_chats: frozenset[str] = frozenset(),
) -> tuple[int, int, int]:
    from meridian.lib.state.session_store import session_writes

    sessions_path = RuntimePaths.from_root_dir(runtime_root).sessions_jsonl
    if not sessions_path.is_file() or not _file_contains_needle(
        sessions_path, _INLINE_SNAPSHOT_NEEDLE
    ):
        return 0, 0, 0

    # Check active/busy spawn ownership outside ``session_writes()`` to keep lock order
    # (launch.lock -> mutation_lock -> sessions_flock).
    spawn_protected = set(protected_chats) | _active_or_busy_spawn_chats(runtime_root)

    with session_writes(runtime_root):
        for stale_tmp in iter_atomic_temp_paths(runtime_root, sessions_path.name):
            with suppress(OSError):
                stale_tmp.unlink()
        if not sessions_path.is_file() or not _file_contains_needle(
            sessions_path, _INLINE_SNAPSHOT_NEEDLE
        ):
            return 0, 0, 0
        protected = spawn_protected | _open_session_chats(runtime_root)
        compacted = 0
        deferred = 0
        conflicting = 0
        try:
            with atomic_replace(
                sessions_path,
                mode="wb",
                encoding=None,
                durable=True,
                permissions=PRIVATE_FILE_MODE,
            ) as dst:
                with sessions_path.open("rb") as src:
                    for raw_line in src:
                        if _INLINE_SNAPSHOT_NEEDLE not in raw_line:
                            dst.write(raw_line)
                            continue
                        try:
                            parsed = json_object(json.loads(raw_line))
                        except (UnicodeDecodeError, ValueError):
                            dst.write(raw_line)
                            continue
                        if parsed is None or "launch_policy_snapshot" not in parsed:
                            dst.write(raw_line)
                            continue
                        version = parsed.get("v")
                        event_kind = parsed.get("event")
                        if (
                            not isinstance(version, int)
                            or isinstance(version, bool)
                            or version not in SUPPORTED_SESSION_EVENT_VERSIONS
                            or not isinstance(event_kind, str)
                            or event_kind not in _POLICY_JOURNAL_EVENTS
                        ):
                            dst.write(raw_line)
                            continue
                        chat_id = parsed.get("chat_id")
                        if isinstance(chat_id, str) and chat_id in protected:
                            dst.write(raw_line)
                            deferred += 1
                            continue
                        snap = parsed["launch_policy_snapshot"]
                        if snap is None:
                            updated = dict(parsed)
                            updated.pop("launch_policy_snapshot", None)
                            dst.write(
                                (
                                    json.dumps(updated, separators=(",", ":"), sort_keys=True)
                                    + "\n"
                                ).encode("utf-8")
                            )
                            compacted += 1
                            continue
                        snap_obj = json_object(snap)
                        if snap_obj is None:
                            dst.write(raw_line)
                            continue
                        try:
                            validated = LaunchPolicySnapshot.model_validate(snap_obj)
                        except ValidationError:
                            dst.write(raw_line)
                            continue
                        if _has_unknown_keys(snap_obj, validated.model_dump(mode="json")):
                            dst.write(raw_line)
                            continue
                        inline_digest = policy_digest(validated)
                        existing_hash = parsed.get("launch_policy_hash")
                        if existing_hash is not None and existing_hash != inline_digest:
                            dst.write(raw_line)
                            conflicting += 1
                            continue
                        digest = write_policy(runtime_root, validated)
                        if read_policy(runtime_root, digest) is None:
                            dst.write(raw_line)
                            continue
                        updated = dict(parsed)
                        updated.pop("launch_policy_snapshot", None)
                        updated["launch_policy_hash"] = digest
                        dst.write(
                            (
                                json.dumps(updated, separators=(",", ":"), sort_keys=True) + "\n"
                            ).encode("utf-8")
                        )
                        compacted += 1
                if compacted == 0:
                    raise _NoCompactionNeeded()
                HistoryChanges(runtime_root).mark(HistorySource(kind="sessions"))
        except _NoCompactionNeeded:
            return 0, deferred, conflicting
        return compacted, deferred, conflicting


def _spawn_inline_policy_is_lossless(state_path: Path) -> bool:
    try:
        parsed = json_object(json.loads(state_path.read_text(encoding="utf-8")))
    except (OSError, ValueError):
        return False
    if parsed is None:
        return False
    snap = parsed.get("launch_policy_snapshot")
    if snap is None:
        return True
    snap_obj = json_object(snap)
    if snap_obj is None:
        return False
    try:
        validated = LaunchPolicySnapshot.model_validate(snap_obj)
    except ValidationError:
        return False
    return not _has_unknown_keys(snap_obj, validated.model_dump(mode="json"))


def _compact_spawn_states(runtime_root: Path) -> tuple[int, int, int, frozenset[str]]:
    from meridian.lib.state.launch_lock import try_exclusive
    from meridian.lib.state.spawn.model import SpawnRecord
    from meridian.lib.state.spawn.repository import (
        Applied,
        Decline,
        Declined,
        SpawnStateQuarantined,
        scan_spawn_ids,
        write_state_locked,
    )

    spawns_dir = RuntimePaths.from_root_dir(runtime_root).spawns_dir
    if not spawns_dir.is_dir():
        return 0, 0, 0, frozenset()
    compacted = 0
    deferred = 0
    conflicting = 0
    protected_chats: set[str] = set()
    for spawn_id in scan_spawn_ids(spawns_dir):
        state_path = spawns_dir / spawn_id / "state.json"
        if not _file_contains_needle(state_path, _INLINE_SNAPSHOT_NEEDLE):
            continue
        with try_exclusive(runtime_root, spawn_id) as locked:
            if locked is False:
                deferred += 1
                protected_chats.update(_lenient_spawn_chats(state_path))
                continue
            if not _spawn_inline_policy_is_lossless(state_path):
                continue

            def _extract(current: SpawnRecord) -> SpawnRecord | Decline:
                if current.status not in TERMINAL_SPAWN_STATUSES:
                    return Decline("active_spawn")
                if current.launch_policy_snapshot is None:
                    # Drop literal ``"launch_policy_snapshot": null`` so future runs
                    # skip this file on the fast byte scan.
                    return current
                inline_digest = policy_digest(current.launch_policy_snapshot)
                if (
                    current.launch_policy_hash is not None
                    and current.launch_policy_hash != inline_digest
                ):
                    return Decline("conflicting_policy_reference")
                digest = write_policy(runtime_root, current.launch_policy_snapshot)
                if read_policy(runtime_root, digest) is None:
                    return Decline("policy_unverifiable")
                return current.model_copy(
                    update={
                        "launch_policy_hash": digest,
                        "launch_policy_snapshot": None,
                    }
                )

            try:
                outcome = write_state_locked(
                    spawns_dir,
                    spawn_id,
                    _extract,
                    allow_terminal_overwrite=True,
                )
            except (SpawnStateQuarantined, OSError, ValueError):
                continue
            if isinstance(outcome, Applied):
                compacted += 1
            elif isinstance(outcome, Declined):
                if outcome.reason == "active_spawn":
                    deferred += 1
                    for chat in (
                        outcome.snapshot.chat_id,
                        outcome.snapshot.current_chat_id,
                        outcome.snapshot.owner_chat_id,
                    ):
                        if chat:
                            protected_chats.add(chat)
                elif outcome.reason == "conflicting_policy_reference":
                    conflicting += 1
    return compacted, deferred, conflicting, frozenset(protected_chats)
