from __future__ import annotations

from dataclasses import dataclass, field
from typing import Literal

from meridian.lib.harness.plugin_hosted import holds_row, is_plugin_hosted
from meridian.lib.ops.runtime import resolve_roots_for_read
from meridian.lib.state.session_store import (
    SessionRecord,
    chat_record,
    is_session_lease_owner_alive,
)


@dataclass(frozen=True)
class Resume:
    chat_id: str
    kind: Literal["resume"] = field(default="resume", init=False)


@dataclass(frozen=True)
class Fork:
    chat_id: str
    kind: Literal["fork"] = field(default="fork", init=False)


@dataclass(frozen=True)
class StartFrom:
    """Eligibility: a fresh primary session may be started with ``--from chat_id``."""

    chat_id: str
    kind: Literal["start-from"] = field(default="start-from", init=False)


@dataclass(frozen=True)
class StartFromLaunch:
    """What the picker returns for start-from: the source chat plus the launch inputs."""

    chat_id: str
    agent: str
    model: str
    work_id: str
    prompt: str
    kind: Literal["start-from"] = field(default="start-from", init=False)


@dataclass(frozen=True)
class Blocked:
    reason: str
    kind: Literal["blocked"] = field(default="blocked", init=False)


type SessionReentryDecision = Resume | Fork | Blocked
type StartFromDecision = StartFrom | Blocked
# What the picker returns and the exec handoff accepts.
type Launch = Resume | Fork | StartFromLaunch


def _has_harness_session(record: SessionRecord) -> bool:
    return bool((record.harness_session_id or "").strip())


def record_reentry(record: SessionRecord, *, live: bool) -> SessionReentryDecision:
    """How a primary's chat ``record`` can be re-entered; ``live`` when its lease is held."""

    if record.record_mode == "historical":
        return Blocked("historical record; read-only, cannot resume or fork")
    if record.native_key() is None:
        return Blocked("unbound native session; cannot resume or fork")
    if not _has_harness_session(record):
        return Blocked("no harness session recorded; cannot resume or fork")
    if is_plugin_hosted(record.harness):
        # Resuming starts the plugin-held command; a chat whose plugin still holds it is open in a
        # terminal, and a fork of it would be a conversation Meridian cannot create.
        if live:
            if holds_row(record):
                return Blocked(f"open in {record.harness} already; close it there, then resume")
            return Blocked("running already; wait for it to finish, then resume")
        return Resume(record.chat_id)
    if live:
        return Fork(record.chat_id)
    return Resume(record.chat_id)


def decide_start_from(record: SessionRecord) -> StartFromDecision:
    """``--from`` reads recorded state only, so running, stopped, restored and historical chats
    all qualify."""

    if not _has_harness_session(record):
        return Blocked("no harness session recorded; cannot start from it")
    return StartFrom(record.chat_id)


def resolve_session_reentry(project_root: str, chat_id: str) -> SessionReentryDecision:

    roots = resolve_roots_for_read(project_root)
    if roots is None:
        return Blocked("session is no longer available")
    record = chat_record(roots.runtime_root, chat_id)
    if record is None or record.kind != "primary":
        return Blocked("session is no longer available")
    return record_reentry(record, live=is_session_lease_owner_alive(roots.runtime_root, chat_id))


__all__ = [
    "Blocked",
    "Fork",
    "Launch",
    "Resume",
    "SessionReentryDecision",
    "StartFrom",
    "StartFromDecision",
    "StartFromLaunch",
    "decide_start_from",
    "record_reentry",
    "resolve_session_reentry",
]
