"""``meridian harness-hook agy <event>``: the ``SessionStart``, ``PreInvocation``, ``Stop`` hooks.

``agy`` runs this before model calls and at the end of each turn, and waits for it, so it
takes no blocking locks (at most a 0.5 s wait to register a conversation or to confirm a
batch), starts no process, imports nothing from the idle stack, and prints nothing when it
has no opinion (never ``{}``: ``agy`` reads some empty replies as a decision). Every failure
is swallowed: a broken hook must not break the person's session.

``Stop`` marks where a turn ends. It confirms the messages the turn showed the model
(``inbox.confirm``), asks the model once per turn to start the watcher (``watch.py``) when
none runs and ``agy`` is not in print mode, and otherwise removes the turn's ``busy``
mark. ``guard.sh`` creates ``busy`` on every ``PreInvocation``.
"""

from __future__ import annotations

import json
import os
import sys
import time
import traceback
from functools import cache
from pathlib import Path
from typing import Any

from meridian.lib.harness.agy import guidance, turn_queue
from meridian.lib.harness.agy.billing_fallback import billing_fallback
from meridian.lib.harness.agy.commands import HOOK_EVENTS
from meridian.lib.harness.agy.context import Segment, is_typed_step, read_segment, scan_since
from meridian.lib.harness.agy.state import (
    ADOPT_ENV,
    AGENT_ENV,
    APPROVAL_ENV,
    PLUGIN_APPROVALS,
    PROJECT_ENV,
    RUNNER_ENV,
    agy_root,
    ask_backoff_path,
    briefed_path,
    busy_path,
    child_stamp_path,
    injections_path,
    is_safe_id,
    process_dir,
    read_json,
    read_seen_offset,
    read_stopped_step,
    request_path,
    resolve_adopt_spawn_id,
    row_path,
    runs_print_mode,
    stopped_path,
    write_private_json,
    write_seen,
)
from meridian.lib.harness.agy.steps import inject_reply, system_message_step
from meridian.lib.harness.agy.user_settings import agy_user_settings
from meridian.lib.harness.agy.watch import start_instructions, watcher_running
from meridian.lib.harness.user_settings import ensure_user_settings
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.mux import current_mux_terminal
from meridian.lib.utils.jsonl import reverse_json_objects

_ERROR_LOG_LIMIT = 256 * 1024
# agy tells the model nothing about an Esc, so a woken model took up the stopped work again.
# In a system message, right after a tool's result, Claude took this for tool output.
_STOPPED_NOTE = (
    "[Meridian] The user pressed Esc to stop the previous turn. The work they stopped stays "
    "stopped until they ask for it again. What follows arrived through Meridian since then."
)


def run_hook(event: str, agy_pid: int, payload_text: str) -> str | None:
    """Return the JSON reply for ``agy``, or None for no opinion. Never raises."""

    if os.environ.get(RUNNER_ENV):
        return None
    try:
        return _handle(event, agy_pid, json.loads(payload_text))
    except Exception:
        _log_error(event)
        return None


def _handle(event: str, agy_pid: int, payload: dict[str, Any]) -> str | None:
    conversation = payload.get("conversationId")
    if event not in HOOK_EVENTS or not isinstance(conversation, str):
        return None
    if not is_safe_id(conversation):
        return None
    proc_dir = process_dir(agy_pid)
    if proc_dir is None:
        return None
    if event == "Stop":
        return _stop(agy_pid, proc_dir, conversation, payload)

    transcript = payload.get("transcriptPath")
    transcript = transcript if isinstance(transcript, str) else None
    request = read_json(request_path(proc_dir, conversation))
    registration: Segment | None = None
    if request is None:
        # Read once for the row's agent and the guidance, before the lock.
        registration = read_segment(transcript)
        # Under the conversation's lock, so a notice sweep that is settling this
        # conversation finishes first. A held lock means a sweep is mid-notice (seconds):
        # skip this call and register on the next hook instead of making the model wait.
        with turn_queue.hold(conversation, wait=turn_queue.HOOK_LOCK_WAIT_SECONDS) as acquired:
            if not acquired:
                return None
            request = _register(proc_dir, conversation, payload, registration, agy_pid=agy_pid)
        for warning in ensure_user_settings(agy_user_settings()):
            _log_error(warning)
    if request.get("role") == "subagent":
        return None

    try:
        texts = _guidance(
            proc_dir,
            conversation,
            Path(str(request.get("cwd") or Path.cwd().parent)),
            transcript,
            registration=registration,
            request=request,
            agy_pid=agy_pid,
        )
    except Exception:
        # Guidance and the turn queue are independent: a failure in either loses only its own.
        _log_error("guidance")
        texts = []
    injections: list[dict[str, object]] = []
    try:
        for entry in turn_queue.claim(conversation, transcript, proc_dir=proc_dir):
            texts.extend(entry.render_steps())
            if entry.kind == "peer":
                injections.append({"offset": entry.offset, "kind": "wake"})
            elif entry.kind == "prompt":
                injections.append({"offset": entry.offset, "kind": "prompt", "nonce": entry.id})
    except Exception:
        _log_error("turn_queue")
    if event == "PreInvocation" and child_stamp_path(proc_dir, conversation).exists():
        try:
            from meridian.lib.core.logging import configure_logging
            from meridian.lib.harness.agy.child_results import collect_for_turn

            configure_logging()
            if delivery_steps := collect_for_turn(proc_dir, conversation):
                texts.extend(delivery_steps)
                injections.append(
                    {"offset": turn_queue.transcript_size(transcript), "kind": "wake"}
                )
        except Exception:
            _log_error("child results")
    note: str | None = None
    starting = int(payload.get("invocationNum") or 0) == 0
    stopped = stopped_path(proc_dir, conversation)
    if injections and starting and stopped.exists():
        if _user_moved_on(proc_dir, conversation, transcript):
            stopped.unlink(missing_ok=True)
        else:
            note = _STOPPED_NOTE
    if injections:
        try:
            _append_injections(proc_dir, conversation, injections)
        except Exception:
            _log_error("injections")
    return inject_reply(texts, user_note=note) if texts else None


def _user_moved_on(proc_dir: Path, conversation: str, transcript: str | None) -> bool:
    """Whether the person typed a new prompt since the stopped turn's last step."""

    stopped_step = read_stopped_step(proc_dir, conversation)
    if stopped_step is None or not transcript:
        return False
    try:
        with Path(transcript).open("rb") as handle:
            for step in reverse_json_objects(handle):
                index = step.get("step_index")
                if type(index) is not int or index <= stopped_step:
                    return False
                if is_typed_step(step):
                    return True
    except OSError:
        return False
    return False


def _append_injections(proc_dir: Path, conversation: str, records: list[dict[str, object]]) -> None:
    path = injections_path(proc_dir, conversation)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = "".join(json.dumps(rec, separators=(",", ":")) + "\n" for rec in records).encode()
    fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_CLOEXEC, PRIVATE_FILE_MODE)
    try:
        os.write(fd, payload)
    finally:
        os.close(fd)


# Asks that ended with no watcher, in a row, before the hook backs off; each further miss
# doubles the turn ends skipped before the next ask, up to the cap.
_MISSES_BEFORE_BACKOFF = 2
_MAX_SKIPPED_TURN_ENDS = 32


def _stop(agy_pid: int, proc_dir: Path, conversation: str, payload: dict[str, Any]) -> str | None:
    """Confirm the turn's messages, ask once a turn for the watcher, end the turn's marks.

    Confirming comes first so an ask's early return cannot defer it: an Esc during the
    continuation fires no ``Stop``, and a batch that came back would wait for the next typed
    turn. The ask keeps the turn going, so ``busy`` stays; the continuation's own ``Stop`` has
    an ``executionNum`` above 0 and is not asked again. (``continuationActive`` says the same
    but was reported stuck at false on agy 1.5.25.) A subagent is never asked (its model would
    start a watcher the person's session does not own), a cancelled turn is not nagged, and
    a print-mode ``agy`` is never asked: it exits after its turn instead of waiting for a wake.
    A model or person that declines is asked again next turn. After two asks in a row ended
    with no watcher, the hook skips 2 turn ends, then asks again, then skips 4, 8 and so on
    up to 32, so a person who always declines pays little and a model that only forgot is
    asked again. A ``Stop`` that sees a watcher running clears it. Per conversation.
    """

    transcript = payload.get("transcriptPath")
    transcript = transcript if isinstance(transcript, str) else None
    try:
        turn_queue.confirm(conversation, transcript)
    except Exception:
        _log_error("confirm")
    try:
        request = read_json(request_path(proc_dir, conversation))
        if request is not None and request.get("role") != "subagent":
            backoff = ask_backoff_path(proc_dir, conversation)
            misses, skips = _read_backoff(backoff)
            if watcher_running(proc_dir, conversation):
                backoff.unlink(missing_ok=True)
            elif int(payload.get("executionNum") or 0) > 0:
                misses += 1
                skips = (
                    min(2 ** (misses - 1), _MAX_SKIPPED_TURN_ENDS)
                    if misses >= _MISSES_BEFORE_BACKOFF
                    else 0
                )
                _write_backoff(backoff, misses, skips)
            elif payload.get("terminationReason") != "USER_CANCELED" and not runs_print_mode(
                agy_pid
            ):
                if skips > 0:
                    _write_backoff(backoff, misses, skips - 1)
                else:
                    stopped_path(proc_dir, conversation).unlink(missing_ok=True)
                    return json.dumps(
                        {
                            "decision": "continue",
                            "reason": (
                                "Meridian: start this session's watcher so messages and finished "
                                "spawns can wake you while idle. "
                                f"{start_instructions(proc_dir.name)}"
                            ),
                        }
                    )
    except Exception:
        _log_error("Stop")
    stopped_path(proc_dir, conversation).unlink(missing_ok=True)
    busy_path(proc_dir, conversation).unlink(missing_ok=True)
    return None


def _read_backoff(path: Path) -> tuple[int, int]:
    try:
        misses, skips = (int(word) for word in path.read_text().split())
    except (OSError, ValueError):
        return 0, 0
    return max(misses, 0), max(skips, 0)


def _write_backoff(path: Path, misses: int, skips: int) -> None:
    atomic_write_text(path, f"{misses} {skips}", durable=False, permissions=PRIVATE_FILE_MODE)


def _guidance(
    proc_dir: Path,
    conversation: str,
    cwd: Path,
    transcript: str | None,
    *,
    registration: Segment | None,
    request: dict[str, Any],
    agy_pid: int,
) -> list[str]:
    """The guidance blocks the model's current context lacks.

    ``registration`` is the transcript as read when this call registered the conversation.

    Checked when this process registers the conversation (a resumed one may already hold
    them), when the server's row first exists (its facts), and when the context may have
    changed: a compaction, a transcript shorter than the last offset, or no ``seen`` file
    for a registered primary (an older build registered it). ``guard.sh`` starts the hook
    for the row and the first two. The row file is the server's signal that the row exists,
    so nothing waits for it. Markers are written before the text is built: a failure is
    logged by the caller and not retried, as a hook that failed on every call would delay
    the inbox behind it. Whenever this runs, ``seen`` advances to what it read, so
    ``guard.sh`` never rescans it.
    """

    registered = registration is not None
    seen = read_seen_offset(proc_dir, conversation)
    scan = scan_since(transcript, seen) if seen is not None else None
    recheck = scan is None or scan.recheck
    row = read_json(row_path(proc_dir, conversation))
    briefed = briefed_path(proc_dir, conversation)
    facts_due = row is not None and not briefed.exists()
    if not (registered or recheck or facts_due):
        if scan is not None and scan.end != seen:
            write_seen(proc_dir, conversation, scan.end, transcript)
        return []

    segment = registration or read_segment(transcript)
    # ``briefed`` before ``seen``: a failure between them leaves the recheck pending.
    if facts_due:
        briefed.parent.mkdir(parents=True, exist_ok=True)
        briefed.touch()
    write_seen(proc_dir, conversation, segment.end, transcript)

    # Read once, by the first block that needs it: each block's failure loses only that block.
    agent = cache(lambda: guidance.conversation(cwd, conversation, request))
    texts: list[str] = []
    if registered or recheck:
        try:
            fallback = billing_fallback(segment=segment)
            if (
                fallback is not None
                and (profile := fallback.profile(cwd, segment, lambda: agent().name)) is not None
            ):
                texts.append(profile)
        except Exception:
            _log_error("profile")
    # Capabilities differ across a project's first calls (its state ID appears with its
    # first row), so the static block is matched by its heading, the facts by their text.
    if (registered or recheck) and not segment.holds(guidance.STATIC_HEADING):
        try:
            texts.append(guidance.static_guidance(agent()))
        except Exception:
            _log_error("static guidance")
    if row is not None and (facts_due or recheck):
        try:
            facts = guidance.session_facts(row)
            if not segment.holds(facts):
                texts.append(facts)
        except Exception:
            _log_error("PreInvocation facts")
    if registered or recheck or facts_due:
        try:
            launch_spawn_id = resolve_adopt_spawn_id(os.environ.get(ADOPT_ENV), agy_pid)
            instructions = guidance.append_instructions(
                agent(), row=row, launch_spawn_id=launch_spawn_id
            )
            if instructions and not segment.holds(instructions):
                texts.append(instructions)
        except Exception:
            _log_error("append instructions")
    return texts


def _has_primary_request(proc_dir: Path) -> bool:
    for path in (proc_dir / "requests").glob("*.json"):
        existing = read_json(path)
        if existing is not None and existing.get("role") == "primary":
            return True
    return False


def _register(
    proc_dir: Path,
    conversation: str,
    payload: dict[str, Any],
    segment: Segment,
    *,
    agy_pid: int,
) -> dict[str, Any]:
    """Write this conversation's request file: its marker, and what the server will adopt."""

    approval = os.environ.get(APPROVAL_ENV) or None
    if approval is not None and approval not in PLUGIN_APPROVALS:
        _log_error(f"ignored {APPROVAL_ENV}={approval!r}: not an approval Meridian can set")
        approval = None
    role = "subagent" if _is_subagent(proc_dir, conversation, payload) else "primary"
    adopt_spawn_id = (
        resolve_adopt_spawn_id(os.environ.get(ADOPT_ENV), agy_pid)
        if role == "primary" and not _has_primary_request(proc_dir)
        else None
    )
    request: dict[str, Any] = {
        "conversation_id": conversation,
        "role": role,
        # The project: the profile and the row are resolved from it. agy's ``cwd`` is the
        # first of its sorted workspace paths, usually an ``--add-dir`` context root, so it is
        # not used. The launch command's handle names the launch directory; without it (a
        # plain ``agy``), the directory holding the plugin: agy runs a plugin's hooks from the
        # plugin's root, the ``.agy/`` Mars syncs into the project.
        "cwd": os.environ.get(PROJECT_ENV) or str(Path.cwd().parent),
        "workspace_paths": payload.get("workspacePaths"),
        "transcript_path": payload.get("transcriptPath"),
        "model": payload.get("modelName"),
        # Used only while the conversation has no record (``profile.py``).
        "agent": _named_agent(segment),
        "approval": approval,
        "initial_offset": segment.open_turn_offset,
        "registered_at": time.time(),
    }
    if adopt_spawn_id is not None:
        request["adopt_spawn_id"] = adopt_spawn_id
    # The request file keeps these keys: an upgraded hook writes it for a sensor still
    # running the previous build.
    term = current_mux_terminal(os.environ)
    if term is not None and term.kind == "tmux":
        request["terminal"] = {"tmux_pane": term.id, "tmux_socket": term.socket}
    elif term is not None:
        request["terminal"] = {"herdr_terminal": term.id}
    write_private_json(request_path(proc_dir, conversation), request)
    return request


def _named_agent(segment: Segment) -> str | None:
    """The profile the hook gave the conversation, whatever the process asks. Otherwise what
    ``meridian agy`` set in the command's environment, if the person ran it."""

    return (segment.profile if is_safe_id(segment.profile) else None) or (
        os.environ.get(AGENT_ENV) or None
    )


def _is_subagent(proc_dir: Path, conversation: str, payload: dict[str, Any]) -> bool:
    """A conversation is a subagent when a conversation of this ``agy`` process lists it.

    Neither the payload nor the environment says so, but ``agy`` writes the parent's
    ``subagents/<child>.json`` before the child's first hook (probe-native-hooks-3). This
    reads ``agy``'s undocumented store. A miss makes a subagent look like a short-lived
    primary, and, in a process whose command asked for the profile, gives it the parent's
    profile (``billing_fallback``): nothing cheaper says a conversation is a subagent.
    """

    artifact_dir = payload.get("artifactDirectoryPath")  # <store>/brain/<conversation>
    if not isinstance(artifact_dir, str):
        return False
    brain = Path(artifact_dir).parent
    return any(
        (brain / path.stem / ".system_generated" / "subagents" / f"{conversation}.json").exists()
        for path in (proc_dir / "requests").glob("*.json")
    )


def _log_error(event: str) -> None:
    try:
        log = agy_root() / "hook-errors.log"
        if log.exists() and log.stat().st_size > _ERROR_LOG_LIMIT:
            return
        log.parent.mkdir(parents=True, exist_ok=True)
        with log.open("a") as handle:
            stamp = time.strftime("%Y-%m-%dT%H:%M:%S")
            details = traceback.format_exc() + "\n" if sys.exception() is not None else ""
            handle.write(f"{stamp} {event}\n{details}")
    except Exception:
        pass


__all__ = ["inject_reply", "run_hook", "system_message_step"]
