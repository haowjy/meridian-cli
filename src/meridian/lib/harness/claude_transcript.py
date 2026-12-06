"""Claude Code transcripts: the event parser ``session log`` and ``export`` read them with.

Claude wraps slash commands, ``!`` shell runs, hook reminders and long tool output in XML
tags inside message text. ``display`` turns that markup into readable text for the views a
person reads; ``--raw``, JSON output and the search index keep the stored text.
"""

from __future__ import annotations

import re
from collections.abc import Callable

from meridian.lib.harness.transcript import DefaultTranscriptEventParser

_ANSI_ESCAPE_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
_COMMAND_BLOCK_RE = re.compile(
    r"(?:\s*<command-(?:name|args|message)>.*?</command-(?:name|args|message)>\s*)+",
    re.DOTALL,
)
_COMMAND_PART_RE = re.compile(
    r"<command-(?P<name>name|args|message)>(?P<body>.*?)</command-(?P=name)>",
    re.DOTALL,
)
_BASH_OUTPUT_BLOCK_RE = re.compile(
    r"(?:\s*<bash-(?:stdout|stderr)>.*?</bash-(?:stdout|stderr)>\s*)+",
    re.DOTALL,
)
_BASH_OUTPUT_PART_RE = re.compile(
    r"<bash-(?P<name>stdout|stderr)>(?P<body>.*?)</bash-(?P=name)>",
    re.DOTALL,
)
_NOTIFICATION_TAG_RE = re.compile(r"<(?P<name>status|summary)>(?P<body>.*?)</(?P=name)>", re.DOTALL)


def _replace_tag(
    text: str,
    *,
    name: str,
    renderer: Callable[[str], str],
) -> str:
    pattern = re.compile(rf"<{name}>(.*?)</{name}>", re.DOTALL)

    def _replacement(match: re.Match[str]) -> str:
        return renderer(match.group(1))

    return pattern.sub(_replacement, text)


def _strip_ansi(text: str) -> str:
    return _ANSI_ESCAPE_RE.sub("", text)


def _normalize_command_name(name: str) -> str:
    normalized = name.strip().lstrip("/")
    return f"/{normalized}" if normalized else "/command"


def _render_command_block(match: re.Match[str]) -> str:
    parts: dict[str, str] = {}
    for part in _COMMAND_PART_RE.finditer(match.group(0)):
        parts[part.group("name")] = part.group("body")

    raw_name = parts.get("name", "").strip()
    if not raw_name:
        fallback_parts = [parts.get("message", ""), parts.get("args", "")]
        fallback = " ".join(" ".join(part.split()) for part in fallback_parts if part.strip())
        return fallback

    name = _normalize_command_name(raw_name)
    args = " ".join(parts.get("args", "").split())
    command = name
    if args:
        command = f"{command} {args}"
    return command


def _replace_command_blocks(text: str) -> str:
    return _COMMAND_BLOCK_RE.sub(_render_command_block, text)


def _render_bash_output_block(match: re.Match[str]) -> str:
    outputs: list[str] = []
    saw_stderr = False
    saw_stdout = False

    for part in _BASH_OUTPUT_PART_RE.finditer(match.group(0)):
        tag_name = part.group("name")
        body = part.group("body").strip()
        if tag_name == "stdout":
            saw_stdout = True
            if body:
                outputs.append(body)
            continue
        saw_stderr = True
        if body:
            outputs.append(f"stderr: {body}")

    if outputs:
        return "\n".join(outputs)
    if saw_stdout and not saw_stderr:
        return "(no output)"
    return ""


def _replace_bash_output_blocks(text: str) -> str:
    def _replacement(match: re.Match[str]) -> str:
        rendered = _render_bash_output_block(match)
        if not rendered:
            return ""
        leading = match.group(0).split("<", 1)[0]
        if "\n" in leading:
            return f"\n{rendered}"
        return rendered

    return _BASH_OUTPUT_BLOCK_RE.sub(_replacement, text)


def _render_system_notification(body: str) -> str:
    details: dict[str, str] = {}
    for match in _NOTIFICATION_TAG_RE.finditer(body):
        details[match.group("name")] = " ".join(match.group("body").split())
    status = details.get("status", "")
    summary = details.get("summary", "")
    if status and summary:
        return f"[notification: {status} — {summary}]"
    if summary:
        return f"[notification: {summary}]"
    if status:
        return f"[notification: {status}]"
    fallback = " ".join(body.split())
    if not fallback:
        return ""
    return f"[notification: {fallback}]"


class ClaudeTranscriptParser(DefaultTranscriptEventParser):
    def display(self, text: str) -> str:
        cleaned = re.sub(r"</bash-input>\s*(?=<bash-(?:stdout|stderr)>)", "</bash-input>\n", text)
        cleaned = _replace_command_blocks(cleaned)
        cleaned = _replace_tag(cleaned, name="local-command-caveat", renderer=lambda _inner: "")
        cleaned = _replace_tag(cleaned, name="system-reminder", renderer=lambda _inner: "")
        cleaned = _replace_tag(cleaned, name="usage", renderer=lambda _inner: "")
        cleaned = _replace_tag(
            cleaned,
            name="local-command-stdout",
            renderer=lambda inner: _strip_ansi(inner).strip(),
        )
        cleaned = _replace_tag(
            cleaned,
            name="bash-input",
            renderer=lambda inner: f"$ {inner.strip()}" if inner.strip() else "$",
        )
        cleaned = _replace_bash_output_blocks(cleaned)
        cleaned = _replace_tag(
            cleaned,
            name="system_notification",
            renderer=_render_system_notification,
        )
        cleaned = _replace_tag(cleaned, name="user_query", renderer=lambda inner: inner.strip())
        cleaned = _replace_tag(
            cleaned, name="persisted-output", renderer=lambda inner: inner.strip()
        )
        return _replace_tag(
            cleaned,
            name="tool_use_error",
            renderer=lambda inner: f"[error: {' '.join(inner.split())}]" if inner.strip() else "",
        )


__all__ = ["ClaudeTranscriptParser"]
