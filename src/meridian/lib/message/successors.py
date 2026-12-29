"""Which sessions carried on the work of a session that can't take a message.

Each session's start event names what it came from (``SessionRecord.lineage``) and nothing is
written into the ended one, so the way forward is read from the history index. The lookup only
adds to an answer Meridian already has: an index that is missing, locked or damaged means no
successors, never an error or a rebuild.
"""

from __future__ import annotations

import logging
import sqlite3
import time
from collections.abc import Iterable
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Final

from meridian.lib.core.domain import (
    ACTIVE_SPAWN_STATUSES,
    is_active_spawn_status,
)
from meridian.lib.idle.delivery import row_session
from meridian.lib.message.result import (
    MAX_SUCCESSOR_HOPS,
    MAX_SUCCESSORS,
    Successor,
    SuccessorStatus,
)
from meridian.lib.ops.locate import RunTarget
from meridian.lib.ops.spawn.idle import spawn_idle
from meridian.lib.state.caller import same_runtime_root
from meridian.lib.state.history_index import (
    QUERY_TIMEOUT,
    Continuation,
    HistoryIndex,
    HistoryIndexIncomplete,
    HistorySnapshot,
)
from meridian.lib.state.machine_ids import claim_root
from meridian.lib.state.session_fold import LineageKind, SessionRecord
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import overlay_derived, read_derived
from meridian.lib.state.spawn_tree import iter_ancestor_ids
from meridian.lib.state.timestamps import iso_timestamp_to_epoch

logger = logging.getLogger(__name__)

_MAX_SESSIONS: Final = 64
# Weakest claim last: work that passed through a copy anywhere is a copy's work.
_RELATIONS: Final[tuple[LineageKind, ...]] = ("moved", "from", "fork")
_ENDED: Final[dict[str, SuccessorStatus]] = {
    "succeeded": "succeeded",
    "failed": "failed",
    "timed_out": "failed",
    "cancelled": "cancelled",
}


@dataclass(frozen=True)
class _Session:
    """A session reached from the target. ``run`` is the spawn in it now when ``live``, else the
    one that ran it."""

    chat_id: str
    relation: LineageKind
    hops: int
    record: SessionRecord | None
    run: SpawnRecord | None
    live: bool

    @property
    def spawn_ids(self) -> set[str]:
        ids = (self.run.id if self.run else None, self.record.spawn_id if self.record else None)
        return {spawn_id for spawn_id in ids if spawn_id}


class _Walk:
    """Every session that came from ``start``, followed only through ended ones: what a live
    session's work became is that session's to say."""

    def __init__(self, snapshot: HistorySnapshot, target: RunTarget, start: str) -> None:
        self._snapshot = snapshot
        self._target = target
        self._start = start
        self._rows: dict[str, SpawnRecord | None] = {}
        self._running: dict[str, SpawnRecord] = {}
        for row in overlay_derived(
            target.runtime_root, snapshot.spawns(status=set(ACTIVE_SPAWN_STATUSES))
        ):
            chat_id = row.current_chat_id or row.entry_chat_id
            if chat_id is not None and is_active_spawn_status(row.status):
                self._running[chat_id] = row
        self._sessions: dict[str, _Session] = {}
        self._parents: dict[str, set[str]] = {}

    def follow(self, moved_to: str | None) -> list[_Session]:
        """The sessions that carry the work on, live and ended; an ended one only when nothing
        carried it further. *moved_to* is where the target's process is now, which a session
        started by an older build doesn't record."""

        moves = [Continuation(self._start, moved_to, "moved")] if moved_to else []
        frontier = {self._start}
        for hops in range(1, MAX_SUCCESSOR_HOPS + 1):
            edges = [*moves, *self._snapshot.continuations(frontier)]
            moves = []
            frontier = self._visit(edges, hops)
            if not frontier:
                break
        helpers = self._helpers()
        carried = self._carried_further(helpers)
        return [
            session
            for chat_id, session in self._sessions.items()
            if chat_id not in helpers and (session.live or chat_id not in carried)
        ]

    def _visit(self, edges: list[Continuation], hops: int) -> set[str]:
        """Record the sessions *edges* reach; return the new ones to follow further."""

        reached: dict[str, LineageKind] = {}
        for edge in edges:
            if edge.child == self._start:
                continue
            self._parents.setdefault(edge.child, set()).add(edge.parent)
            if edge.child not in self._sessions:
                before = self._sessions.get(edge.parent)
                relation = max(
                    (edge.kind, before.relation if before is not None else edge.kind),
                    key=_RELATIONS.index,
                )
                prior = reached.get(edge.child)
                if prior is None or _RELATIONS.index(relation) < _RELATIONS.index(prior):
                    reached[edge.child] = relation
        new = dict(list(reached.items())[: _MAX_SESSIONS - len(self._sessions)])
        records: dict[str, SessionRecord] = {
            row.chat_id: row for row in self._snapshot.sessions(chat_ids=set(new))
        }
        self._load({row.spawn_id for row in records.values() if row.spawn_id})
        for chat_id, relation in new.items():
            record = records.get(chat_id)
            live = self._running.get(chat_id)
            ran = self._row(record.spawn_id) if record and record.spawn_id else None
            self._sessions[chat_id] = _Session(
                chat_id,
                relation,
                hops,
                record,
                live or ran,
                live is not None,
            )
        return {chat_id for chat_id in new if not self._sessions[chat_id].live}

    def _load(self, spawn_ids: set[str]) -> None:
        missing = spawn_ids - self._rows.keys()
        if missing:
            found = overlay_derived(
                self._target.runtime_root, self._snapshot.spawns(spawn_id=missing)
            )
            self._rows.update(dict.fromkeys(missing) | {row.id: row for row in found})

    def _row(self, spawn_id: str) -> SpawnRecord | None:
        self._load({spawn_id})
        return self._rows[spawn_id]

    def _parent(self, spawn_id: str) -> str | None:
        row = self._row(spawn_id)
        return row.parent_id if row is not None else None

    def _helpers(self) -> set[str]:
        """The spawns started under a session of this work, at any depth: they did part of it
        for that session, which carries it on itself."""

        chain = {str(self._target.spawn_id)}
        chain.update(
            row.spawn_id for row in self._snapshot.sessions(chat_ids={self._start}) if row.spawn_id
        )
        for session in self._sessions.values():
            chain |= session.spawn_ids
        return {
            chat_id
            for chat_id, session in self._sessions.items()
            if session.record is not None
            and session.record.kind == "spawn"
            and session.run is not None
            and any(above in chain for above in iter_ancestor_ids(session.run.id, self._parent))
        }

    def _carried_further(self, helpers: set[str]) -> set[str]:
        """The sessions another one continued, directly or by way of a helper."""

        carried: set[str] = set()
        pending = [chat_id for chat_id in self._sessions if chat_id not in helpers]
        while pending:
            for parent in self._parents[pending.pop()] - carried:
                carried.add(parent)
                if parent in helpers:
                    pending.append(parent)
        return carried


def _described(target: RunTarget, session: _Session, now: datetime) -> tuple[Successor, float]:
    """*session* as an answer names it, and when it was last active."""

    root, record, run = target.runtime_root, session.record, session.run
    status: SuccessorStatus = "unknown"
    idle = None
    active_at = now.timestamp()
    if session.live and run is not None:
        session_id, activity = row_session(root, run)
        stretch = spawn_idle(run, session_id, activity)
        status = "idle" if stretch is not None or activity == "idle" else "running"
        if stretch is not None:
            active_at = iso_timestamp_to_epoch(stretch.since) or active_at
            if stretch.warm_until is not None:
                idle = "cold" if datetime.fromisoformat(stretch.warm_until) <= now else "warm"
    else:
        ended = run.terminal.finished_at if run is not None and run.terminal is not None else None
        if ended is None and record is not None:
            ended = record.stopped_at or record.started_at
        active_at = iso_timestamp_to_epoch(ended) or 0.0
        if run is not None:
            status = _ENDED.get(run.status, "unknown")
    claim = claim_root(session.chat_id)
    return (
        Successor(
            chat_id=session.chat_id,
            spawn_id=run.id if run is not None else None,
            kind=record.kind if record is not None else "primary",
            relation=session.relation,
            hops=session.hops,
            live=session.live,
            status=status,
            idle=idle,
            agent=(record.agent if record is not None else None) or (run and run.agent) or None,
            work=(record.active_work_id if record is not None else None)
            or (run and run.work_id)
            or None,
            claimed=claim is not None and same_runtime_root(claim, root),
        ),
        active_at,
    )


def _ranked(target: RunTarget, sessions: Iterable[_Session]) -> tuple[Successor, ...]:
    now = datetime.now(UTC)
    described = [_described(target, session, now) for session in sessions]
    described.sort(
        key=lambda entry: (
            entry[0].kind != "primary",
            entry[0].idle == "cold",
            -entry[1],
            entry[0].hops,
            -int(entry[0].chat_id[1:]),
        )
    )
    return tuple(successor for successor, _ in described[:MAX_SUCCESSORS])


def find_successors(
    target: RunTarget, *, caller: str | None, live_only: bool
) -> tuple[Successor, ...]:
    """The live sessions that carry on *target*'s work, best first, or, unless *live_only*, the
    ended ones it stopped in when none is live. *caller* is the asking session's spawn ID in the
    target's project: it is never offered to itself."""

    root = target.runtime_root
    try:
        row = read_derived(root, target.spawn_id)
        start = target.chat_id or (row.continue_chat_id if row is not None else None)
        if start is None:
            return ()
        moved_to = (
            row.current_chat_id
            if row is not None and is_active_spawn_status(row.status) and not target.is_live(row)
            else None
        )
        sessions = (
            [_Session(moved_to, "moved", 1, None, row, live=True)] if moved_to is not None else []
        )
        index = HistoryIndex(root)
        # Building a project's index can take a minute; a refusal doesn't wait for that.
        if index.path.is_file():
            try:
                with index.snapshot(deadline=time.monotonic() + QUERY_TIMEOUT) as snapshot:
                    sessions = _Walk(snapshot, target, start).follow(moved_to)
            except HistoryIndexIncomplete as exc:
                logger.debug("Successors unknown: %s", exc)
        if caller is not None:
            sessions = [entry for entry in sessions if not (entry.run and entry.run.id == caller)]
        live = [entry for entry in sessions if entry.live]
        return _ranked(target, live if live or live_only else sessions)
    except (OSError, ValueError, RuntimeError, sqlite3.Error):
        logger.debug("Successors unknown", exc_info=True)
        return ()


__all__ = ["find_successors"]
