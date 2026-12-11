"""What a person needs to decide about a session: continue it, hand it off, or leave it."""

from __future__ import annotations

from collections.abc import Callable, Mapping, Sequence
from pathlib import Path

from pydantic import BaseModel, ConfigDict

from meridian.lib.core.context_ref import strip_context_refs
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.harness.transcript import TranscriptMessage
from meridian.lib.launch.spawn_guidance import strip_launch_facts
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.markdown.types import MarkdownText
from meridian.lib.ops.locate import Located, SpawnHit
from meridian.lib.ops.session_reentry import decide_start_from, record_reentry
from meridian.lib.platform.mux import MuxTerminal, attach_command
from meridian.lib.state.history_index import indexed_chat_record
from meridian.lib.state.session_store import (
    SessionRecord,
    is_session_lease_owner_alive,
)
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import read_derived

_TURN_MAX_LINES = 15
_TURN_MAX_CHARS = 1500


class SessionTriage(BaseModel):
    """A session's state, the commands that re-enter it, and its first ask and last answer.

    Commands are written for the reader that asked, as ``command_for_reader`` prints them.
    """

    model_config = ConfigDict(frozen=True)

    state: str | None = None
    agent: str | None = None
    model: str | None = None
    harness: str | None = None
    message_command: str | None = None
    resume_command: str | None = None
    resume_blocked: str | None = None
    start_from_command: str | None = None
    mux_terminal: MuxTerminal | None = None
    attach_command: str | None = None
    asked: MarkdownText | None = None
    ended: MarkdownText | None = None


def _clip(text: str) -> str:
    lines = text.strip().splitlines()
    clipped = "\n".join(lines[:_TURN_MAX_LINES])
    if len(clipped) > _TURN_MAX_CHARS:
        clipped = clipped[:_TURN_MAX_CHARS].rstrip()
    if clipped != text.strip():
        clipped += "\n…"
    return clipped


def _turn(
    messages: Sequence[TranscriptMessage], role: str, display: Callable[[str], str]
) -> str | None:
    """The text of the first ``role`` turn in ``messages``, tool traffic skipped."""

    for message in messages:
        if message.kind != "interaction" or message.tool_call or message.is_tool_result:
            continue
        if message.role.strip().lower() != role:
            continue
        if text := display(message.content).strip():
            return _clip(text)
    return None


def _subject_records(
    subject: Located,
) -> tuple[Path, SessionRecord | None, SpawnRecord | None]:
    """The chat record and the spawn row behind ``subject``, whichever it named."""

    root = subject.runtime_root
    if isinstance(subject, SpawnHit):
        spawn = subject.spawn
        return root, indexed_chat_record(root, spawn.continue_chat_id), spawn
    chat = subject.chat
    spawn = read_derived(root, chat.spawn_id) if chat.spawn_id else None
    return root, chat, spawn


def _asked(
    messages: Sequence[TranscriptMessage], display: Callable[[str], str], *, spawned: bool
) -> str | None:
    """The first user turn without what Meridian put above it.

    Only a spawn's first turn starts with the launch facts; a primary's starts with what the user
    typed, so stripping it there could cut their first paragraph. Either can carry ``--from``.
    """

    def text(raw: str) -> str:
        shown = display(raw)
        return strip_context_refs(strip_launch_facts(shown) if spawned else shown)

    return _turn(messages, "user", text)


def session_triage(
    subject: Located | None,
    messages: Sequence[TranscriptMessage],
    display: Callable[[str], str],
    env: Mapping[str, str],
) -> SessionTriage:
    """The triage facts for ``subject``; only the turns when the transcript is a bare file."""

    ended = _turn(list(reversed(messages)), "assistant", display)
    if subject is None:
        return SessionTriage(asked=_asked(messages, display, spawned=True), ended=ended)
    root, chat, spawn = _subject_records(subject)
    asked = _asked(messages, display, spawned=chat is None or chat.kind != "primary")
    project = subject.project_root
    term = chat.mux_terminal if chat is not None else None
    facts: dict[str, object] = {
        "asked": asked,
        "ended": ended,
        "agent": (spawn.agent if spawn is not None else None)
        or (chat.agent if chat is not None else None),
        "model": (spawn.model if spawn is not None else None)
        or (chat.model if chat is not None else None),
        "harness": (spawn.harness if spawn is not None else None)
        or (chat.harness if chat is not None else None),
        "mux_terminal": term,
        "attach_command": attach_command(term, env) if term is not None else None,
    }
    if chat is not None and chat.kind == "primary":
        live = is_session_lease_owner_alive(root, chat.chat_id)
        facts["state"] = (
            "historical" if chat.record_mode == "historical" else "running" if live else "stopped"
        )
        if live:
            facts["message_command"] = command_for_reader(
                f'meridian message {chat.chat_id} "..."', project=project, ref=chat.chat_id
            )
        decision = record_reentry(chat, live=live)
        if decision.kind == "blocked":
            facts["resume_blocked"] = decision.reason
        else:
            facts["resume_command"] = command_for_reader(
                f"meridian --{'fork' if decision.kind == 'fork' else 'continue'} {chat.chat_id}",
                project=project,
            )
        if decide_start_from(chat).kind == "start-from":
            facts["start_from_command"] = command_for_reader(
                f"meridian --from {chat.chat_id}", project=project
            )
    elif spawn is not None:
        facts["state"] = spawn.status
        if is_active_spawn_status(spawn.status):
            message = command_for_reader(
                f'meridian message {spawn.id} "..."', project=project, ref=spawn.id
            )
            facts["message_command"] = message
            facts["resume_blocked"] = f"running; message it with `{message}`"
        else:
            facts["resume_command"] = command_for_reader(
                f'meridian spawn --continue {spawn.id} -p "..."', project=project
            )
        facts["start_from_command"] = command_for_reader(
            f'meridian spawn --from {spawn.id} -p "..."', project=project
        )
    return SessionTriage.model_validate(facts)


def _quote(text: str) -> list[str]:
    return [f"> {line}" if line else ">" for line in text.splitlines()]


def triage_markdown(triage: SessionTriage) -> str:
    """The block `session export` puts above the transcript."""

    lines = ["## Triage", ""]
    if triage.state:
        lines.append(f"- State: {triage.state}")
    if triage.resume_command:
        # A running primary can only be forked; the command says which it is.
        label = "Fork it" if " --fork " in triage.resume_command else "Continue it"
        lines.append(f"- {label}: `{triage.resume_command}`")
    elif triage.resume_blocked:
        lines.append(f"- Continue: blocked: {triage.resume_blocked}")
    if triage.start_from_command:
        lines.append(f"- Start fresh from it: `{triage.start_from_command}`")
    if triage.mux_terminal is not None:
        term = f"{triage.mux_terminal.kind} {triage.mux_terminal.label}".rstrip()
        attach = f", attach with `{triage.attach_command}`" if triage.attach_command else ""
        lines.append(f"- Terminal: {term}{attach}")
    for title, text in (("What it was asked", triage.asked), ("Where it ended", triage.ended)):
        if text:
            lines.extend(["", f"### {title}", "", *_quote(text)])
    return "\n".join(lines)


__all__ = ["SessionTriage", "session_triage", "triage_markdown"]
