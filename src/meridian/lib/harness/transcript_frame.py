"""Shared framing and storage-outcome types for live native transcript readers."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from typing import Literal, Protocol

_READ_CHUNK = 64 * 1024


class FrameStream(Protocol):
    """Minimal line stream for cooperative JSONL reading."""

    def readline(self, size: int | None = -1, /) -> bytes: ...
    def tell(self) -> int: ...


@dataclass
class TranscriptValidation:
    """Storage outcome shared by readers, independent of rendering support."""

    state: Literal["complete", "partial", "corrupt", "unavailable"] = "partial"
    reason: str | None = "Transcript read has not completed"


class TranscriptReadPaused(Exception):
    pass


def read_jsonl_frame(
    handle: FrameStream,
    *,
    current: Callable[[], bool] | None = None,
    end: int | None = None,
) -> bytes:
    """Read one JSONL line with cooperative budget checks."""
    chunks: list[bytes] = []
    while True:
        if current is not None and not current():
            raise TranscriptReadPaused
        n = _READ_CHUNK
        if end is not None:
            remaining = end - handle.tell()
            if remaining <= 0:
                break
            n = min(n, remaining)
        chunk = handle.readline(n)
        if current is not None and not current():
            raise TranscriptReadPaused
        if not chunk:
            break
        chunks.append(chunk)
        if chunk.endswith(b"\n"):
            break
    return b"".join(chunks)
