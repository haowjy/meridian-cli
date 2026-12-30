"""Send a message to a session, a person or the inbox, and return what happened.

Nothing here prints: ``cli/message.py`` prints the result, and ``meridian inbox offer``
sends its notice through the same ``send_message``.
"""

from __future__ import annotations

import asyncio
import dataclasses
import errno
import json
import logging
import time
from collections.abc import Callable
from datetime import UTC, datetime
from pathlib import Path

from meridian.lib.core.caller_boundary import (
    SANDBOX_BLOCKED_SENTENCE,
    SANDBOX_DENIAL_ERRNOS,
    inside_launcher_sandbox,
)
from meridian.lib.core.delivery import SEND_TIMEOUT_SECONDS
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.process_start import starting_cwd, starting_env
from meridian.lib.core.refs import RefAmbiguous, RefNotFound, is_chat_id, is_spawn_id
from meridian.lib.harness.injected_marker import MARKER
from meridian.lib.inbox.filing import FilingOptions, file_from_command
from meridian.lib.inbox.store import MESSAGE_ID, InboxError
from meridian.lib.machines.ask import UPDATE_THERE
from meridian.lib.machines.call import (
    MESSAGE_LIMIT_SECONDS,
    Buffered,
    MachineRequest,
    call_machine,
)
from meridian.lib.machines.caller import (
    MachineCaller,
    build_machine_caller,
    caller_path,
    is_machine_call,
    machine_call_caller,
    machine_label,
)
from meridian.lib.machines.resolve import MachineError, other_machine
from meridian.lib.machines.results import Answered, NotSent, Unanswered
from meridian.lib.message.address import (
    AddressError,
    InboxAddress,
    MachineAddress,
    PersonAddress,
    SearchAddress,
    local_machine_name,
    parse_address,
)
from meridian.lib.message.people import deliver_to_person
from meridian.lib.message.recovery import plan_retry
from meridian.lib.message.reply import Sender, can_receive_reply, local_sender, machine_sender
from meridian.lib.message.result import (
    Delivered,
    Failed,
    Filed,
    MessageResult,
    Receiver,
    Recovery,
    Retry,
    Successor,
    also_continued,
    delivery_kind,
    error_kind,
    read_successors,
)
from meridian.lib.message.search import find_sessions, not_sent
from meridian.lib.message.successors import find_successors
from meridian.lib.message.wake import (
    held_reason,
    wait_for_answer,
    wait_note,
    wake_finished,
)
from meridian.lib.ops.locate import RunTarget, locate_run
from meridian.lib.ops.runtime import resolve_project_authority, resolve_runtime_root_for_read
from meridian.lib.ops.spawn.idle import row_idle
from meridian.lib.state.caller import find_caller_row, same_runtime_root
from meridian.lib.state.machine_ids import claim_root
from meridian.lib.state.saved_machines import SavedMachine
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import read_derived
from meridian.lib.streaming.control_socket import (
    MAX_REQUEST_BYTES,
    control_socket_path,
)
from meridian.lib.utils.json_shapes import json_object

logger = logging.getLogger(__name__)

# Above the server's send bound, so its failure text reaches the sender.
_RESPONSE_TIMEOUT_SECONDS = SEND_TIMEOUT_SECONDS + 2.0
_ENDPOINT_DISCOVERY_TIMEOUT_SECONDS = 30.0
_ENDPOINT_DISCOVERY_POLL_SECONDS = 0.1
_DISCOVERY_WAIT_NOTICE_SECONDS = 2.0
# Connect failures that mean the socket is not ready yet (starting up or reopening).
_CONNECT_RETRY_ERRNOS = frozenset(
    {errno.ENOENT, errno.ECONNREFUSED, errno.ENOTSOCK, errno.ENOTDIR, errno.EISDIR}
)


def _held_if_cold(target: RunTarget, record: SpawnRecord, receiver: Receiver) -> Failed | None:
    """``Failed("cold")`` when the session is idle past its cache's expiry and the
    ``wake`` setting holds it, else ``None``.

    The same ``idle`` ``spawn list --json`` shows; a session with no idle data is not cold,
    and neither is one in a turn right now (``spawn_idle`` reads that as no idle stretch).
    Runs before any byte is sent, so ``cold`` always means nothing was delivered.
    """

    idle = row_idle(target.runtime_root, record)
    if idle is None or idle.warm_until is None:
        return None
    now = datetime.now(UTC)
    if datetime.fromisoformat(idle.warm_until) > now:
        return None
    reason = held_reason(target, record, cache_expired=True)
    if reason is None:
        return None
    idle_for = _duration_text((now - datetime.fromisoformat(idle.since)).total_seconds())
    cost = record.total_usage.total_cost_usd
    cost_text = f"${cost:.2f}" if cost else "nothing recorded"
    return Failed(
        "cold",
        f"spawn {record.id} is cold: idle for {idle_for}, past its prompt cache's expiry. "
        f"Model {record.model or 'unknown'}; cost so far {cost_text}. Waking it re-reads the whole "
        f"conversation. Nothing was sent. {reason}",
        receiver,
    )


def _duration_text(seconds: float) -> str:
    minutes = int(seconds // 60)
    if minutes < 60:
        return f"{max(minutes, 1)} min"
    return f"{minutes // 60} h {minutes % 60} min"


def framed_message(message: str, sender: Sender | None = None) -> str:
    """Open the message with its sender and, when it exists, a way to answer.

    A session that receives a message otherwise cannot tell which session sent it, or where
    to reply. The frame is text, not wire metadata: every harness's delivery path carries it
    unchanged. *sender* is ``None`` when the message has no sender identity.
    """

    if sender is None:
        provenance = (
            f"{MARKER} Message sent from outside any session (by Meridian, a person, or a script); "
            "it has no reply address."
        )
    elif sender.reply is None:
        provenance = f"{MARKER} Message from {sender.where}; {sender.no_reply}."
    else:
        provenance = f"{MARKER} Message from {sender.where}. To answer, run `{sender.reply}`."
    return f"{provenance}\n\n{message}"


def _local_sender(
    sender_spawn_id: str | None,
    *,
    sender_root: Path | None,
    runtime_root: Path,
    reply_project: Path,
) -> Sender | None:
    """The sender on this machine: its record names its current chat, the ID to answer.

    Without a record the frame still names the sender, without a reply route.
    """

    found = find_caller_row(sender_spawn_id, sender_root) if sender_spawn_id is not None else None
    root, sender = found if found is not None else (sender_root, None)
    can_reply = sender is not None and root is not None and can_receive_reply(sender, root)
    # The sender's current chat: after a /clear the entry chat is a past session.
    reply_id = (sender.continue_chat_id or sender.id) if sender is not None and can_reply else None
    return local_sender(
        sender_spawn_id,
        chat_id=sender.continue_chat_id if sender is not None else None,
        reply_id=reply_id,
        claimed=reply_id is not None and claim_root(reply_id) is not None,
        reply_project=reply_project if root != runtime_root else None,
    )


def _socket_dir_visible(path: Path) -> bool:
    try:
        return path.is_dir()
    except OSError:
        return False


async def _send_and_receive(
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    line: bytes,
) -> bytes:
    try:
        writer.write(line)
        await writer.drain()
        return await asyncio.wait_for(reader.readline(), timeout=_RESPONSE_TIMEOUT_SECONDS)
    finally:
        writer.close()
        await writer.wait_closed()


async def _exchange(
    reader: asyncio.StreamReader, writer: asyncio.StreamWriter, line: bytes, spawn_id: str
) -> dict[str, object] | str:
    """One try from the first written byte: the parsed answer, or why there is none.

    Whatever goes wrong in it, the session may have the message, so a failure nobody listed
    must not read as one that sent nothing.
    """

    try:
        response_data = await _send_and_receive(reader, writer, line)
        if not response_data:
            return f"spawn {spawn_id} closed the connection without an answer"
        parsed = json_object(json.loads(response_data.decode("utf-8")))
        if parsed is None or not isinstance(parsed.get("ok"), bool):
            return f"invalid response from spawn {spawn_id}"
        return parsed
    except TimeoutError:
        return f"timed out waiting for response from spawn {spawn_id}"
    except (ConnectionResetError, BrokenPipeError):
        return f"connection to spawn {spawn_id} was reset"
    except Exception as exc:
        # Includes a reply over asyncio's 64 KiB line limit and one that isn't JSON.
        return f"no usable answer from spawn {spawn_id} ({exc})"


async def _send_to_session(
    session_id: str,
    text: str,
    receiver: Receiver,
    *,
    sender_spawn_id: str | None,
    sender_project_root: Path | None,
    wake: bool,
    on_wait: Callable[[str], None] | None = None,
) -> MessageResult:
    """Deliver to the session here that *session_id* names. An answer that it can't take the
    message, or that the message woke it, also names the sessions its work moved on to."""

    project_root = resolve_project_authority().project_root
    current_root = resolve_runtime_root_for_read(project_root)
    try:
        target = locate_run(project_root, session_id)
    except RefAmbiguous as exc:
        return Failed("ambiguous", str(exc), receiver)
    except RefNotFound as exc:
        return Failed("not_found", str(exc), receiver)
    except ValueError as exc:
        return Failed("usage", str(exc), receiver)
    sender_root = (
        resolve_runtime_root_for_read(sender_project_root)
        if sender_project_root is not None
        else current_root
    )
    result = await _deliver(
        target,
        text,
        dataclasses.replace(receiver, spawn_id=str(target.spawn_id), chat_id=target.chat_id),
        sender_spawn_id=sender_spawn_id,
        sender_root=sender_root,
        sender_project=sender_project_root or project_root,
        wake=wake,
        on_wait=on_wait,
    )
    if isinstance(result, Failed):
        if result.retry is None or result.kind not in ("not_running", "cold"):
            return result
        live_only = result.kind == "cold"
    elif isinstance(result, Delivered) and result.woken:
        live_only = True
    else:
        return result
    # Best-effort enrichment only: a failure here must never alter a delivered wake or refusal.
    try:
        # A caller on another machine is in no project here.
        found = (
            find_caller_row(sender_spawn_id, sender_root)
            if sender_spawn_id is not None and not is_machine_call()
            else None
        )
        caller = found[1].id if found and same_runtime_root(found[0], target.runtime_root) else None
        successors = find_successors(target, caller=caller, live_only=live_only)
        if not successors:
            return result
        if isinstance(result, Failed):
            assert result.retry is not None
            return dataclasses.replace(
                result, retry=dataclasses.replace(result.retry, successors=successors)
            )
        also = also_continued(
            target.chat_id or target.spawn_id,
            successors,
            machine=machine_label() if is_machine_call() else None,
        )
        return dataclasses.replace(
            result,
            note="\n".join(filter(None, (result.note, also))),
            successors=successors,
        )
    except Exception:
        logger.debug("Successor enrichment failed", exc_info=True)
        return result


async def _deliver(
    target: RunTarget,
    text: str,
    receiver: Receiver,
    *,
    sender_spawn_id: str | None,
    sender_root: Path | None,
    sender_project: Path,
    wake: bool,
    on_wait: Callable[[str], None] | None,
) -> MessageResult:
    """Deliver through a session's control socket, or wake a finished spawn with the message.

    A launch that has stopped taking messages keeps its row ``running`` until its runner has
    closed. It refuses them as ``not_running`` or its socket is already gone, and either way
    nothing was sent: the message waits for the launch to end, then wakes the spawn.

    Up to the first written byte a failure has the kind of its cause. After it, any
    outcome without a parsed answer is ``maybe_delivered``: the session may have the
    message, and a script that read it as a plain failure would send it twice.
    """

    runtime_root = target.runtime_root
    spawn_id = str(target.spawn_id)

    def ended(record: SpawnRecord | None) -> Failed | None:
        name = f"chat {target.chat_id}" if target.chat_id is not None else spawn_id
        if record is None:
            reason = f"{name} is no longer available"
        elif target.is_live(record):
            return None
        elif is_active_spawn_status(record.status):
            reason = (
                f"{name} no longer has a running session "
                f"({spawn_id} moved to {record.current_chat_id})"
            )
        else:
            reason = f"{name} already finished ({record.status})"
        return plan_retry(
            Failed("not_running", f"{reason}; nothing was sent.", receiver), target, record
        )

    sandbox = inside_launcher_sandbox()
    socket_path = control_socket_path(runtime_root, spawn_id)
    record = read_derived(runtime_root, spawn_id)
    if record is not None and receiver.chat_id is None:
        receiver = dataclasses.replace(receiver, chat_id=record.continue_chat_id)
    if (
        record is not None
        and target.is_live(record)
        and not wake
        and (cold := _held_if_cold(target, record, receiver)) is not None
    ):
        return plan_retry(cold, target, record)

    remote = machine_call_caller()
    if remote is not None:
        sender = machine_sender(remote)
    else:
        sender = _local_sender(
            sender_spawn_id,
            sender_root=sender_root,
            runtime_root=runtime_root,
            reply_project=sender_project,
        )
    framed = framed_message(text.strip(), sender)

    # The server limit applies to the encoded line (JSON escapes non-ASCII to 6 bytes).
    request: dict[str, object] = {"type": "user_message", "text": framed}
    if remote is not None:
        if remote.spawn_id is not None and remote.project_root is not None:
            request["sender"] = {
                "spawn_id": remote.spawn_id,
                "project_root": remote.project_root,
                "machine_id": remote.machine_id,
                "reply_id": remote.reply_id,
                "claimed": remote.claimed,
            }
    elif sender_spawn_id is not None:
        request["sender"] = {
            "spawn_id": sender_spawn_id,
            "project_root": sender_project.as_posix(),
        }
    line = (json.dumps(request, separators=(",", ":")) + "\n").encode("utf-8")
    if len(line) > MAX_REQUEST_BYTES:
        return Failed(
            "too_large",
            f"message is over the {MAX_REQUEST_BYTES // (1024 * 1024)} MiB limit",
            receiver,
        )

    started = time.monotonic()
    wait_notified = False
    wait_command: str | None = None
    while True:
        if (failure := ended(record)) is not None:
            if record is None or failure.retry is None or failure.retry.wake is None:
                return failure
            reason = held_reason(target, record, cache_expired=failure.retry.cache_expired)
            if not wake and reason is not None:
                return dataclasses.replace(failure, text=f"{failure.text} {reason}")
            woken = await wake_finished(failure, target, record, framed)
            if woken is not None:
                return woken
            # Another sender woke it, so the message goes to that launch.
            wait_command = wait_for_answer(target, record, failure.retry)
            record = read_derived(runtime_root, spawn_id)
            continue
        assert record is not None

        refusal: str | None = None
        connect_errno: int | None = None
        try:
            reader, writer = await asyncio.open_unix_connection(str(socket_path))
        except PermissionError:
            return Failed("sandboxed", SANDBOX_BLOCKED_SENTENCE, receiver)
        except OSError as exc:
            if exc.errno not in _CONNECT_RETRY_ERRNOS:
                raise
            connect_errno = exc.errno
            if sandbox is True and not _socket_dir_visible(socket_path.parent):
                # The sandbox hides the socket directory itself; waiting would end in no_route.
                return Failed("sandboxed", SANDBOX_BLOCKED_SENTENCE, receiver)
        else:
            answer = await _exchange(reader, writer, line, spawn_id)
            if isinstance(answer, str):
                return Failed(
                    "maybe_delivered",
                    f"{answer}; the message may have been delivered and was not resent",
                    receiver,
                )
            if answer["ok"] is True:
                # A server without ``delivery`` (an older build) does not say how far the
                # message got, so claim only that it was posted.
                note = answer.get("note")
                notes = [note] if isinstance(note, str) else []
                if wait_command is not None:
                    notes.append(
                        f"{spawn_id} had finished, and another message was waking it. "
                        + wait_note(wait_command)
                    )
                return Delivered(
                    delivery_kind(answer.get("delivery")),
                    f"spawn {spawn_id}",
                    "\n".join(notes) or None,
                    receiver,
                    wait_command=wait_command,
                )
            # A server without ``kind`` is an older build, which can't tell a refusal from a
            # delivery that may have arrived; the only safe reading is the second.
            error_value = answer.get("error")
            refusal = error_value.strip() if isinstance(error_value, str) else ""
            refusal = refusal or "unknown error"
            kind = error_kind(answer.get("kind"), unknown="maybe_delivered")
            if kind != "not_running":
                return Failed(kind, refusal, receiver)

        waited = time.monotonic() - started
        if waited >= _ENDPOINT_DISCOVERY_TIMEOUT_SECONDS:
            return plan_retry(
                Failed(
                    "no_route",
                    _no_route_text(
                        record, socket_path, refusal=refusal, errno_=connect_errno, sandbox=sandbox
                    ),
                    receiver,
                ),
                target,
                record,
            )
        if on_wait is not None and not wait_notified and waited >= _DISCOVERY_WAIT_NOTICE_SECONDS:
            wait_notified = True
            what = f"{spawn_id}'s message socket" if refusal is None else f"{spawn_id} to close"
            on_wait(f"Waiting for {what} (up to {int(_ENDPOINT_DISCOVERY_TIMEOUT_SECONDS)} s)...")
        await asyncio.sleep(
            min(_ENDPOINT_DISCOVERY_POLL_SECONDS, _ENDPOINT_DISCOVERY_TIMEOUT_SECONDS - waited)
        )
        # A runner that died releases its launch lock, so the derived row ends the wait.
        record = read_derived(runtime_root, spawn_id)
        if record is not None and receiver.chat_id is None:
            receiver = dataclasses.replace(receiver, chat_id=record.continue_chat_id)


def _no_route_text(
    record: SpawnRecord,
    socket_path: Path,
    *,
    refusal: str | None,
    errno_: int | None,
    sandbox: bool | None,
) -> str:
    """Why a running session could not be reached in the time a message waits for one."""

    if refusal is not None:
        return (
            f"spawn {record.id} takes no more messages ({refusal}) but had not finished after "
            f"{int(_ENDPOINT_DISCOVERY_TIMEOUT_SECONDS)} s; nothing was sent. "
            "Resend once it has finished."
        )
    if record.kind == "primary":
        cause = "It may run without a message channel or its socket was removed."
        terminal = ", or paste it into its terminal"
    else:
        cause = "Its socket may have been removed, or the socket directory is blocked."
        terminal = ""
    state = "is missing" if errno_ == errno.ENOENT else "is not accepting connections"
    text = (
        f"spawn {record.id} is running, but its message socket ({socket_path}) {state}; "
        f"nothing was sent. {cause} Resend when it's reachable, or end it and relaunch "
        f"with --continue to keep its address (--from gives it a new ID){terminal}"
    )
    return f"{text}; {SANDBOX_BLOCKED_SENTENCE}" if sandbox is None else f"{text}."


def _delivered_or_failed(
    answer: Answered, receiver: Receiver, machine: str, to: str
) -> MessageResult:
    """The other side's ``message --json`` object as a result; anything else it printed means
    the message may have arrived. *to* is how the text output names the receiver."""

    def uncertain(why: str) -> Failed:
        return Failed(
            "maybe_delivered",
            f"{why}; the message may have been delivered and was not resent",
            receiver,
        )

    parsed = None
    for line in reversed(answer.stdout.strip().splitlines()):
        try:
            parsed = json_object(json.loads(line))
        except ValueError:
            continue
        break
    if parsed is None or not isinstance(parsed.get("ok"), bool):
        detail = answer.stderr.strip().splitlines()[-1:] or [f"exit status {answer.exit}"]
        return uncertain(f"{machine} gave no usable answer ({detail[0]})")
    # They go into this side's output and an offer's record: only an ID's shape is let through.
    ids = {
        key: value
        for key, shaped in (("spawn_id", is_spawn_id), ("chat_id", is_chat_id))
        if isinstance(value := parsed.get(key), str) and shaped(value)
    }
    receiver = dataclasses.replace(receiver, **ids)
    if parsed["ok"] is True and parsed.get("delivery") == "inbox":
        # It goes into this side's output: only an ID's shape is let through.
        filed = parsed.get("message")
        if not isinstance(filed, str) or MESSAGE_ID.fullmatch(filed) is None:
            return uncertain(f"{machine} filed the message and gave no usable ID")
        return Filed(filed, receiver)
    if parsed["ok"] is True:
        note = parsed.get("note")
        wait_command = parsed.get("wait_command")
        return Delivered(
            delivery_kind(parsed.get("delivery")),
            to,
            note if isinstance(note, str) else None,
            receiver,
            woken=parsed.get("woken") is True,
            wait_command=wait_command if isinstance(wait_command, str) else None,
            successors=read_successors(parsed.get("successors")),
        )
    error = json_object(parsed.get("error")) or {}
    given = error.get("text")
    text = given.strip() if isinstance(given, str) and given.strip() else "unknown error"
    kind = error_kind(error.get("kind"), unknown="maybe_delivered")
    recovery = None
    retry = None
    if kind in {"not_running", "cold", "no_route"}:
        path, command, wake_command, alternative = (
            error.get(k) for k in ("saved_path", "command", "wake_command", "alternative_command")
        )
        if isinstance(command, str) and (path is None or isinstance(path, str)):
            recovery = Recovery(
                path,
                command,
                wake_command if isinstance(wake_command, str) else None,
                alternative if isinstance(alternative, str) else None,
            )
        if (plan := json_object(error.get("retry"))) is not None:

            def session_id(name: str, *, chat: bool = True, spawn: bool = True) -> str | None:
                value = plan.get(name)
                if isinstance(value, str) and (
                    (spawn and is_spawn_id(value)) or (chat and is_chat_id(value))
                ):
                    return value
                return None

            project = plan.get("project")
            primary = kind == "no_route" and plan.get("primary") is True
            resume = session_id("resume", chat=primary)
            wake = session_id("wake") if kind != "no_route" else None
            resend = session_id("resend") if kind == "no_route" else None
            # An older build sends no list: its IDs keep their -C.
            claimed = plan.get("claimed")
            successors = (
                read_successors(plan.get("successors")) if kind in ("not_running", "cold") else ()
            )
            moved_to = session_id("moved_to", spawn=False) if kind == "not_running" else None
            if not successors and moved_to is not None:
                # All an older build says of a session that ran `/clear` is where it is now.
                successors = (
                    Successor(
                        chat_id=moved_to,
                        spawn_id=receiver.spawn_id,
                        kind="primary",
                        relation="moved",
                        hops=1,
                        live=True,
                        status="running",
                        claimed=isinstance(claimed, list) and moved_to in claimed,
                    ),
                )
            retry = Retry(
                source=session_id("source"),
                resume=resume,
                resume_refused=plan.get("resume_refused") is True,
                project=caller_path(project) if isinstance(project, str) else None,
                wake=wake,
                resend=resend,
                primary=primary,
                # An older build sends none: `--continue` comes first, as it did there.
                cache_expired=(
                    resend is None and resume is not None and plan.get("cache_expired") is True
                ),
                claimed=tuple(
                    dict.fromkeys(
                        ref
                        for ref in (resume, wake, resend)
                        if ref is not None and isinstance(claimed, list) and ref in claimed
                    )
                ),
                successors=successors,
            )
            # Only a finished spawn's `not_running` has a `resume`.
            if kind == "not_running" and resume and plan.get("wakes_finished") is not True:
                text = (
                    f"{text} {machine} runs an older Meridian ({answer.version}), where a message "
                    f"can't wake a finished spawn, even with `--wake`: {UPDATE_THERE} and send it "
                    "again, or continue the spawn yourself."
                )
    return Failed(
        kind,
        text,
        receiver,
        recovery,
        retry,
    )


def _send_to_machine(
    machine: SavedMachine,
    address: str,
    flags: list[str],
    text: str,
    receiver: Receiver,
    *,
    caller: MachineCaller,
) -> MessageResult:
    """Deliver through ``machine run`` on a saved machine: that machine's own ``message`` does the
    delivery, so its result is read back, never re-derived here. *address* is the address as
    that machine takes it, a bare ID. The text goes on stdin, never in ``argv``:
    one argument is limited to 128 KiB and a message may be 16 MiB.

    It blocks, as ``wake.py`` does: a worker thread can't wake asyncio in Codex's sandbox."""

    argv = ["message", address, "-", "--json", *flags]
    result = call_machine(
        machine.ssh,
        MachineRequest(argv, caller),
        Buffered.for_seconds(MESSAGE_LIMIT_SECONDS, text=text),
        expect_id=machine.id,
        label=machine.name,
    )
    match result:
        case NotSent(kind, why):
            return Failed(kind, why, receiver)
        case Unanswered(why):
            return Failed(
                "maybe_delivered",
                f"{why}; the message may have been delivered and was not resent",
                receiver,
            )
        case Answered():
            return _delivered_or_failed(result, receiver, machine.name, f"{machine.name}/{address}")


async def _send_to_match(
    parsed: SearchAddress,
    message: str,
    typed: str,
    *,
    machine: SavedMachine | None,
    here_only: bool,
    sender_spawn_id: str | None,
    sender_project_root: Path | None,
    wake: bool,
    on_wait: Callable[[str], None] | None,
) -> MessageResult:
    """Send to the one session a search chose, by its ID: from there on every rule for an ID
    applies. The global options stay behind, since none of them helps find the session."""

    search = find_sessions(
        parsed, machine=machine, here_only=here_only, sender_spawn_id=sender_spawn_id
    )
    if search.chosen is None:
        return not_sent(search, Receiver(address=typed))
    result = await send_message(
        search.chosen.address,
        message,
        sender_spawn_id=sender_spawn_id,
        sender_project_root=sender_project_root,
        wake=wake,
        on_wait=on_wait,
    )
    assert not isinstance(result, Filed)
    receiver = dataclasses.replace(result.receiver, address=typed)
    return dataclasses.replace(result, receiver=receiver, search=search)


async def send_message(
    ref: str,
    message: str,
    *,
    sender_spawn_id: str | None = None,
    sender_project_root: Path | None = None,
    wake: bool = False,
    filing: FilingOptions | None = None,
    machine: SavedMachine | None = None,
    machine_options: tuple[str, ...] = (),
    here_only: bool = False,
    on_wait: Callable[[str], None] | None = None,
) -> MessageResult:
    """Send *message* to the receiver *ref* names and return what happened.

    *ref* is a spawn ID, a chat ID, ``<machine>/<id>``, ``<project>/<role>``, an ``@person`` or
    ``inbox``. Another
    machine's inbox is the CLI's: ``meridian message <machine>/inbox`` runs there whole.
    *sender_project_root* is the sender's project when it differs from this one; the sender's
    record is read from there. *filing* holds the flags of the ``inbox`` address. *machine* is
    the other machine startup already resolved for the address, with *machine_options* the
    global options that go with the call there. *here_only* keeps a search on this machine, when
    the user named it. Nothing is printed.
    """

    address = ref.strip()
    text = message.strip()
    receiver = Receiver(address=address or None)
    if not address:
        return Failed(
            "usage",
            "an address is required: a spawn ID, a chat ID, `<machine>/<id>`, `<project>/<role>`, "
            "an @person, `inbox` or `<machine>/inbox`",
            receiver,
        )
    if not text:
        return Failed("usage", "message is required", receiver)
    try:
        target = machine if machine is not None else other_machine([address], option_machine=None)
        # Only now is it known which machine the address is on: an unknown one names none.
        receiver = dataclasses.replace(
            receiver, machine=target.name if target is not None else local_machine_name()
        )
        parsed = parse_address(address, machine=target)
        if isinstance(parsed, InboxAddress):
            if wake:
                raise AddressError("usage", "--wake belongs to a session address, not the inbox")
            try:
                return file_from_command(
                    text,
                    filing or FilingOptions(),
                    receiver,
                    sender_spawn_id=sender_spawn_id,
                    sender_project_root=sender_project_root,
                )
            except InboxError as exc:
                return Failed(exc.kind, str(exc), receiver)
            except OSError as exc:
                if exc.errno not in SANDBOX_DENIAL_ERRNOS or inside_launcher_sandbox() is False:
                    raise
                return Failed("sandboxed", SANDBOX_BLOCKED_SENTENCE, receiver)
        if filing is not None and filing.given():
            raise AddressError(
                "usage", f"{', '.join(filing.given())} belongs to the `inbox` address"
            )
        if isinstance(parsed, PersonAddress):
            if wake:
                raise AddressError("usage", "--wake belongs to a session address, not an @ address")
            return await deliver_to_person(
                parsed.address, text, receiver, env=starting_env(), cwd=starting_cwd()
            )
        if isinstance(parsed, SearchAddress):
            return await _send_to_match(
                parsed,
                message,
                address,
                machine=target,
                here_only=here_only,
                sender_spawn_id=sender_spawn_id,
                sender_project_root=sender_project_root,
                wake=wake,
                on_wait=on_wait,
            )
        if isinstance(parsed, MachineAddress):
            flags = list(machine_options)
            if wake:
                flags.append("--wake")
            return _send_to_machine(
                parsed.machine,
                parsed.id,
                flags,
                message,
                receiver,
                caller=build_machine_caller(),
            )
        return await _send_to_session(
            parsed.id,
            message,
            receiver,
            sender_spawn_id=sender_spawn_id,
            sender_project_root=sender_project_root,
            wake=wake,
            on_wait=on_wait,
        )
    except (AddressError, MachineError) as exc:
        return Failed(exc.kind, exc.text, receiver)
    except Exception as exc:
        # Only what happens before a route writes: each route answers its own failures after.
        return Failed("failed", str(exc) or type(exc).__name__, receiver)


__all__ = ["framed_message", "send_message"]
