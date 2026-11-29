"""Which machine a command runs on, and the call that runs it on another one.

``main`` calls ``forward_or_parse`` once, before anything is prepared here. It parses the
command without running it and reads ``--machine`` and the command's ``Target`` references
(``cli/params.py``). When they name another machine it sends the command there as typed,
prints what that machine printed and exits with its status; otherwise it returns the parse
and the command runs here.
"""

from __future__ import annotations

import functools
import json
import re
import shlex
import sys
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from types import UnionType
from typing import (
    Annotated,
    Literal,
    Never,
    Union,
    cast,
    get_args,
    get_origin,
    get_type_hints,
)

from meridian.cli.bootstrap import extract_global_options
from meridian.cli.invocation import get_global_options
from meridian.cli.params import Stdin, Target
from meridian.cli.startup.catalog import VERSION_DESCRIPTOR, CommandDescriptor
from meridian.cli.startup.errors import emit_startup_error, prints_startup_error
from meridian.cli.startup.policy import StartupErrorShape
from meridian.lib.core.refs import parse_ref
from meridian.lib.machines.resolve import MachineError, resolve_machine, this_machine
from meridian.lib.machines.results import Answered, NotSent, Unanswered
from meridian.lib.state.saved_machines import SavedMachine
from meridian.lib.utils.json_shapes import json_object

# An error kind is a short word: what the other side sends is not trusted to be one.
_KIND_RE = re.compile(r"[a-z_]{1,32}")


@dataclass(frozen=True)
class ParsedCommand:
    """A command parsed and not run: what ``main`` goes on with when it runs here."""

    descriptor: CommandDescriptor | None
    arguments: Mapping[str, object]
    """The parameters given, by the handler's parameter names."""
    targets: tuple[str, ...]
    """The values of its ``Target`` parameters, as typed."""
    reads_stdin: bool
    """A ``Stdin`` parameter is ``-``."""


def base_caller() -> dict[str, object]:
    """The part of a request's ``caller`` every call carries."""

    here = this_machine()
    return {"machine": here.name, "machine_id": here.id}


def request_argv(raw_args: Sequence[str], output_format: str) -> list[str]:
    """The command as the other machine runs it: *raw_args* as typed, not canonicalised (it
    canonicalises them itself), with ``--machine`` and the output format options dropped and
    ``--format`` set to what was resolved here, so a caller gets the output it would get here.
    Which tokens are global options is ``extract_global_options``'s answer: one grammar."""

    _, parsed = extract_global_options(
        raw_args, normalize_output_format=lambda requested, _json: requested or ""
    )
    dropped = {
        index
        for name, start, end in parsed.taken
        if name in {"--machine", "--format", "--json", "--no-json"}
        for index in range(start, end)
    }
    kept = [token for index, token in enumerate(raw_args) if index not in dropped]
    return ["--format", output_format, *kept]


def fail(machine: str | None, kind: str, text: str) -> Never:
    """Print an error as a call-through command does and exit 1."""

    if get_global_options().output.format == "json":
        payload: dict[str, object] = {"ok": False}
        if machine is not None:
            payload["machine"] = machine
        payload["error"] = {"kind": kind, "text": text}
        print(json.dumps(payload, separators=(",", ":"), sort_keys=True))
    else:
        print(f"error: {text}", file=sys.stderr)
    raise SystemExit(1)


def other_machine(
    refs: Sequence[str], *, option_machine: SavedMachine | None
) -> SavedMachine | None:
    """The one other machine *refs* and ``--machine`` name, or ``None`` when it is this one.

    The one place that turns a reference into another machine: for the command as a whole,
    for ``message``'s address and for ``inbox offer``'s session. Raises ``MachineError`` for
    an unknown machine, two machines in one command, and a machine beside a bare ID.
    """

    remote = {option_machine.id: option_machine} if option_machine is not None else {}
    bare = False
    own_named = False
    for raw in refs:
        try:
            parsed = parse_ref(raw)
        except ValueError as exc:
            raise MachineError("usage", str(exc)) from exc
        if parsed.machine is None:
            bare = True
            continue
        resolved = resolve_machine(parsed.machine)
        if isinstance(resolved, SavedMachine):
            remote[resolved.id] = resolved
        else:
            own_named = True
    if not remote:
        return None
    if len(remote) > 1 or own_named or (bare and option_machine is None):
        raise MachineError(
            "usage",
            "two machines in one command: name one machine, in `--machine` or in the references",
        )
    return next(iter(remote.values()))


def forward_or_parse(
    raw_args: Sequence[str],
    cleaned_args: Sequence[str],
    descriptor: CommandDescriptor | None,
    machine_name: str | None,
) -> ParsedCommand | None:
    """Run the command on the machine it names and exit, or return its parse to run it here.

    *raw_args* is the argv as typed, *cleaned_args* without global options and ``--``'s
    passthrough, *machine_name* what ``--machine`` said. ``None`` is help, which stays
    here. Called inside the invocation scope, with the commands registered and
    nothing prepared yet. A parse error exits here, in the command's own error shape.
    """

    if cleaned_args and cleaned_args[0] == "mars":
        parsed = ParsedCommand(descriptor, {}, (), reads_stdin=False)
    else:
        found = _parse(cleaned_args, descriptor)
        if found is None:
            return None
        parsed = found
    try:
        named = resolve_machine(machine_name) if machine_name is not None else None
        target = other_machine(
            parsed.targets, option_machine=named if isinstance(named, SavedMachine) else None
        )
    except MachineError as exc:
        refuse(descriptor, exc.kind, exc.text)
    if target is None:
        return parsed
    _forward(target, raw_args, parsed)


def _parse(
    cleaned_args: Sequence[str], descriptor: CommandDescriptor | None
) -> ParsedCommand | None:
    from cyclopts import App
    from cyclopts.exceptions import CycloptsError

    from meridian.cli.app_tree import app
    from meridian.cli.cyclopts_internals import parse_command

    shape = descriptor.startup_error if descriptor is not None else StartupErrorShape.LEGACY
    json_mode = get_global_options().output.format == "json"
    if prints_startup_error(shape, json_mode=json_mode):
        try:
            command, arguments = parse_command(
                app, cleaned_args, print_error=False, exit_on_error=False
            )
        except CycloptsError as exc:
            emit_startup_error(shape, str(exc).strip() or type(exc).__name__, json_mode=json_mode)
            raise SystemExit(1) from None
    else:
        # Cyclopts prints its own error and exits.
        command, arguments = parse_command(app, cleaned_args, print_error=True, exit_on_error=True)
    if isinstance(getattr(command, "__self__", None), App):
        # `App.version_print` runs where `--machine` says; `App.help_print` stays here.
        if command.__name__ != "version_print":
            return None
        return ParsedCommand(VERSION_DESCRIPTOR, {}, (), reads_stdin=False)
    targets: list[str] = []
    reads_stdin = False
    hints = get_type_hints(_unwrapped(command), include_extras=True)
    for name, value in arguments.items():
        markers = _markers(hints.get(name))
        if Target in markers:
            values = cast("tuple[object, ...]", value) if isinstance(value, tuple) else (value,)
            targets += [item for item in values if isinstance(item, str)]
        if Stdin in markers and value == "-":
            reads_stdin = True
    return ParsedCommand(descriptor, arguments, tuple(targets), reads_stdin)


def _unwrapped(command: Callable[..., object]) -> Callable[..., object]:
    while isinstance(command, functools.partial):
        command = command.func
    return command


def _markers(hint: object) -> list[object]:
    """The markers on a parameter's type, wherever they sit: ``Annotated`` inside
    ``Optional`` hides them from a look at the outer type alone."""

    origin = get_origin(hint)
    if origin is Annotated:
        inner, *metadata = get_args(hint)
        return [*(item for item in metadata if item is Target or item is Stdin), *_markers(inner)]
    if origin is Union or origin is UnionType:
        return [marker for arg in get_args(hint) for marker in _markers(arg)]
    return []


def refuse(descriptor: CommandDescriptor | None, kind: str, text: str) -> Never:
    """Refuse before anything is sent or prepared, in the command's own error shape."""

    shape = descriptor.startup_error if descriptor is not None else StartupErrorShape.LEGACY
    json_mode = get_global_options().output.format == "json"
    if emit_startup_error(shape, text, json_mode=json_mode, kind=kind):
        raise SystemExit(1)
    fail(None, kind, text)


def _forward(target: SavedMachine, raw_args: Sequence[str], parsed: ParsedCommand) -> Never:
    # Imported here: every command passes through `forward_or_parse`, few make a call.
    from meridian.lib.machines.call import CALL_LIMIT_SECONDS, call_machine

    descriptor = parsed.descriptor
    if descriptor is not None and descriptor.live is not None and descriptor.live(parsed.arguments):
        text = descriptor.live_text.format(machine=target.name, ssh=shlex.quote(target.ssh))
        refuse(descriptor, "refused", text)
    stdin = None
    if parsed.reads_stdin:
        try:
            stdin = sys.stdin.read()
        except UnicodeDecodeError as exc:
            refuse(descriptor, "usage", f"stdin is not UTF-8 text: {exc}")
        except KeyboardInterrupt:
            raise SystemExit(130) from None
    try:
        caller = _caller_block()
    except MachineError as exc:
        refuse(descriptor, exc.kind, exc.text)
    except ValueError as exc:  # this side's config, read for the caller's `max_depth`
        refuse(descriptor, "usage", str(exc))
    effect = descriptor.effect if descriptor is not None else "acts"
    try:
        result = call_machine(
            target.ssh,
            request_argv(raw_args, get_global_options().output.format),
            stdin,
            CALL_LIMIT_SECONDS,
            target.id,
            caller=caller,
            label=target.name,
        )
    except KeyboardInterrupt:
        # As a local command ends on Ctrl-C (Cyclopts exits 130). `call_machine` has stopped
        # its `ssh`, and `machine run` there ends the command when its stdin closes; what that
        # command started on its own, such as a background spawn, can outlive it.
        if effect == "acts":
            what = " ".join(["meridian", *(descriptor.command_path if descriptor else ())])
            repeat = descriptor.repeat if descriptor is not None else None
            sys.stderr.write(
                f"Interrupted: `{what}` may have acted on {target.name} already. "
                f"{repeat or 'Check there before running it again.'}\n"
            )
        raise SystemExit(130) from None
    failure = _failure(
        result,
        target.name,
        CALL_LIMIT_SECONDS,
        effect=effect,
        repeat=descriptor.repeat if descriptor is not None else None,
    )
    if failure is not None:
        fail(target.name, *failure)
    assert isinstance(result, Answered)
    # The two streams arrive apart, so their interleaving is lost. A command's stderr is
    # mostly what it says before its result (warnings, "waiting for"), so it goes first.
    sys.stderr.write(result.stderr)
    sys.stderr.flush()
    sys.stdout.write(result.stdout)
    raise SystemExit(result.exit)


def _caller_block() -> dict[str, object]:
    """Who is calling: the session this command runs in, or a terminal of this machine."""

    from meridian.cli.message import machine_caller_block

    return machine_caller_block()


def ask_machine(target: SavedMachine, argv: Sequence[str]) -> dict[str, object]:
    """The JSON object a read prints on another machine, for a command that needs a fact
    from there to go on here. Nothing is changed there. Raises ``MachineError`` with the
    kind the other side gave, when it gave one; its text is the other side's words, which
    the caller makes fit to print."""

    from meridian.lib.machines.call import READ_LIMIT_SECONDS, call_machine

    result = call_machine(
        target.ssh,
        [*argv, "--format", "json"],
        None,
        READ_LIMIT_SECONDS,
        target.id,
        caller=base_caller(),
        label=target.name,
    )
    failure = _failure(result, target.name, READ_LIMIT_SECONDS, effect="none", repeat=None)
    if failure is not None:
        raise MachineError(*failure)
    assert isinstance(result, Answered)
    command = f"`meridian {' '.join(argv)}` on {target.name}"
    if result.exit != 0:
        kind, text = _error(result)
        raise MachineError(kind, f"{command} failed: {text[:300]}")
    try:
        answer = json_object(json.loads(result.stdout))
    except ValueError:
        answer = None
    if answer is None:
        raise MachineError("failed", f"{command} printed no JSON object")
    return answer


def _failure(
    result: NotSent | Unanswered | Answered,
    name: str,
    limit: int,
    *,
    effect: Literal["none", "acts"],
    repeat: str | None,
) -> tuple[str, str] | None:
    """Why a call gave no whole answer, as a kind and a text; ``None`` when the command ran
    there and all it printed came back. *effect* and *repeat* are the command's descriptor's:
    a lost answer from a command that acts may mean it ran."""

    def unanswered(why: str) -> tuple[str, str]:
        if effect == "none":
            return "unreachable", why
        return (
            "maybe_delivered",
            f"{why}. It may have run on {name}. {repeat or 'Check there before running it again.'}",
        )

    match result:
        case NotSent(kind, text):
            return kind, text
        case Unanswered(text):
            return unanswered(f"{name} did not answer: {text}")
        case Answered():
            if result.truncated and effect == "none":
                return (
                    "too_large",
                    "the answer is over the size limit: narrow the read (`--tail`, `--limit`)",
                )
            if result.truncated:
                return unanswered(f"the answer from {name} is over the size limit")
            if result.timed_out:
                return unanswered(f"timed out after {limit} s on {name}")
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


__all__ = [
    "ParsedCommand",
    "ask_machine",
    "base_caller",
    "fail",
    "forward_or_parse",
    "other_machine",
    "refuse",
    "request_argv",
]
