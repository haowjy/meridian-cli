from __future__ import annotations

import json
import os
import re
import stat
import uuid
from collections.abc import Iterator, Mapping
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Literal, cast

from pydantic import BaseModel, ConfigDict, Field, ValidationError

from meridian.lib.platform import expand_home_path, get_home_path
from meridian.lib.platform.atomic import atomic_replace

CODEX_ROLLOUT_FILENAME_RE = re.compile(
    r"^rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-(?P<session_id>[0-9a-fA-F-]{36})\.jsonl$"
)


class _SessionMetaPayload(BaseModel):
    model_config = ConfigDict(extra="ignore", strict=True)

    id: str = Field(min_length=1)


class _SessionMetaHeader(BaseModel):
    model_config = ConfigDict(extra="ignore", strict=True)

    type: Literal["session_meta"]
    payload: _SessionMetaPayload


def _rewritten_session_meta(line: bytes, new_session_id: str) -> bytes:
    try:
        payload_obj = json.loads(line)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise RuntimeError("Codex rollout first line is not valid JSON.") from exc
    if not isinstance(payload_obj, dict):
        raise RuntimeError("Codex rollout first line must be a JSON object.")
    payload_dict = cast("dict[str, object]", payload_obj)
    payload = payload_dict.get("payload")
    if payload_dict.get("type") != "session_meta" or not isinstance(payload, dict):
        raise RuntimeError("Codex rollout first line must be a session_meta payload.")
    cast("dict[str, object]", payload)["id"] = new_session_id
    return (json.dumps(payload_dict) + "\n").encode()


def materialize_fork_rollout(*, source_path: Path, target_path: Path, new_session_id: str) -> None:
    """Publish a line-valid snapshot of a possibly live Codex rollout."""

    with source_path.open("rb") as source_handle:
        source_stat = os.fstat(source_handle.fileno())
        remaining = source_stat.st_size
        source_mode = stat.S_IMODE(source_stat.st_mode)
        with atomic_replace(
            target_path,
            mode="wb",
            encoding=None,
            permissions=source_mode,
        ) as target_handle:
            line_number = 0
            while remaining > 0:
                line = source_handle.readline(remaining)
                if not line:
                    break
                remaining -= len(line)
                if not line.endswith(b"\n"):
                    break
                line_number += 1
                if line_number == 1:
                    target_handle.write(_rewritten_session_meta(line, new_session_id))
                    continue
                try:
                    json.loads(line)
                except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                    raise RuntimeError(
                        f"Codex rollout line {line_number} is not valid JSON."
                    ) from exc
                target_handle.write(line)
            if line_number == 0:
                raise RuntimeError(f"Codex rollout has no complete records: {source_path}")


def resolve_codex_home(launch_env: Mapping[str, str]) -> Path:
    codex_home = launch_env.get("CODEX_HOME", "").strip()
    if codex_home:
        return expand_home_path(codex_home, env=launch_env)

    return get_home_path(env=launch_env) / ".codex"


def resolve_rollout_session_id(
    path: Path,
    project_root: Path,
    *,
    allow_bootstrap_only: bool = False,
) -> str | None:
    session_id: str | None = None
    saw_assistant_message = False
    saw_turn_aborted = False
    resolved_project_root = project_root.resolve()

    try:
        with path.open("r", encoding="utf-8", errors="ignore") as handle:
            for line in handle:
                try:
                    payload_obj = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if not isinstance(payload_obj, dict):
                    continue
                payload = cast("dict[str, object]", payload_obj)
                payload_type = payload.get("type")
                if not isinstance(payload_type, str):
                    continue

                if payload_type == "session_meta":
                    raw_meta = payload.get("payload")
                    if not isinstance(raw_meta, dict):
                        continue
                    meta = cast("dict[str, object]", raw_meta)
                    candidate_session_id = meta.get("id")
                    cwd = meta.get("cwd")
                    if (
                        not isinstance(candidate_session_id, str)
                        or not candidate_session_id.strip()
                    ):
                        continue
                    if not isinstance(cwd, str):
                        continue
                    try:
                        if Path(cwd).expanduser().resolve() != resolved_project_root:
                            return None
                    except OSError:
                        continue
                    session_id = candidate_session_id.strip()
                    if allow_bootstrap_only:
                        return session_id
                    continue

                if payload_type == "response_item":
                    raw_item = payload.get("payload")
                    if not isinstance(raw_item, dict):
                        continue
                    item = cast("dict[str, object]", raw_item)
                    if item.get("type") == "message" and item.get("role") == "assistant":
                        saw_assistant_message = True
                    continue

                if payload_type == "event_msg":
                    raw_event = payload.get("payload")
                    if isinstance(raw_event, dict):
                        event_payload = cast("dict[str, object]", raw_event)
                        if event_payload.get("type") == "turn_aborted":
                            saw_turn_aborted = True
                    continue

                if payload_type == "turn_aborted":
                    saw_turn_aborted = True
    except OSError:
        return None

    if session_id is None:
        return None
    if saw_turn_aborted and not saw_assistant_message:
        return None
    return session_id


def find_attachable_rollout_session_id(
    *,
    codex_home: Path,
    project_root: Path,
    session_id: str | None = None,
) -> str | None:
    sessions_root = codex_home / "sessions"
    if not sessions_root.is_dir():
        return None

    normalized_session_id = session_id.strip() if session_id is not None else ""
    paths = (
        rollout_candidates(sessions_root, normalized_session_id)
        if normalized_session_id
        else (
            path
            for path in sessions_root.rglob("rollout-*.jsonl")
            if CODEX_ROLLOUT_FILENAME_RE.match(path.name) is not None
        )
    )
    candidates: list[tuple[float, Path]] = []
    for candidate in paths:
        try:
            modified_at = candidate.stat().st_mtime
        except OSError:
            continue
        candidates.append((modified_at, candidate))

    for _, path in sorted(candidates, key=lambda item: item[0], reverse=True):
        resolved = resolve_rollout_session_id(path, project_root, allow_bootstrap_only=True)
        if resolved is None:
            continue
        if normalized_session_id and resolved != normalized_session_id:
            continue
        return resolved
    return None


def resolve_exact_rollout(session_id: str, matches: list[Path]) -> Path | None:
    """Validate the unique exact-ID candidate, shared by live reads and import."""
    from meridian.lib.state.native_identity import (
        NativeEntryMismatch,
        NativeKeyFields,
        NativeSessionUnavailable,
    )

    if not matches:
        return None

    if len(matches) > 1:
        raise NativeSessionUnavailable(session_id, "ambiguous_native_file")
    source = matches[0]
    try:
        with source.open(encoding="utf-8") as handle:
            header = json.loads(handle.readline())
    except (OSError, UnicodeError, ValueError) as exc:
        raise NativeSessionUnavailable(session_id, "missing") from exc
    try:
        observed = _SessionMetaHeader.model_validate(header).payload.id
    except ValidationError:
        raise NativeSessionUnavailable(session_id, "missing") from None
    if observed != session_id:
        raise NativeEntryMismatch(
            NativeKeyFields("codex", None, session_id),
            NativeKeyFields("codex", None, str(observed)),
        )
    return source


def _rollout_day_dirs(sessions_root: Path, session_id: str) -> list[Path] | None:
    # Codex files a rollout under `YYYY/MM/DD` of the local time it created the
    # thread, and a UUIDv7 thread ID carries that moment in UTC: the local date is
    # the UTC date or one day either side. Older Codex builds and Meridian's own
    # forks use other UUID versions, which carry no date (None: scan the tree).
    try:
        parsed = uuid.UUID(session_id)
        if parsed.version != 7:
            return None
        created = datetime.fromtimestamp((parsed.int >> 80) / 1000, UTC).date()
        days = [created + timedelta(days=offset) for offset in (-1, 0, 1)]
    except (ValueError, OverflowError):  # not a UUID, or a date past year 9999
        return None
    return [sessions_root / f"{day:%Y}" / f"{day:%m}" / f"{day:%d}" for day in days]


def rollout_candidates(sessions_root: Path, session_id: str) -> Iterator[Path]:
    """Rollout files under `sessions_root` whose name carries exactly `session_id`."""
    pattern = f"rollout-*-{session_id}.jsonl"
    day_dirs = _rollout_day_dirs(sessions_root, session_id)
    paths = (
        sessions_root.rglob(pattern)
        if day_dirs is None
        else (path for day_dir in day_dirs for path in day_dir.glob(pattern))
    )
    return (path for path in paths if CODEX_ROLLOUT_FILENAME_RE.match(path.name) is not None)


def find_rollout(sessions_root: Path, session_id: str) -> Path | None:
    return resolve_exact_rollout(session_id, list(rollout_candidates(sessions_root, session_id)))
