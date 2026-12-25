from __future__ import annotations

from collections.abc import Mapping
from dataclasses import replace
from pathlib import Path

from meridian.lib.harness.idle_types import CacheTtl

CACHE_RETENTION_ENV = "PI_CACHE_RETENTION"
# OpenAI's "24h" retention typically lasts 30 minutes, so schedule conservatively.
_OPENAI_LONG_RETENTION_TTL_SECONDS = 1800
# Unknown backend TTL; mirror the Codex harness's 1800-second estimate.
_OPENAI_CODEX_ESTIMATED_TTL_SECONDS = 1800
_PROVIDER_TTLS: dict[str, dict[bool, CacheTtl]] = {
    "anthropic": {
        False: CacheTtl(300, estimated=False),
        True: CacheTtl(3600, estimated=False),
    },
    "openai": {
        True: CacheTtl(_OPENAI_LONG_RETENTION_TTL_SECONDS, estimated=True),
    },
    "openai-codex": {
        False: CacheTtl(_OPENAI_CODEX_ESTIMATED_TTL_SECONDS, estimated=True),
        True: CacheTtl(_OPENAI_CODEX_ESTIMATED_TTL_SECONDS, estimated=True),
    },
}


def detect_ttl(
    *,
    session_id: str,
    native_store: Path | None,
    provider: str | None,
    env: Mapping[str, str],
    launch_env: Mapping[str, str],
) -> CacheTtl | None:

    _ = session_id, native_store
    normalized_provider = (provider or "").strip().lower()
    retention = launch_env.get(CACHE_RETENTION_ENV) or env.get(CACHE_RETENTION_ENV, "")
    ttl = _PROVIDER_TTLS.get(normalized_provider, {}).get(retention.strip().lower() == "long")
    if ttl is None or ttl.estimated or CACHE_RETENTION_ENV not in launch_env:
        return ttl
    return replace(ttl, known=True)


__all__ = ["CACHE_RETENTION_ENV", "detect_ttl"]
