"""Step sizing and framing for ``agy`` ``PreInvocation`` hook injections."""

from __future__ import annotations

import json
from collections.abc import Sequence
from typing import Any

# ``agy`` 1.6.4 cuts each injected ``PreInvocation`` ``systemMessage`` step at 48 KiB
# (49,152 UTF-8 bytes including its ~227-byte ``<SYSTEM_MESSAGE>`` wrapper, leaving
# ~48,925 bytes of injected text) and appends ``<truncated N bytes>``. Keeping each
# step at or below 40 KiB leaves ~8 KiB of headroom.
MAX_STEP_BYTES = 40 * 1024


def split_step_text(text: str, max_bytes: int = MAX_STEP_BYTES) -> list[str]:
    """Split *text* into lossless UTF-8-safe chunks each at most *max_bytes* UTF-8 bytes."""

    if max_bytes < 4:
        raise ValueError(
            f"max_bytes must be at least 4 to hold any UTF-8 character, got {max_bytes}"
        )
    raw = text.encode("utf-8")
    total = len(raw)
    if total <= max_bytes:
        return [text]

    chunks: list[str] = []
    pos = 0
    while pos < total:
        if total - pos <= max_bytes:
            chunks.append(raw[pos:].decode("utf-8"))
            break
        end = pos + max_bytes
        # Back up past UTF-8 continuation bytes (10xxxxxx) so no codepoint is split.
        while end > pos and (raw[end] & 0xC0) == 0x80:
            end -= 1
        min_split = pos + (end - pos) // 2
        para = raw.rfind(b"\n\n", pos, end)
        if para != -1 and para + 2 >= min_split:
            split_at = para + 2
        else:
            nl = raw.rfind(b"\n", pos, end)
            split_at = nl + 1 if nl != -1 and nl + 1 >= min_split else end
        chunks.append(raw[pos:split_at].decode("utf-8"))
        pos = split_at
    return chunks


def system_message_step(text: str) -> dict[str, Any]:
    return {"systemMessage": {"systemMessage": text}}


def inject_reply(
    texts: Sequence[str], *, user_note: str | None = None, max_bytes: int = MAX_STEP_BYTES
) -> str:
    """The hook's reply. ``user_note`` goes first, in the user's role: only for Meridian's own
    words about something the user did, never for text from a message or a spawn."""

    steps: list[dict[str, Any]] = [] if user_note is None else [{"userMessage": user_note}]
    steps += [
        system_message_step(chunk) for text in texts for chunk in split_step_text(text, max_bytes)
    ]
    return json.dumps({"injectSteps": steps})


__all__ = ["MAX_STEP_BYTES", "inject_reply", "split_step_text", "system_message_step"]
