"""How a conversation's last turn ended, from ``agy``'s own database.

When a turn is over, after its ``Stop`` hook, ``agy`` appends a row to ``executor_metadata``
in ``conversations/<conversation>.db`` with the reason and the index of the last step the
turn wrote. No hook reports an Esc. Google documents none of this: seen on ``agy`` 1.6.4.
"""

from __future__ import annotations

import sqlite3
from contextlib import closing
from dataclasses import dataclass

from meridian.lib.harness.agy.state import native_store

# An ``executor_metadata`` row's fields, and the reason for an Esc.
_REASON_FIELD, _LAST_STEP_FIELD = 1, 3
_USER_CANCELED = 2


@dataclass(frozen=True)
class TurnEnd:
    cancelled: bool
    # When the turn's last step ended; 0 when it has no end, as for a prompt never answered.
    ended_at_ns: int


def last_turn_end(conversation: str) -> TurnEnd | None:
    """None when a later turn has stored a step, or the database can't be read. ``agy`` stores a
    typed prompt before its turn's first hook, unless it held back the exit of a background
    command since an Esc: then, and for a turn that wasn't typed, only after the hook."""

    database = native_store().parent / "conversations" / f"{conversation}.db"
    try:
        with closing(sqlite3.connect(f"{database.as_uri()}?mode=ro", uri=True, timeout=0.2)) as db:
            found = db.execute(
                "SELECT e.data, s.idx, s.metadata FROM executor_metadata e,"
                " (SELECT idx, metadata FROM steps ORDER BY idx DESC LIMIT 1) s"
                " ORDER BY e.idx DESC LIMIT 1"
            ).fetchone()
    except (sqlite3.Error, ValueError):
        return None
    if found is None or not isinstance(found[0], bytes):
        return None
    data, newest_step, metadata = found
    fields = _fields(data)
    last_step = fields.get(_LAST_STEP_FIELD, 0)  # protobuf leaves out a zero
    if _REASON_FIELD not in fields or not isinstance(last_step, int) or newest_step > last_step:
        return None
    return TurnEnd(fields[_REASON_FIELD] == _USER_CANCELED, _step_ended_ns(metadata))


def _varint(blob: bytes, pos: int) -> tuple[int, int]:
    """The varint at ``pos`` and the position after it; ``IndexError`` when it is cut off."""

    value = shift = 0
    while True:
        byte = blob[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, pos


def _fields(blob: bytes) -> dict[int, int | bytes]:
    """A protobuf message's top-level varint and length-delimited fields; empty when it can't
    be read."""

    fields: dict[int, int | bytes] = {}
    pos = 0
    try:
        while pos < len(blob):
            key, pos = _varint(blob, pos)
            field, wire = key >> 3, key & 7
            if wire == 0:
                fields[field], pos = _varint(blob, pos)
            elif wire == 1:
                pos += 8
            elif wire == 5:
                pos += 4
            elif wire == 2:
                length, pos = _varint(blob, pos)
                fields[field] = blob[pos : pos + length]
                pos += length
            else:
                return {}
    except IndexError:
        return {}
    return fields


def _step_ended_ns(metadata: object) -> int:
    """When a step finished, from field 8 of its metadata (a Timestamp); 0 when it has none."""

    ended = _fields(metadata).get(8) if isinstance(metadata, bytes) else None
    stamp = _fields(ended) if isinstance(ended, bytes) else {}
    seconds, nanos = stamp.get(1), stamp.get(2, 0)
    if not isinstance(seconds, int) or not isinstance(nanos, int):
        return 0
    return seconds * 1_000_000_000 + nanos


__all__ = ["TurnEnd", "last_turn_end"]
