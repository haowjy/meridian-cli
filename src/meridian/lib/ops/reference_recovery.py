"""Read-only harness session ID recovery for tracked references.

When a tracked spawn lacks a recorded harness session ID,
this module reads only exact recorded state. Native filesystem discovery and
primary metadata mirrors cannot create or replace chat bindings.
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

from meridian.lib.state import session_identity
from meridian.lib.state.spawn.model import SpawnRecord


class RecoveryProvenance(StrEnum):
    """Source of a recovered harness session ID."""

    SESSION_STORE = "session_store"
    SPAWN_ROW = "spawn_row"


@dataclass(frozen=True)
class RecoveryResult:
    """Result of attempting to recover a harness session ID."""

    harness_session_id: str
    provenance: RecoveryProvenance
    supporting_chat_id: str | None = None


def _normalize(value: str | None) -> str | None:
    if value is None:
        return None
    normalized = value.strip()
    return normalized or None


def recover_harness_session_id(runtime_root: Path, spawn: SpawnRecord) -> RecoveryResult | None:
    """Read the exact recorded identity of a spawn; never infer it from native files."""
    session_id = _normalize(spawn.harness_session_id)
    if session_id:
        return RecoveryResult(
            harness_session_id=session_id,
            provenance=RecoveryProvenance.SPAWN_ROW,
        )
    linked_record = session_identity.get_session_record_for_spawn(
        runtime_root, spawn.id, require_harness_session_id=True
    )
    session_id = _normalize(linked_record.harness_session_id) if linked_record else None
    if linked_record is None or not session_id:
        return None
    return RecoveryResult(
        harness_session_id=session_id,
        provenance=RecoveryProvenance.SESSION_STORE,
        supporting_chat_id=linked_record.chat_id,
    )


__all__ = [
    "RecoveryProvenance",
    "RecoveryResult",
    "recover_harness_session_id",
]
