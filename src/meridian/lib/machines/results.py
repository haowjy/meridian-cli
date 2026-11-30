"""What the handshake and attachments return; streaming output is already printed."""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class NotSent:
    """Nothing reached the other machine's command: safe to run again. *kind* is a message
    error kind (``unreachable``, ``auth``, ``host_key``, ``version``, ``refused``, ``failed``)."""

    kind: str
    text: str


@dataclass(frozen=True)
class Unanswered:
    """The request may have run, but no complete command outcome came back."""

    text: str
    too_large: bool = False
    session_ref: str | None = None


@dataclass(frozen=True)
class Answered:
    exit: int
    stdout: str
    stderr: str
    machine: str
    id: str
    version: str
    home: str | None = None


type CallResult = NotSent | Unanswered | Answered

__all__ = ["Answered", "CallResult", "NotSent", "Unanswered"]
