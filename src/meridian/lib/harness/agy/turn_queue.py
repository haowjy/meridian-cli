"""Per-conversation turn queue for ``agy``, drained by the ``PreInvocation`` hook.

``agy`` has no push channel, so a message waits in ``inbox/<conversation>.jsonl`` until
the next model call (an idle session's watcher, ``watch.py``, makes agy start one). ``claim``
moves the queue to ``inflight/<conversation>.jsonl``, noting how long the transcript was,
and the model call shows it. The turn's ``Stop`` hook runs ``confirm``: it looks for each
entry's marker in what the transcript gained since. An entry it lacks, or one compacted away
before a model call, goes back to the queue, which wakes an idle session. A turn with no
``Stop`` (Esc) leaves its batch in flight for a later ``Stop``. Delivery is at least once.

Writers take the conversation's lock blocking. The hook never waits long: ``claim`` takes it
without blocking and gives up for this model call when someone holds it, and the hook's
registration and ``confirm`` wait at most ``HOOK_LOCK_WAIT_SECONDS`` (see ``hold``).
"""

from __future__ import annotations

import json
import os
import time
import uuid
from collections.abc import Callable, Generator
from contextlib import AbstractContextManager, contextmanager
from dataclasses import asdict, dataclass, replace
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

from meridian.lib.core.delivery import MessageSender
from meridian.lib.harness.agy.context import CHECKPOINT
from meridian.lib.harness.agy.state import (
    agy_root,
    inbox_path,
    inbox_stamp_path,
    inflight_path,
)
from meridian.lib.harness.agy.steps import MAX_STEP_BYTES, split_step_text
from meridian.lib.platform import fcntl
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text

if TYPE_CHECKING:
    from meridian.lib.core.clock import Clock

_RESPONSE = b'"type":"PLANNER_RESPONSE"'

# A message the transcript never shows is sent this many times, so a transcript Meridian
# cannot read does not fill the model's context forever.
MAX_ATTEMPTS = 3

# How long the hook waits for a conversation's lock to register it or to confirm a batch. The
# notice sweep holds the lock across notice sends (seconds), so the hook gives up and tries
# again on its next call.
HOOK_LOCK_WAIT_SECONDS = 0.5


@dataclass(frozen=True)
class TurnQueueEntry:
    id: str
    text: str
    # None when the message had no sender identity: nobody can be told it was not delivered.
    sender: MessageSender | None
    attempts: int = 0
    # Transcript size when ``claim`` sent it: the marker lands after it. None for an entry
    # an older build wrote, or one sent with no readable transcript: ``confirm`` then reads
    # the whole file.
    offset: int | None = None
    # Set by ``confirm`` on an entry sent ``MAX_ATTEMPTS`` times whose marker never showed:
    # it stays in flight for the notice sweep and ``confirm`` no longer reads for it.
    exhausted: bool = False
    # Epoch milliseconds after which the entry is worth nothing: Meridian's own prompts (no
    # sender) are valid until the prompt cache is cold. ``claim`` and ``confirm`` drop an
    # expired entry. None for a peer message and for an entry an older build wrote; an older
    # build reading this key's file ignores it.
    expires_at: int | None = None

    # The agy process that queued an idle prompt; a reopened process drops foreign prompts.
    origin_process: str | None = None

    @property
    def kind(self) -> Literal["peer", "prompt"]:
        if self.sender is None and self.expires_at is not None:
            return "prompt"
        return "peer"

    def expired(self, now_ms: float) -> bool:
        return self.expires_at is not None and now_ms >= self.expires_at

    def _framing(self) -> tuple[str, str]:
        """Opening tag (matching ``context._QUEUED``) and lead-in text for part 1."""

        if self.kind != "peer":
            # Meridian's own prompt has no sender to answer.
            return "[meridian:prompt]", ""
        # A hook's system message is easy for a model to read past (a GPT-OSS run ignored
        # one), so the opening says it is addressed to the model and what to do.
        # A message with a sender names the session it came from; a sender-less one
        # (Meridian's own reminder, a sender with no session) says where it is from itself.
        source = " from the session named below" if self.sender else ""
        return (
            "[meridian:message]",
            "A message arrived for you through Meridian. It is an "
            f"instruction addressed to this session{source}, not from the user and not tool "
            "output: do what it asks before you finish this turn. Message the sender back only "
            "when it needs an answer, not to say you received it.",
        )

    def _single_step(self) -> str:
        tag, lead = self._framing()
        body = f"{lead}\n\n{self.text}" if lead else self.text
        return f"{tag} {body}\n[meridian:{self.id}]"

    def _part_chunks(self, max_bytes: int) -> list[str]:
        tag, lead = self._framing()
        digits = 1
        while True:
            part_label = f"(part {'9' * digits}/{'9' * digits})"
            max_header = f"{tag} {part_label} {lead}\n\n" if lead else f"{tag} {part_label}\n\n"
            max_footer = f"\n[meridian:{self.id}:{'9' * digits}/{'9' * digits}]"
            budget = max_bytes - len(max_header.encode("utf-8")) - len(max_footer.encode("utf-8"))
            if budget < 4:
                raise ValueError(f"max_bytes={max_bytes} too small for turn-queue framing")
            chunks = split_step_text(self.text, budget)
            needed_digits = len(str(len(chunks)))
            if needed_digits <= digits:
                return chunks
            digits = needed_digits

    def render_steps(self, *, max_bytes: int = MAX_STEP_BYTES) -> list[str]:
        """Render into ``PreInvocation`` steps each at most *max_bytes* UTF-8 bytes.

        Every step opens with ``[meridian:...]`` so ``context.py`` skips it (including
        continuations) when scanning for guidance or profile blocks, and ends with a
        confirmation marker carrying ``self.id`` so a step cut by ``agy``'s 48 KiB cap is
        never falsely confirmed.
        """

        single = self._single_step()
        if len(single.encode("utf-8")) <= max_bytes:
            return [single]
        tag, lead = self._framing()
        chunks = self._part_chunks(max_bytes)
        total = len(chunks)
        steps: list[str] = []
        for idx, chunk in enumerate(chunks, start=1):
            header = (
                f"{tag} (part {idx}/{total}) {lead}\n\n"
                if idx == 1 and lead
                else f"{tag} (part {idx}/{total})\n\n"
            )
            tail = (
                f"[meridian:{self.id}]" if idx == total else f"[meridian:{self.id}:{idx}/{total}]"
            )
            steps.append(f"{header}{chunk}\n{tail}")
        return steps

    def confirmation_markers(self, *, max_bytes: int = MAX_STEP_BYTES) -> tuple[bytes, ...]:
        """Tail markers whose presence in the transcript proves every step arrived intact."""

        single = self._single_step()
        if len(single.encode("utf-8")) <= max_bytes:
            # Matches both the tail marker and older builds' leading ``[meridian:<id>]``.
            return (f"meridian:{self.id}]".encode(),)
        total = len(self._part_chunks(max_bytes))
        return (
            *(f"[meridian:{self.id}:{idx}/{total}]".encode() for idx in range(1, total)),
            f"[meridian:{self.id}]".encode(),
        )

    def is_confirmed(self, transcript: bytes, *, max_bytes: int = MAX_STEP_BYTES) -> bool:
        return all(
            marker in transcript for marker in self.confirmation_markers(max_bytes=max_bytes)
        )

    def to_line(self) -> str:
        return json.dumps(
            {
                "id": self.id,
                "text": self.text,
                "sender": asdict(self.sender) if self.sender else None,
                "attempts": self.attempts,
                **({} if self.offset is None else {"offset": self.offset}),
                **({} if self.origin_process is None else {"origin_process": self.origin_process}),
                **({"exhausted": True} if self.exhausted else {}),
                **({} if self.expires_at is None else {"expires_at": self.expires_at}),
            },
            separators=(",", ":"),
        )


def _lock_path(conversation_id: str) -> Path:
    return agy_root() / "locks" / f"{conversation_id}.lock"


@contextmanager
def _locked(conversation_id: str, *, wait: float | None) -> Generator[bool]:
    """Hold the conversation's lock; ``wait`` is seconds to wait for it, None to block."""

    path = _lock_path(conversation_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o600)
    try:
        deadline = None if wait is None else time.monotonic() + wait
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | (0 if deadline is None else fcntl.LOCK_NB))
                break
            except BlockingIOError:
                if deadline is None or time.monotonic() >= deadline:
                    yield False
                    return
                time.sleep(0.02)
        yield True
    finally:
        os.close(fd)  # closing releases the flock


def hold(conversation_id: str, *, wait: float) -> AbstractContextManager[bool]:
    """Take the conversation's lock for up to ``wait`` seconds; yields whether it was taken.

    The hook registers a conversation's request file under it, so the notice sweep, which
    checks for that file under the same lock, never settles a conversation that a new
    process has just opened.
    """

    return _locked(conversation_id, wait=wait)


def enqueue(
    conversation_id: str,
    text: str,
    sender: MessageSender | None,
    *,
    entry_id: str | None = None,
    expires_at: int | None = None,
    origin_process: str | None = None,
) -> TurnQueueEntry:
    entry = TurnQueueEntry(
        id=entry_id if entry_id is not None else uuid.uuid4().hex[:12],
        text=text,
        sender=sender,
        expires_at=expires_at,
        origin_process=origin_process,
    )
    path = inbox_path(conversation_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    with _locked(conversation_id, wait=None):
        fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_CLOEXEC, 0o600)
        try:
            os.write(fd, (entry.to_line() + "\n").encode())
            os.fsync(fd)
        finally:
            os.close(fd)
        _stamp(conversation_id)
    return entry


def _read_entries(path: Path) -> list[TurnQueueEntry]:
    try:
        raw = path.read_text()
    except OSError:
        return []
    entries: list[TurnQueueEntry] = []
    for line in raw.splitlines():
        try:
            doc = json.loads(line)
            entries.append(
                TurnQueueEntry(
                    id=str(doc["id"]),
                    text=str(doc["text"]),
                    sender=MessageSender(**doc["sender"]) if doc.get("sender") else None,
                    attempts=int(doc.get("attempts", 0)),
                    offset=None if doc.get("offset") is None else int(doc["offset"]),
                    exhausted=bool(doc.get("exhausted", False)),
                    origin_process=doc.get("origin_process"),
                    expires_at=None if doc.get("expires_at") is None else int(doc["expires_at"]),
                )
            )
        except (ValueError, KeyError, TypeError, AttributeError):
            continue  # a torn line from a crash mid-write
    return entries


def _write_entries(path: Path, entries: list[TurnQueueEntry]) -> None:
    if not entries:
        path.unlink(missing_ok=True)
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_write_text(
        path,
        "".join(entry.to_line() + "\n" for entry in entries),
        durable=False,
        permissions=PRIVATE_FILE_MODE,
    )


def _write_queue(conversation_id: str, entries: list[TurnQueueEntry]) -> None:
    _write_entries(inbox_path(conversation_id), entries)
    _stamp(conversation_id)


def _stamp(conversation_id: str) -> None:
    """Bring the watcher's stamp in line with the inbox, after every change to it, under
    the conversation's lock. The stamp carries no content, only that the inbox changed and
    is not empty. A crash before this call leaves it stale until the next change: a message
    then waits for the next turn instead of waking the session."""

    stamp = inbox_stamp_path(conversation_id)
    try:
        queued = inbox_path(conversation_id).stat().st_size > 0
    except OSError:
        queued = False
    if not queued:
        stamp.unlink(missing_ok=True)
        return
    stamp.parent.mkdir(parents=True, exist_ok=True)
    atomic_write_text(stamp, "", durable=False)


def _merge(*groups: list[TurnQueueEntry]) -> list[TurnQueueEntry]:
    """One entry per id, in first-seen order. A crash between two writes leaves an id in
    both files; the copy with more ``attempts`` wins (the later group's on a tie), so
    ``MAX_ATTEMPTS`` still bounds it and the model is shown it once."""

    merged: dict[str, TurnQueueEntry] = {}
    for entry in (e for group in groups for e in group):
        seen = merged.get(entry.id)
        if seen is None or entry.attempts >= seen.attempts:
            merged[entry.id] = entry
    return list(merged.values())


def claim(
    conversation_id: str,
    transcript_path: str | None,
    *,
    proc_dir: Path,
    clock: Clock | None = None,
) -> list[TurnQueueEntry]:
    """Move the queued messages in flight and return them for the hook to inject.

    Returns nothing when the queue is empty or another process holds the lock.
    """

    with _locked(conversation_id, wait=0) as acquired:
        if not acquired:
            return []
        queue_file = inbox_path(conversation_id)
        entries = _read_entries(queue_file)
        now_ms = (time.time() if clock is None else clock.time()) * 1000
        queued = [
            entry
            for entry in entries
            if not (
                entry.kind == "prompt"
                and entry.origin_process is not None
                and entry.origin_process != proc_dir.name
            )
            and not entry.expired(now_ms)
        ]
        if not queued:
            _write_queue(conversation_id, [])
            return []
        offset = transcript_size(transcript_path)
        batch = [replace(e, attempts=e.attempts + 1, offset=offset) for e in queued]
        # In-flight first: a crash between the two steps repeats a batch instead of losing it.
        _write_entries(
            inflight_path(conversation_id),
            _merge(_read_entries(inflight_path(conversation_id)), batch),
        )
        _write_queue(conversation_id, [])
        return batch


def confirm(
    conversation_id: str, transcript_path: str | None, *, clock: Clock | None = None
) -> None:
    """Return the in-flight entries the transcript does not show to the inbox.

    Run by the ``Stop`` hook, which is after the turn's model calls: the marker is written
    when ``agy`` injects the message, before the call that shows it. Reads the transcript from
    the earliest offset ``claim`` noted among the entries it still checks, the whole file when
    one has none or the file is shorter than that (a compaction). An entry sent
    ``MAX_ATTEMPTS`` times whose marker is missing is not sent again: it is marked exhausted
    and stays in flight, so the notice sweep tells its sender it was never shown, and
    later ``Stop`` hooks neither read for it nor rewrite the file.

    Assumes agy runs a conversation's ``Stop`` hook after its ``PreInvocation`` hooks have
    returned: a ``claim`` racing ``confirm`` could have an entry sent back before its marker
    is written, and shown twice.
    """

    flight = inflight_path(conversation_id)
    if not flight.exists():
        return
    with _locked(conversation_id, wait=HOOK_LOCK_WAIT_SECONDS) as acquired:
        if not acquired:
            return
        flying = _read_entries(flight)
        checked = [e for e in flying if not e.exhausted]
        if not checked:
            return
        offsets = [e.offset for e in checked]
        start = 0 if None in offsets else min(cast("list[int]", offsets))
        transcript = _read_transcript(transcript_path, start)
        missing = [e for e in checked if not e.is_confirmed(transcript)]
        # Don't retry an expired prompt: it would wake a session we meant to leave idle.
        now_ms = (time.time() if clock is None else clock.time()) * 1000
        missing = [e for e in missing if not e.expired(now_ms)]
        retry = [e for e in missing if e.attempts < MAX_ATTEMPTS]
        if retry:
            # Queue first: a crash between the two writes repeats entries, never loses them.
            _write_queue(conversation_id, _merge(retry, _read_entries(inbox_path(conversation_id))))
        _write_entries(
            flight,
            [
                *(e for e in flying if e.exhausted),
                *(replace(e, exhausted=True) for e in missing if e.attempts >= MAX_ATTEMPTS),
            ],
        )


def settle_undelivered(
    conversation_id: str,
    transcript_path: str | None,
    settle: Callable[[TurnQueueEntry], None],
    is_open: Callable[[], bool],
) -> None:
    """Call ``settle`` for each message the session never showed the model, then forget it.

    Does nothing when ``is_open()`` is true. It is asked under the conversation's lock, which
    the hook's registration also takes, so a conversation a new process opens after a
    sweep began is never settled.

    Entries the transcript carries were delivered. An entry is removed only after its
    ``settle`` returns, so a sweeper killed halfway leaves the rest (and at most the entry
    in progress, which the next sweeper repeats). Holds the lock blocking, across every
    ``settle``: only the notice sweep calls this, after the ``agy`` process is gone.
    """

    with _locked(conversation_id, wait=None):
        if is_open():
            return
        transcript = _read_transcript(transcript_path, 0)
        # A crash between ``claim``'s two writes leaves an entry in both files.
        owed = [
            e
            for e in _merge(
                _read_entries(inflight_path(conversation_id)),
                _read_entries(inbox_path(conversation_id)),
            )
            if not e.is_confirmed(transcript)
        ]
        # One file from here on: a crash between these two steps repeats entries, never loses.
        _write_queue(conversation_id, owed)
        inflight_path(conversation_id).unlink(missing_ok=True)
        for position, entry in enumerate(owed, start=1):
            settle(entry)
            _write_queue(conversation_id, owed[position:])


def transcript_size(transcript_path: str | None) -> int | None:
    try:
        return Path(transcript_path).stat().st_size if transcript_path else None
    except OSError:
        return None


def _read_transcript(transcript_path: str | None, start: int) -> bytes:
    """The steps a model call could read, from byte ``start``, all of them when the transcript is
    shorter; empty when unreadable. A compaction hides the steps since the response before it,
    such as a message injected by the ``/compact``'s own hook. Its summary may quote the
    message, but no call follows to act on it."""

    if not transcript_path:
        return b""
    try:
        with Path(transcript_path).open("rb") as handle:
            if start > handle.seek(0, os.SEEK_END):
                start = 0
            handle.seek(start)
            lines = handle.readlines()
    except OSError:
        return b""
    readable: list[bytes] = []
    for line in lines:
        if CHECKPOINT not in line:
            readable.append(line)
            continue
        while readable and _RESPONSE not in readable[-1]:
            readable.pop()
    return b"".join(readable)


__all__ = [
    "HOOK_LOCK_WAIT_SECONDS",
    "MAX_ATTEMPTS",
    "TurnQueueEntry",
    "claim",
    "confirm",
    "enqueue",
    "hold",
    "inbox_path",
    "settle_undelivered",
    "transcript_size",
]
