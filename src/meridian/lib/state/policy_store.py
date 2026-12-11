"""Content-addressed storage for resolved launch policy snapshots.

Policies live under ``<runtime_root>/policies/<sha256>.json`` so ``sessions.jsonl``
and ``spawns/*/state.json`` store a 64-byte hash instead of repeating ~22 KB of
inline skill and profile markdown on every turn.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path

from pydantic import ValidationError

from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text, fsync_directory
from meridian.lib.state.history_changes import HistoryChanges, HistorySource
from meridian.lib.state.paths import RuntimePaths
from meridian.lib.utils.json_shapes import json_object

_POLICY_HASH_RE = re.compile(r"^[0-9a-f]{64}$")
_INLINE_SNAPSHOT_NEEDLE = b'"launch_policy_snapshot"'
_SCAN_CHUNK_BYTES = 1024 * 1024


def policy_path(runtime_root: Path, digest: str) -> Path:
    if not _POLICY_HASH_RE.fullmatch(digest):
        raise ValueError(f"Invalid launch policy hash: {digest!r}")
    return RuntimePaths.from_root_dir(runtime_root).policies_dir / f"{digest}.json"


def write_policy(runtime_root: Path, snapshot: LaunchPolicySnapshot) -> str:
    """Persist ``snapshot`` atomically under ``policies/<sha256>.json`` and return its digest."""
    payload = (
        json.dumps(
            snapshot.model_dump(mode="json"),
            separators=(",", ":"),
            sort_keys=True,
        )
        + "\n"
    )
    digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    path = policy_path(runtime_root, digest)
    if not path.is_file():
        atomic_write_text(path, payload, permissions=PRIVATE_FILE_MODE)
    return digest


def read_policy(runtime_root: Path, digest: str | None) -> LaunchPolicySnapshot | None:
    """Read one content-addressed launch policy snapshot, returning None if absent or invalid."""
    if not digest or not _POLICY_HASH_RE.fullmatch(digest):
        return None
    path = RuntimePaths.from_root_dir(runtime_root).policies_dir / f"{digest}.json"
    try:
        return LaunchPolicySnapshot.model_validate_json(path.read_bytes())
    except (OSError, ValidationError, ValueError):
        return None


def resolve_policy(
    runtime_root: Path,
    *,
    policy_hash: str | None,
    inline: LaunchPolicySnapshot | None,
) -> LaunchPolicySnapshot | None:
    """Resolve a stored policy, preferring content-addressed hash with legacy inline fallback."""
    if policy_hash is not None:
        resolved = read_policy(runtime_root, policy_hash)
        if resolved is not None:
            return resolved
    return inline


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

    @property
    def total(self) -> int:
        return self.session_rows + self.spawn_files


def compact_inline_policies(runtime_root: Path) -> PolicyCompactionStats:
    """Extract legacy inline ``launch_policy_snapshot`` blobs into ``policies/<sha256>.json``.

    Crash-safe: every policy file is atomically written before replacing ``sessions.jsonl``
    or updating any ``spawns/<id>/state.json``. Unrecognized or corrupt rows are copied
    verbatim. Already-compacted files are skipped with a fast byte check.
    """
    session_rows = _compact_sessions_journal(runtime_root)
    spawn_files = _compact_spawn_states(runtime_root)
    return PolicyCompactionStats(session_rows=session_rows, spawn_files=spawn_files)


def _compact_sessions_journal(runtime_root: Path) -> int:
    from meridian.lib.state.session_store import session_writes

    sessions_path = RuntimePaths.from_root_dir(runtime_root).sessions_jsonl
    if not sessions_path.is_file() or not _file_contains_needle(
        sessions_path, _INLINE_SNAPSHOT_NEEDLE
    ):
        return 0

    with session_writes(runtime_root):
        if not sessions_path.is_file() or not _file_contains_needle(
            sessions_path, _INLINE_SNAPSHOT_NEEDLE
        ):
            return 0
        tmp_path = runtime_root / f".sessions.jsonl.compact.{os.getpid()}.tmp"
        compacted = 0
        try:
            with sessions_path.open("rb") as src, tmp_path.open("wb") as dst:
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
                    snap = parsed["launch_policy_snapshot"]
                    if snap is None:
                        updated = dict(parsed)
                        updated.pop("launch_policy_snapshot", None)
                        dst.write(
                            (
                                json.dumps(updated, separators=(",", ":"), sort_keys=True) + "\n"
                            ).encode("utf-8")
                        )
                        compacted += 1
                        continue
                    try:
                        validated = LaunchPolicySnapshot.model_validate(snap)
                    except ValidationError:
                        dst.write(raw_line)
                        continue
                    digest = write_policy(runtime_root, validated)
                    updated = dict(parsed)
                    updated.pop("launch_policy_snapshot", None)
                    if not updated.get("launch_policy_hash"):
                        updated["launch_policy_hash"] = digest
                    dst.write(
                        (json.dumps(updated, separators=(",", ":"), sort_keys=True) + "\n").encode(
                            "utf-8"
                        )
                    )
                    compacted += 1
                dst.flush()
                os.fsync(dst.fileno())
            if compacted > 0:
                os.chmod(tmp_path, PRIVATE_FILE_MODE)
                HistoryChanges(runtime_root).mark(HistorySource(kind="sessions"))
                os.replace(tmp_path, sessions_path)
                fsync_directory(runtime_root)
            else:
                tmp_path.unlink(missing_ok=True)
        except Exception:
            with suppress(OSError):
                tmp_path.unlink(missing_ok=True)
            raise
        return compacted


def _compact_spawn_states(runtime_root: Path) -> int:
    from meridian.lib.state.spawn.model import SpawnRecord
    from meridian.lib.state.spawn.repository import (
        Applied,
        Decline,
        SpawnStateQuarantined,
        scan_spawn_ids,
        write_state_locked,
    )

    spawns_dir = RuntimePaths.from_root_dir(runtime_root).spawns_dir
    if not spawns_dir.is_dir():
        return 0
    compacted = 0
    for spawn_id in scan_spawn_ids(spawns_dir):
        state_path = spawns_dir / spawn_id / "state.json"
        if not _file_contains_needle(state_path, _INLINE_SNAPSHOT_NEEDLE):
            continue

        def _extract(current: SpawnRecord) -> SpawnRecord | Decline:
            if current.launch_policy_snapshot is None:
                # Re-serialize to drop literal ``"launch_policy_snapshot": null`` keys
                # so subsequent compaction runs skip this file on the fast byte scan.
                return current
            digest = write_policy(runtime_root, current.launch_policy_snapshot)
            return current.model_copy(
                update={
                    "launch_policy_hash": current.launch_policy_hash or digest,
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
    return compacted
