"""``meridian message``: send a message to a session or a person.

``lib/message/send.py`` sends and returns a result; ``run_message`` prints it.
"""

from __future__ import annotations

import asyncio
import sys
from pathlib import Path
from typing import Annotated, Final

from cyclopts import Parameter

from meridian.cli.app_tree import message_app
from meridian.cli.invocation import get_global_options
from meridian.cli.params import Carried, ForwardInHandler, Stdin, Target
from meridian.lib.inbox.filing import FilingOptions
from meridian.lib.machines.caller import is_machine_call, read_parameter_text
from meridian.lib.message.address import answers_here
from meridian.lib.message.recovery import recover_for_sender
from meridian.lib.message.result import Failed, MessageResult, Receiver, print_result
from meridian.lib.message.send import send_message
from meridian.lib.state.caller import caller_spawn_id

MESSAGE_ADDRESS_HELP: Final = (
    "Required. Where the message goes: a session's spawn ID or chat ID (that chat's "
    "session), `<machine>/<id>` for a session on a saved machine (`meridian machine list`), "
    "`<project>/<role>` for the primary session running that agent in that project, on any "
    "saved machine (`<machine>/<project>/<role>` or `--machine` looks on one), "
    "`@person` for a person, or `inbox` to leave it in this machine's inbox for a session to "
    "take (`<machine>/inbox` for a saved machine's). Part of a project's or role's name lists "
    "what it finds and sends nothing. A new ID works from any directory; "
    "`-C <project>` reaches an ID issued before "
    "machine-wide IDs in another project. For an old ID on another machine: "
    "`--machine <name> -C <path on that machine>`, after the address."
)
MESSAGE_WAKE_HELP: Final = (
    "Wake the session whatever its prompt cache: deliver to one that is idle past its cache's "
    "expiry, or continue a finished spawn in the background, even a cancelled one. Waking a cold "
    "session re-reads the whole conversation. Without it the `[idle] wake` setting decides: by "
    "default a finished spawn is woken only while its cache is warm, and an idle cold session is "
    "held (kind `cold`); one whose context is under `[idle] min_warm_tokens` (default 100,000) "
    "is woken or reached either way. A finished primary is never woken. "
    "Best effort: a session that reports no idle state is "
    "never held. Not valid with an `@` address or with `inbox`."
)
MESSAGE_TEXT_HELP: Final = (
    "Message text, or `-` to read it from stdin. Put long content in a file and send its path; "
    "for another machine send the content, or put it in the work item's directory: a path "
    "means nothing there."
)
_INBOX_ONLY: Final = "Only with an `inbox` address."
MESSAGE_PROJECT_ID_HELP: Final = (
    "The project the message is for, by project ID: sessions in other projects don't see it. "
    "Only from a process no session runs; a session's message carries its own. It needs no "
    "local copy of that project; the global `--project` chooses the project a command runs in. "
    f"{_INBOX_ONLY}"
)
MESSAGE_REPLY_TO_HELP: Final = (
    "The address an answer goes to (a session ID, `<machine>/<id>` or an @person) when it is "
    f"not the sender. {_INBOX_ONLY}"
)
MESSAGE_VIA_PROGRAM_HELP: Final = (
    f"The outside program that passes the message on, shown as its claim. {_INBOX_ONLY}"
)
MESSAGE_VIA_REF_HELP: Final = (
    "That program's own ID for the message. The same program and ref filed twice is one "
    f"inbox message. {_INBOX_ONLY}"
)
MESSAGE_VIA_SENDER_HELP: Final = f"Who that program says wrote the message. {_INBOX_ONLY}"


def _read_message(message: str, prompt_file: str | None) -> tuple[str, Path | None]:
    if prompt_file is None:
        return (sys.stdin.read() if message == "-" else message), None
    if message:
        raise ValueError("pass message text or --prompt-file, not both")
    if prompt_file == "-":
        return sys.stdin.read(), None
    return read_parameter_text(Carried.PROMPT, prompt_file, label="prompt"), Path(prompt_file)


def _print_wait(line: str) -> None:
    print(line, file=sys.stderr, flush=True)


def run_message(
    ref: str,
    message: str,
    wake: bool = False,
    filing: FilingOptions | None = None,
    *,
    prompt_file: str | None = None,
) -> None:
    """The body of ``meridian message``."""

    options = get_global_options()
    json_mode = options.output.format == "json"
    result: MessageResult
    try:
        text, prompt_path = _read_message(message, prompt_file)
    except UnicodeDecodeError as exc:
        result = Failed("usage", f"message is not UTF-8 text: {exc}", Receiver(address=ref.strip()))
    except (OSError, ValueError) as exc:
        result = Failed("usage", str(exc), Receiver(address=ref.strip()))
    else:
        caller = options.caller
        forwarding = options.forwarding
        result = asyncio.run(
            send_message(
                ref,
                text,
                sender_spawn_id=caller.spawn_id if caller is not None else caller_spawn_id(),
                sender_project_root=caller.project_root if caller is not None else None,
                wake=wake,
                filing=filing,
                machine=forwarding.machine if forwarding is not None else None,
                machine_options=forwarding.options if forwarding is not None else (),
                here_only=options.machine_is_here,
                on_wait=None if is_machine_call() else _print_wait,
            )
        )
        if isinstance(result, Failed) and not is_machine_call():
            result = recover_for_sender(
                result,
                text,
                machine=(
                    result.search.machine
                    if result.search is not None
                    else forwarding.machine.name
                    if forwarding is not None
                    else None
                ),
                prompt_path=prompt_path,
            )
    raise SystemExit(print_result(result, json_mode=json_mode))


@message_app.default
def cmd_message(
    ref: Annotated[
        str,
        Target,
        ForwardInHandler(answers_here),
        Parameter(show_default=False, help=MESSAGE_ADDRESS_HELP),
    ] = "",
    message: Annotated[str, Stdin, Parameter(help=MESSAGE_TEXT_HELP)] = "",
    *,
    wake: Annotated[bool, Parameter(name="--wake", help=MESSAGE_WAKE_HELP)] = False,
    prompt_file: Annotated[
        str | None,
        Carried.PROMPT,
        Stdin,
        Parameter(
            name="--prompt-file",
            help="Read message text here, also with --machine. Use '-' to read stdin.",
            allow_leading_hyphen=True,
        ),
    ] = None,
    project_id: Annotated[
        str | None, Parameter(name="--project-id", help=MESSAGE_PROJECT_ID_HELP)
    ] = None,
    reply_to: Annotated[
        str | None, Parameter(name="--reply-to", help=MESSAGE_REPLY_TO_HELP)
    ] = None,
    via_program: Annotated[
        str | None, Parameter(name="--via-program", help=MESSAGE_VIA_PROGRAM_HELP)
    ] = None,
    via_ref: Annotated[str | None, Parameter(name="--via-ref", help=MESSAGE_VIA_REF_HELP)] = None,
    via_sender: Annotated[
        str | None, Parameter(name="--via-sender", help=MESSAGE_VIA_SENDER_HELP)
    ] = None,
) -> None:
    """Send a message to a session or a person, or file it in the machine's inbox."""

    run_message(
        ref,
        message,
        wake,
        FilingOptions(project_id, reply_to, via_program, via_ref, via_sender),
        prompt_file=prompt_file,
    )


__all__ = [
    "MESSAGE_ADDRESS_HELP",
    "MESSAGE_TEXT_HELP",
    "MESSAGE_WAKE_HELP",
    "cmd_message",
    "run_message",
]
