"""Retained evidence used by explicit native-session repair."""

from __future__ import annotations

import os
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from pathlib import Path
from typing import cast
from uuid import UUID

from meridian.lib.state.event_store import read_events
from meridian.lib.state.native_identity import (
    NativeSessionEvidence,
)
from meridian.lib.state.paths import LAUNCH_FILE_NAMES, LaunchPaths
from meridian.lib.state.retention_archive import read_archived_member, read_receipts
from meridian.lib.state.session_store import (
    SessionRecord,
)
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn.repository import (
    SpawnStateQuarantined,
    read_prompt,
    read_state,
    scan_spawn_ids,
)

TIME_SLACK = timedelta(seconds=120)


def normalize_text(text: str) -> str:
    return " ".join(text.split())


@dataclass
class RetainedChatFacts:
    """A chat's retained spawn mapping, cwds, time windows and proof texts."""

    spawn_ids: set[str] = field(default_factory=lambda: set[str]())
    session_dirs: set[Path] = field(default_factory=lambda: set[Path]())
    cwds: set[str] = field(default_factory=lambda: set[str]())
    windows: list[tuple[datetime, datetime]] = field(
        default_factory=lambda: list[tuple[datetime, datetime]]()
    )
    prompts: set[str] = field(default_factory=lambda: set[str]())  # whitespace-normalized

    def add_cwds(self, *values: str | None) -> None:
        self.cwds.update(os.path.normpath(value) for value in values if value)

    def add_window(self, start: str | None, stop: str | None) -> None:
        from meridian.lib.harness.legacy_native_stores import parse_instant

        begin = parse_instant(start)
        if begin is not None:
            # An unrecorded stop only admits sessions created near the start.
            end = parse_instant(stop) or begin
            self.windows.append((begin - TIME_SLACK, end + TIME_SLACK))

    def add_spawn(self, spawn: SpawnRecord) -> None:
        self.spawn_ids.add(str(spawn.id))
        self.add_cwds(spawn.execution_cwd, spawn.task_cwd, spawn.control_root)
        stop = spawn.terminal.finished_at if spawn.terminal else spawn.last_attempt_exited_at
        self.add_window(spawn.started_at, stop)

    def add_texts(self, prompt: str | None, runtime_meta: str | None) -> None:
        if prompt and prompt.strip():
            self.prompts.add(normalize_text(prompt))
        from meridian.lib.harness.legacy_native_stores import pi_recorded_session_dir

        session_dir = pi_recorded_session_dir(runtime_meta)
        if session_dir is not None:
            self.session_dirs.add(session_dir)

    def cwd_matches(self, cwd: str | None) -> bool:
        return cwd is not None and os.path.normpath(cwd) in self.cwds

    def time_matches(self, instant: datetime | None) -> bool:
        return instant is not None and any(lo <= instant <= hi for lo, hi in self.windows)

    def prompt_matches(self, evidence: NativeSessionEvidence) -> bool | None:
        """None when no prompt was retained; ambiguous retained prompts never match."""
        if not self.prompts:
            return None
        return (
            len(self.prompts) == 1
            and evidence.first_user is not None
            and normalize_text(evidence.first_user) in self.prompts
        )


def configured_archive_destination(project_root: Path) -> Path | None:
    """The configured archive remount, so reclaimed spawns' retained files stay readable."""
    try:
        from meridian.lib.config.loader import load_config

        configured = load_config(project_root).history.archive.destination
    except Exception:
        return None
    return Path(configured).expanduser() if configured else None


def _read_text(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None


def retained_chat_facts(
    runtime_root: Path,
    chats: dict[str, SessionRecord],
    *,
    archive_destination: Path | None = None,
) -> dict[str, RetainedChatFacts]:
    """Map chats to spawns through session records, spawn dirs and the archive catalog.

    Spawn dirs reclaimed by retention still map through ``sessions.jsonl``
    ``spawn_id`` and archive receipts; their prompt, report and Pi runtime
    metadata are read from the archived record when its ZIP is reachable.
    """
    facts = {chat_id: RetainedChatFacts() for chat_id in chats}
    if not facts:
        return facts
    for chat_id, record in chats.items():
        fact = facts[chat_id]
        fact.add_cwds(record.execution_cwd, record.task_cwd, record.control_root)
        fact.add_window(record.started_at, record.stopped_at)
        if record.spawn_id:
            fact.spawn_ids.add(record.spawn_id)
    # Raw journal rows keep cwds and spawn IDs that the fold replaced.
    for event in read_events(runtime_root / "sessions.jsonl", lambda row: row):
        raw = event.get("record", event)
        if not isinstance(raw, dict):
            continue
        row = cast("dict[str, object]", raw)
        fact = facts.get(str(row.get("chat_id")))
        if fact is None:
            continue
        fact.add_cwds(
            *(
                value
                for key in ("execution_cwd", "task_cwd", "control_root")
                if isinstance(value := row.get(key), str)
            )
        )
        if isinstance(spawn_id := row.get("spawn_id"), str) and spawn_id:
            fact.spawn_ids.add(spawn_id)
    spawns_dir = runtime_root / "spawns"
    local: set[str] = set()
    for spawn_id in scan_spawn_ids(spawns_dir):
        try:
            spawn = read_state(spawns_dir, spawn_id, include_prompt=False)
        except (SpawnStateQuarantined, OSError, ValueError):
            continue
        fact = facts.get(str(spawn.chat_id)) if spawn is not None and spawn.chat_id else None
        if spawn is None or fact is None:
            continue
        local.add(spawn_id)
        fact.add_spawn(spawn)
        launch = LaunchPaths.for_row(runtime_root, spawn)
        fact.add_texts(
            read_prompt(launch),
            _read_text(launch.pi_runtime_meta),
        )
    try:
        receipts = read_receipts(runtime_root)
    except (OSError, ValueError):
        receipts = ()
    archived: dict[UUID, SpawnRecord] = {}
    for receipt in receipts:
        for archived_record in receipt.records:
            state = archived_record.state
            if state.chat_id and str(state.chat_id) in facts and state.id not in local:
                archived.setdefault(archived_record.history_id, state)
    for history_id, state in archived.items():
        fact = facts[str(state.chat_id)]
        fact.add_spawn(state)
        texts = [
            read_archived_member(receipts, history_id, name, destination=archive_destination)
            for name in (
                LAUNCH_FILE_NAMES.starting_prompt,
                LAUNCH_FILE_NAMES.pi_runtime_meta,
            )
        ]
        fact.add_texts(*(text.decode("utf-8", "replace") if text else None for text in texts))
    return facts
