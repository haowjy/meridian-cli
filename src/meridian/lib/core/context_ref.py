"""Resolved ``--from`` context payloads and their prompt rendering.

The spawn resolver (``ops.spawn.context_ref``) builds these at the request boundary;
launch carries and renders them without resolving anything itself. A source on another
machine is resolved there and carries ``machine``, set here: every ID the block names is
then ``<machine>/<id>``, which a command here sends there.
"""

import re
from collections.abc import Sequence
from typing import Literal
from uuid import UUID

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES


class SpawnContextRef(BaseModel):
    """Resolved context payload sourced from one spawn."""

    model_config = ConfigDict(frozen=True)

    ref_kind: Literal["spawn"] = "spawn"
    spawn_id: str
    status: str
    agent: str
    desc: str
    model: str
    harness: str
    report_text: str | None = None
    harness_session_id: str | None = None
    chat_id: str | None = None
    history_id: UUID | None = None
    work_id: str | None = None
    work_goal: str | None = None
    task_cwd: str | None = None
    machine: str | None = None


class SessionContextRef(BaseModel):
    """Resolved context payload sourced from one chat/session."""

    model_config = ConfigDict(frozen=True)

    ref_kind: Literal["session"] = "session"
    chat_id: str
    primary_spawn_id: str | None = None
    history_id: UUID | None = None
    status: str
    agent: str
    model: str
    harness: str
    report_text: str | None = None
    harness_session_id: str | None = None
    work_id: str | None = None
    work_goal: str | None = None
    task_cwd: str | None = None
    machine: str | None = None


type ContextRef = SpawnContextRef | SessionContextRef


def _named(ref: ContextRef, ref_id: str) -> str:
    return f"{ref.machine}/{ref_id}" if ref.machine else ref_id


def resolved_context_ref_value(ref: ContextRef) -> str:

    return _named(ref, ref.chat_id if ref.ref_kind == "session" else ref.spawn_id)


def _message_line(target: str | None, status: str) -> list[str]:
    # Queued and finalizing spawns have no live control endpoint to take the message.
    if not target or not target.strip() or status != "running":
        return []
    return [f'- Still running; message it: `meridian message {target} "..."`']


def _unclosing(text: str) -> str:
    """*text* unable to open or close the block's tags."""

    return re.sub(r"<(/?)(prior-(?:session|spawn)-context)", r"<\\\1\2", text)


def _one_line(text: str) -> str:
    """A field meant to be one line, as one line that can't add headings, close the block's
    tags or end the code span it sits in: the record, or another machine's answer, may hold
    anything."""

    return _unclosing(" ".join(text.split()).replace("`", "'"))


def _work_lines(ref: ContextRef) -> list[str]:
    if not ref.work_id:
        return []
    lines = [f"**Work item:** {_one_line(ref.work_id)}"]
    if ref.work_goal:
        lines.append(f"**Work goal:** {_one_line(ref.work_goal)}")
    return lines


def _catch_up_steps(chat_id: str | None, work_id: str | None) -> list[str]:
    """Numbered steps, cheapest first; commands only, never transcript text."""

    steps: list[str] = []
    if work_id:
        steps.append(
            f"Recorded state first: `meridian work show {work_id}` names the work "
            "item's directory; read its `AGENTS.md`, plan and status there, and check "
            "open PRs."
        )
    if chat_id:
        steps.append(
            f"The end of the old session: `meridian session log {chat_id} "
            "--tail 20` (the user's last messages and the replies)."
        )
        steps.append(
            "Then search, only for what is still missing: "
            f"`meridian session search <query> --ref {chat_id}`."
        )
    return [f"{n}. {step}" for n, step in enumerate(steps, 1)]


def _render_context_ref(ref: ContextRef) -> str:
    status = _one_line(ref.status) or "unknown"
    agent = _one_line(ref.agent) or "n/a"
    if ref.ref_kind == "session":
        chat_id = _named(ref, ref.chat_id)
        spawn_id = _named(ref, ref.primary_spawn_id) if ref.primary_spawn_id else None
        tag = f'<prior-session-context chat="{chat_id}"'
        tag += f' primary_spawn="{spawn_id}">' if spawn_id else ">"
        header = [tag, f"# Session {chat_id}"]
        status_line = f"**Status:** {status} | **Agent:** {agent}"
        if spawn_id:
            status_line = f"**Primary spawn:** {spawn_id} | {status_line}"
        close = "</prior-session-context>"
    else:
        own_chat = (ref.chat_id or "").strip()
        chat_id = _named(ref, own_chat) if own_chat else None
        spawn_id = _named(ref, ref.spawn_id)
        header = [f'<prior-spawn-context spawn="{spawn_id}">', f"# Spawn {spawn_id}"]
        desc = _one_line(ref.desc) or "n/a"
        status_line = f"**Status:** {status} | **Agent:** {agent} | **Desc:** {desc}"
        close = "</prior-spawn-context>"

    lines = [*header, status_line]
    if ref.machine:
        lines.append(f"**Machine:** {ref.machine}")
    if ref.harness_session_id and ref.harness_session_id.strip():
        harness = _one_line(ref.harness) or "n/a"
        session = _one_line(ref.harness_session_id)
        lines.append(f"**Harness:** {harness} | **Harness session:** {session}")
    lines.extend(_work_lines(ref))
    if ref.task_cwd and ref.task_cwd.strip():
        where = f", a path on {ref.machine}" if ref.machine else ""
        lines.append(f"**Task directory:** `{_one_line(ref.task_cwd)}`{where}")

    has_report = bool(ref.report_text and ref.report_text.strip())
    if ref.report_text and has_report:
        lines.extend(["", "## Report", _unclosing(ref.report_text.strip())])
        commands: list[str] = []
    else:
        if status not in ACTIVE_SPAWN_STATUSES:
            lines.extend(["", "## Report", "No report available."])
        commands = _catch_up_steps(chat_id, ref.work_id)
    if spawn_id:
        commands.append(f"- Details: `meridian spawn show {spawn_id}`")
    if has_report and chat_id:
        commands.append(f"- Session transcript: `meridian session log {chat_id}`")
    # A session ref reaches its primary spawn through the chat ID.
    message_target = spawn_id if ref.ref_kind == "spawn" else chat_id if spawn_id else None
    commands.extend(_message_line(message_target, status))
    if commands:
        lines.extend(["", "## Catch up", *commands])
    lines.append(close)
    return "\n".join(lines)


def render_context_refs(refs: Sequence[ContextRef]) -> str:

    if not refs:
        return ""
    return "\n\n".join(_render_context_ref(ref) for ref in refs)


def context_ref_values(refs: Sequence[ContextRef]) -> tuple[str, ...]:

    return tuple(resolved_context_ref_value(ref) for ref in refs)


__all__ = [
    "ContextRef",
    "SessionContextRef",
    "SpawnContextRef",
    "context_ref_values",
    "render_context_refs",
    "resolved_context_ref_value",
]
