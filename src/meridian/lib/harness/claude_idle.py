from __future__ import annotations

from collections.abc import Mapping
from itertools import islice
from pathlib import Path

from meridian.lib.harness.claude_sessions import resolve_claude_native_session_file
from meridian.lib.harness.idle_types import CacheTtl, IdlePromptContent
from meridian.lib.state.native_identity import NativeIdentityError
from meridian.lib.utils.json_shapes import json_object
from meridian.lib.utils.jsonl import SeekableBinaryReader, reverse_json_objects


def _positive_number(value: object) -> bool:
    return not isinstance(value, bool) and isinstance(value, int | float) and value > 0


CACHE_TTL_ENV = "CLAUDE_CODE_PROMPT_CACHE_TTL"
CACHE_TTL_FIVE_MINUTES = "5m"
# Enough rows for any session that writes a cache; one that never does is not read to its start.
_MAX_ROWS = 2000


def _ttl_from_stream(handle: SeekableBinaryReader) -> int | None:
    """The lifetime of the newest cache write; a turn that only read the cache names none."""

    for payload in islice(reverse_json_objects(handle), _MAX_ROWS):
        if payload.get("type") != "assistant" or payload.get("isSidechain") is True:
            continue
        message = json_object(payload.get("message"))
        usage = json_object(message.get("usage")) if message is not None else None
        cache_creation = json_object(usage.get("cache_creation")) if usage is not None else None
        if cache_creation is None:
            continue
        if _positive_number(cache_creation.get("ephemeral_1h_input_tokens")):
            return 3600
        if _positive_number(cache_creation.get("ephemeral_5m_input_tokens")):
            return 300
    return None


def _recorded_ttl(session_id: str, native_store: Path | None) -> int | None:
    if native_store is None:
        return None
    try:
        transcript = resolve_claude_native_session_file(
            session_id=session_id,
            native_store=native_store,
        )
        if transcript is None:
            return None
        with transcript.open("rb") as handle:
            return _ttl_from_stream(handle)
    except (NativeIdentityError, OSError):
        return None


def detect_ttl(
    *,
    session_id: str,
    native_store: Path | None,
    provider: str | None,
    env: Mapping[str, str],
    launch_env: Mapping[str, str],
) -> CacheTtl | None:

    _ = provider, env
    # The transcript wins: the user's Claude settings or the account's usage can override
    # what the launch asked for.
    seconds = _recorded_ttl(session_id, native_store)
    if seconds is None and launch_env.get(CACHE_TTL_ENV) == CACHE_TTL_FIVE_MINUTES:
        seconds = 300
    return CacheTtl(seconds, estimated=False, known=True) if seconds is not None else None


def format_idle_prompt(prompt: IdlePromptContent) -> str:
    """Wrap core's idle prompt policy text with Claude's plugin-prompt header."""

    if prompt.kind == "ping":
        return (
            f"[meridian-idle keepwarm {prompt.nonce}]\n\n"
            f"Waiting for the user, keeping warm. To stop, reply with exactly {prompt.stop_word} "
            "and nothing else: that ends this stretch's pings, so you stop waiting for the "
            "user and accept the cache going cold before they return."
        )
    base = f"[meridian-idle state-reminder {prompt.nonce}]\n\n{prompt.reminder_task}"
    if not prompt.choices:
        return base
    return f"{base} {prompt.choices_intro}\n" + "\n".join(
        [*prompt.choices, "- anything else: keep waiting with the conversation as it is."]
    )


__all__ = ["detect_ttl", "format_idle_prompt"]
