"""Best-effort redaction for untrusted subprocess output shown in errors and reports."""

from __future__ import annotations

import re

REDACTED = "<redacted>"

_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    # URL userinfo credentials: http://user:pass@host
    (re.compile(r"(https?|wss?)://([^/\s:@]+):([^/\s@]+)@"), rf"\1://\2:{REDACTED}@"),
    # Bearer/Basic tokens. A lowercase word isn't one: "Basic functionality is unavailable".
    (
        re.compile(r"\b((?i:Bearer|Basic))\s+(?=\S*[0-9A-Z=])[A-Za-z0-9._~+/=-]{8,}"),
        rf"\1 {REDACTED}",
    ),
    # OpenCode V2 server password line
    (re.compile(r"(?i)\b(server\s+password\s+)\S+"), rf"\1{REDACTED}"),
    # JSON fields holding secrets
    (
        re.compile(
            r'(?i)("(?:api_?key|access_?token|auth_?token|refresh_?token|client_?secret|'
            r'secret|password|token|authorization)"\s*:\s*")([^"]+)(")'
        ),
        rf"\1{REDACTED}\3",
    ),
    # Header or env-style key=value / key: value assignments
    (
        re.compile(
            r"(?i)\b(x-api-key|x-goog-api-key|api[-_]?key|"
            r"[a-z0-9_]*(?:api_key|access_token|auth_token|refresh_token|secret|password|private_key))"
            r"(\s*[=:]\s*)([^\s\"',;}\]]+)"
        ),
        rf"\1\2{REDACTED}",
    ),
    # Well-known provider token prefixes
    (
        re.compile(
            r"\b(?=\S*[0-9])(?:"
            r"sk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_-]{16,}|"
            r"AIza[0-9A-Za-z_-]{20,}|"
            r"gh[pousr]_[A-Za-z0-9_]{20,}|"
            r"github_pat_[A-Za-z0-9_]{20,}|"
            r"xox[baprs]-[A-Za-z0-9-]{16,}"
            r")\b"
        ),
        REDACTED,
    ),
)


def redact_secrets(text: str) -> str:
    """Replace common credentials and tokens in *text* with ``<redacted>``."""

    if not text:
        return text
    result = text
    for pattern, replacement in _PATTERNS:
        result = pattern.sub(replacement, result)
    return result


__all__ = ["REDACTED", "redact_secrets"]
