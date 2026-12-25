"""Calls a command here makes to another machine for what it needs from there."""

from __future__ import annotations

import json
import re
from collections.abc import Sequence
from typing import Literal

from meridian import __version__
from meridian.lib.machines.caller import build_machine_caller
from meridian.lib.machines.resolve import MachineError
from meridian.lib.machines.results import Answered, NotSent, Unanswered
from meridian.lib.state.saved_machines import SavedMachine
from meridian.lib.utils.json_shapes import json_object

UPDATE_THERE = "update it there (`uv tool install --upgrade meridian-cli`)"

# An error kind is a short word: what the other side sends is not trusted to be one.
_KIND_RE = re.compile(r"[a-z_]{1,32}")


def ask_machine(target: SavedMachine, argv: Sequence[str]) -> dict[str, object]:
    """The JSON object a read prints on another machine, for a command that needs a fact
    from there to go on here. Nothing is changed there. Raises ``MachineError`` with the
    kind the other side gave, when it gave one; its text is the other side's words, which
    the caller makes fit to print.

    A read that fails there for any reason but "not found", on a build older than this one,
    says to update it there before what it said, with its kind kept: that build may not know
    the read. A read added in a release must be one an older build refuses without acting."""

    from meridian.cli.startup.catalog import COMMAND_CATALOG
    from meridian.lib.machines.call import (
        READ_LIMIT_SECONDS,
        Buffered,
        MachineRequest,
        call_machine,
    )
    from meridian.lib.machines.caller import machine_label

    descriptor = COMMAND_CATALOG.classify(argv)
    if descriptor is None or descriptor.effect != "none":
        raise ValueError("ask_machine accepts only commands that change nothing")
    result = call_machine(
        target.ssh,
        MachineRequest(
            [*argv, "--format", "json"], build_machine_caller(bare=True), in_process_read=True
        ),
        Buffered.for_seconds(READ_LIMIT_SECONDS),
        expect_id=target.id,
        label=target.name,
    )
    failure = call_failure(result, target.name, effect="none", repeat=None)
    if failure is not None:
        raise MachineError(*failure)
    assert isinstance(result, Answered)
    command = f"`meridian {' '.join(argv)}` on {target.name}"
    if result.exit != 0:
        kind, text = _error(result)
        if kind != "not_found" and _release(result.version) < _release(__version__):
            raise MachineError(
                kind,
                (
                    f"{target.name} runs Meridian {result.version}, {machine_label()} {__version__}"
                    f": {UPDATE_THERE}. {command}"
                    f" said: {text[:300]}"
                ),
            )
        raise MachineError(kind, f"{command} failed: {text[:300]}")
    try:
        answer = json_object(json.loads(result.stdout))
    except ValueError:
        answer = None
    if answer is None:
        raise MachineError("failed", f"{command} printed no JSON object")
    return answer


def _release(version: str) -> tuple[int, ...]:
    """The release numbers at the front of *version*. One with none counts as newer than any,
    so a version that can't be read never blames the build there."""

    found = re.match(r"(\d+)\.(\d+)\.(\d+)", version)
    return tuple(map(int, found.groups())) if found else (1 << 31,)


def call_failure(
    result: NotSent | Unanswered | Answered,
    name: str,
    *,
    effect: Literal["none", "acts"],
    repeat: str | None,
    session_ref: str | None = None,
) -> tuple[str, str] | None:
    """Why a call gave no whole answer, as a kind and a text; ``None`` when the command ran
    there and all it printed came back. *effect* and *repeat* are the command's descriptor's:
    a lost answer from a command that acts may mean it ran."""

    def unanswered(why: str) -> tuple[str, str]:
        if effect == "none":
            return "unreachable", why
        ref = result.session_ref if isinstance(result, Unanswered) else None
        ref = ref or session_ref or "<id>"
        return (
            "maybe_delivered",
            f"{why.rstrip('.')}. It may have run on {name}. "
            f"{repeat or 'Check there before running it again.'} "
            f"What ran there may still be running until {name} notices. "
            f"`meridian spawn list --machine {name}` shows it; "
            f"`meridian --continue {name}/{ref}` resumes a session, "
            f"`meridian spawn cancel {name}/{ref}` stops one.",
        )

    match result:
        case NotSent(kind, text):
            return kind, text
        case Unanswered(text):
            if result.too_large and effect == "none":
                return "too_large", text
            return unanswered(text)
        case Answered():
            return None


def _error(answer: Answered) -> tuple[str, str]:
    """The other side's error as ``(kind, text)``: from the object ``fail``, or a command with
    ``meridian message``'s JSON shape, printed on its stdout, else from a legacy JSON object
    on its stderr; the ``kind`` it gave, else ``failed``. With neither the text is its
    stderr."""

    def kind_of(value: object) -> str:
        return value if isinstance(value, str) and _KIND_RE.fullmatch(value) else "failed"

    def parsed(line: str) -> dict[str, object]:
        try:
            return json_object(json.loads(line)) or {}
        except ValueError:
            return {}

    printed = parsed(answer.stdout.strip())
    error = json_object(printed.get("error")) or {}
    if printed.get("ok") is False and isinstance(error.get("text"), str):
        return kind_of(error.get("kind")), str(error["text"])
    for line in reversed(answer.stderr.strip().splitlines()):
        fields = parsed(line)
        if isinstance(fields.get("error"), str):
            return kind_of(fields.get("kind")), str(fields["error"])
    return "failed", answer.stderr.strip() or answer.stdout.strip() or f"exit status {answer.exit}"


__all__ = ["UPDATE_THERE", "ask_machine", "call_failure"]
