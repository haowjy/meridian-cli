from __future__ import annotations

import os
from collections.abc import Iterator
from typing import Protocol

from meridian.lib.utils.json_shapes import loads_json_object

_TAIL_CHUNK_BYTES = 64 * 1024


class SeekableBinaryReader(Protocol):
    def seek(self, offset: int, whence: int = 0, /) -> int: ...

    def tell(self) -> int: ...

    def read(self, size: int = -1, /) -> bytes: ...


def _reverse_lines(handle: SeekableBinaryReader) -> Iterator[bytes]:
    """Yield a binary stream's lines newest-first without reading its whole tail."""

    handle.seek(0, os.SEEK_END)
    position = handle.tell()
    remainder = b""
    while position:
        read_size = min(position, _TAIL_CHUNK_BYTES)
        position -= read_size
        handle.seek(position)
        block = handle.read(read_size) + remainder
        lines = block.split(b"\n")
        remainder = lines[0]
        yield from reversed(lines[1:])
    if remainder:
        yield remainder


def reverse_json_objects(handle: SeekableBinaryReader) -> Iterator[dict[str, object]]:
    """Read a JSONL stream newest first, skipping unreadable lines."""

    for line in _reverse_lines(handle):
        record = loads_json_object(line)
        if record is not None:
            yield record
