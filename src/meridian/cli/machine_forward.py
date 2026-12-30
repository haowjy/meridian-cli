"""Which machine a command runs on, and the call that runs it on another one.

``main`` calls ``forward_or_parse`` once, before anything is prepared here. It reads the resolved
command without running it, including ``--machine`` and the command's ``Target`` references
(``cli/params.py``). When they name another machine it sends the command there as typed,
or invokes a handler that needs to process the answer here. Otherwise it returns the parse
for local startup and dispatch.
"""

from __future__ import annotations

import functools
import json
import os
import stat
import sys
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field, replace
from pathlib import Path
from types import UnionType
from typing import (
    Annotated,
    Never,
    Union,
    cast,
    get_args,
    get_origin,
    get_type_hints,
)

from cyclopts import Parameter

from meridian.cli.bootstrap import extract_global_options
from meridian.cli.invocation import (
    Forwarding,
    get_global_options,
    invocation_scope,
)
from meridian.cli.mode import RenderMode
from meridian.cli.params import Carried, ForwardInHandler, Stdin, Target
from meridian.cli.startup.catalog import VERSION_DESCRIPTOR, CommandDescriptor
from meridian.cli.startup.errors import emit_startup_error
from meridian.cli.startup.policy import StartupErrorShape
from meridian.command_resolution import ResolvedInvocation
from meridian.env_registry import has_session_env
from meridian.lib.machines.ask import call_failure
from meridian.lib.machines.caller import MachineCaller
from meridian.lib.machines.resolve import MachineError, other_machine, resolve_machine
from meridian.lib.machines.results import Answered, Unanswered
from meridian.lib.state.saved_machines import SavedMachine

_NEAR_OPTIONS = frozenset({"--machine", "--format", "--json", "--no-json", "--mode"})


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
    carried: Mapping[str, Carried] = field(default_factory=lambda: dict[str, Carried]())
    project_named: bool = False
    parameter_options: Mapping[str, tuple[str, ...]] = field(
        default_factory=lambda: dict[str, tuple[str, ...]]()
    )
    handler_forwards: bool = False
    machine_is_here: bool = False
    """``--machine`` named this machine."""


def request_argv(raw_args: Sequence[str], output_format: str, render_mode: RenderMode) -> list[str]:
    """The command as the other machine runs it: *raw_args* as typed, not canonicalised (it
    canonicalises them itself), with ``--machine``, ``--mode`` and the output format options
    dropped and ``--format`` and ``--mode`` set to what was resolved here, so a caller gets the
    output it would get here: the other machine's env doesn't say whether an agent called.
    Which tokens are global options is ``extract_global_options``'s answer: one grammar."""

    _, parsed = extract_global_options(
        raw_args, normalize_output_format=lambda requested, _json: requested or ""
    )
    dropped = {
        index
        for name, start, end in parsed.taken
        if name in _NEAR_OPTIONS
        for index in range(start, end)
    }
    kept = [token for index, token in enumerate(raw_args) if index not in dropped]
    return ["--format", output_format, "--mode", render_mode, *kept]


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


def forward_or_parse(
    raw_args: Sequence[str],
    resolution: ResolvedInvocation,
    descriptor: CommandDescriptor | None,
) -> ParsedCommand | None:
    """Run the command on the machine it names and exit, or return its parse to run it here.

    *raw_args* is the argv as typed; *resolution* is the shared resolver's parse,
    including global options and passthrough. ``None`` is help, which stays here.
    Called inside the invocation scope, with nothing prepared yet.
    """

    if resolution.kind == "mars":
        parsed = ParsedCommand(descriptor, {}, (), reads_stdin=False)
    else:
        found = _parse(resolution, descriptor)
        if found is None:
            return None
        parsed = found
    try:
        named = (
            resolve_machine(resolution.machine_name)
            if resolution.machine_name is not None
            else None
        )
        target = other_machine(
            parsed.targets, option_machine=named if isinstance(named, SavedMachine) else None
        )
    except MachineError as exc:
        refuse(descriptor, exc.kind, exc.text)
    if target is None:
        return replace(parsed, machine_is_here=named is not None)
    if descriptor is not None and descriptor.authorizes_caller and has_session_env(os.environ):
        refuse(
            descriptor,
            "caller_scope",
            "A session cannot prove spawn ownership on another machine. "
            "Message the spawn's owner or cancel it from a terminal.",
        )
    if parsed.handler_forwards:
        command = resolution.command
        assert command is not None
        _, globals_ = extract_global_options(
            raw_args, normalize_output_format=lambda requested, _json: requested or ""
        )
        flags = tuple(
            token
            for name, start, end in globals_.taken
            if name not in _NEAR_OPTIONS
            for token in raw_args[start:end]
        )
        options = get_global_options().model_copy(update={"forwarding": Forwarding(target, flags)})
        with invocation_scope(options):
            command(**resolution.arguments)
        raise SystemExit(0)
    _forward(target, raw_args, parsed)


def _parse(
    resolution: ResolvedInvocation, descriptor: CommandDescriptor | None
) -> ParsedCommand | None:
    if resolution.kind == "help":
        return None
    if resolution.kind == "version":
        return ParsedCommand(VERSION_DESCRIPTOR, {}, (), reads_stdin=False)
    command = resolution.command
    assert command is not None
    arguments = resolution.arguments
    targets: list[str] = []
    reads_stdin = False
    handler_forwards = False
    carried: dict[str, Carried] = {}
    options: dict[str, tuple[str, ...]] = {}
    hints = get_type_hints(unwrapped_command(command), include_extras=True)
    for name, value in arguments.items():
        markers = parameter_markers(hints.get(name))
        for marker in markers:
            if isinstance(marker, Carried):
                carried[name] = marker
                metadata = get_args(hints[name])[1:]
                parameter = next(
                    (item for item in metadata if isinstance(item, Parameter)), Parameter()
                )
                options[name] = tuple(parameter.name or ("--" + name.replace("_", "-"),))
        if Target in markers:
            values = cast("tuple[object, ...]", value) if isinstance(value, tuple) else (value,)
            refs = [item for item in values if isinstance(item, str)]
            targets.extend(refs)
            handler_forwards |= any(
                marker.matches(ref)
                for marker in markers
                if isinstance(marker, ForwardInHandler)
                for ref in refs
            )
        if Stdin in markers and value == "-":
            reads_stdin = True
    return ParsedCommand(
        descriptor,
        arguments,
        tuple(targets),
        reads_stdin,
        carried,
        resolution.options.project_named or resolution.project_id is not None,
        options,
        handler_forwards,
    )


def unwrapped_command(command: Callable[..., object]) -> Callable[..., object]:
    while isinstance(command, functools.partial):
        command = command.func
    return command


def parameter_markers(hint: object) -> list[object]:
    """The markers on a parameter's type, wherever they sit: ``Annotated`` inside
    ``Optional`` hides them from a look at the outer type alone."""

    origin = get_origin(hint)
    if origin is Annotated:
        inner, *metadata = get_args(hint)
        return [
            *(
                item
                for item in metadata
                if item is Target or item is Stdin or isinstance(item, (Carried, ForwardInHandler))
            ),
            *parameter_markers(inner),
        ]
    if origin is Union or origin is UnionType:
        return [marker for arg in get_args(hint) for marker in parameter_markers(arg)]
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
    from meridian.lib.machines.call import (
        CallInterrupted,
        MachineRequest,
        Streamed,
        Terminal,
        call_machine,
    )

    descriptor = parsed.descriptor
    for assignment in cast("tuple[str, ...]", parsed.arguments.get("template_vars", ())):
        if assignment.partition("=")[2].startswith("@"):
            refuse(
                descriptor,
                "usage",
                "--prompt-var KEY=@file cannot cross machines: put the text in the prompt file",
            )
    carried = _gather_carried(parsed)
    stdin = None
    if parsed.reads_stdin:
        try:
            stdin = sys.stdin.read()
        except UnicodeDecodeError as exc:
            refuse(descriptor, "usage", f"stdin is not UTF-8 text: {exc}")
        except KeyboardInterrupt:
            raise SystemExit(130) from None
    try:
        caller = _caller_block(parsed)
    except MachineError as exc:
        refuse(descriptor, exc.kind, exc.text)
    except ValueError as exc:  # config (`max_depth`) or an unset `--work current`
        refuse(descriptor, "usage", str(exc))
    effect = descriptor.effect if descriptor is not None else "acts"
    options = get_global_options()
    terminal = (
        not parsed.reads_stdin
        and not has_session_env(os.environ)
        and all(stream.isatty() for stream in (sys.stdin, sys.stdout, sys.stderr))
    )
    try:
        result = call_machine(
            target.ssh,
            MachineRequest(
                request_argv(raw_args, options.output.format, options.render_mode),
                caller,
                carried,
            ),
            Terminal()
            if terminal
            else Streamed(
                pass_=not parsed.reads_stdin and descriptor is not None and descriptor.converses,
                text=stdin,
            ),
            expect_id=target.id,
            label=target.name,
        )
    except CallInterrupted as exc:
        if exc.written and effect == "acts":
            sys.stderr.write(
                f"Interrupted: `meridian {' '.join(raw_args)}` "
                f"may have acted on {target.name} already.\n"
            )
        raise SystemExit(130) from None
    except KeyboardInterrupt:
        raise SystemExit(130) from None
    except BrokenPipeError:
        # A pipeline's reader has enough. Ending our SSH hangs the remote command up.
        raise SystemExit(0) from None
    from meridian.lib.core.refs import parse_ref

    session_ref = next(
        (
            ref.value
            for value in parsed.targets
            if (ref := parse_ref(value)).kind in {"spawn", "chat", "machine"}
        ),
        None,
    )
    failure = call_failure(
        result,
        target.name,
        effect=effect,
        repeat=descriptor.repeat if descriptor is not None else None,
        session_ref=session_ref,
    )
    if failure is not None:
        if terminal and isinstance(result, Unanswered):
            sys.stderr.write("\n")
        if isinstance(result, Unanswered) and get_global_options().output.format == "json":
            # A stream can end mid-object: keep the near-side error on its own line.
            sys.stdout.write("\n")
        fail(target.name, *failure)
    assert isinstance(result, Answered)
    if result.exit not in (0, 130) and get_global_options().output.format != "json":
        _failure_footer(target.name, raw_args, result.home, parsed)
    raise SystemExit(result.exit)


def _failure_footer(
    machine: str, argv: Sequence[str], home: str | None, parsed: ParsedCommand
) -> None:
    from meridian.lib.machines.resolve import this_machine
    from meridian.lib.platform import get_home_path

    sys.stderr.write(f"This ran on {machine}: names and ordinary paths were looked up there.\n")
    for parameter, marker in parsed.carried.items():
        if not parsed.arguments.get(parameter):
            continue
        label = parsed.parameter_options[parameter][0]
        if parsed.arguments[parameter] == "-":
            sys.stderr.write(
                f"{label}: stdin was read on {this_machine().name} and its text sent.\n"
            )
        elif marker.reference:
            sys.stderr.write(
                f"{label}: relative paths were looked up on {machine} from its checkout root; "
                f"absolute paths prefer its file there, else a labelled copy from "
                f"{this_machine().name}.\n"
            )
        else:
            sys.stderr.write(
                f"{label}: file paths were looked up on {this_machine().name}, not on {machine}; "
                "only text from files that could be read was sent.\n"
            )
    here_home = str(get_home_path())
    if home is not None and any(
        value.startswith(here_home + "/") or value == here_home
        for arg in argv
        for value in [arg.split("=", 1)[-1] if arg.startswith("--") else arg]
    ):
        sys.stderr.write(
            f"`{here_home}` is the home directory on {this_machine().name}; on {machine} it is "
            f"`{home}`. `--project <id>` names a project on any machine.\n"
        )


def _caller_block(parsed: ParsedCommand) -> MachineCaller:
    """Who is calling: the session this command runs in, or a terminal of this machine."""

    from meridian.lib.machines.caller import build_machine_caller

    return build_machine_caller(
        joins_work=parsed.descriptor is not None and parsed.descriptor.joins_work,
        explicit_work=cast("str | None", parsed.arguments.get("work")),
    )


def _gather_carried(parsed: ParsedCommand) -> dict[str, dict[str, dict[str, str]]]:
    from meridian.lib.config.project_root import resolve_project_root_resolution
    from meridian.lib.launch.reference import MAX_FILE_SIZE_BYTES, reference_context_roots
    from meridian.lib.machines.resolve import this_machine
    from meridian.lib.streaming.control_socket import MAX_REQUEST_BYTES

    result: dict[str, dict[str, dict[str, str]]] = {}
    machine = this_machine().name
    roots: dict[str, Path] = {}
    if any(marker.reference for marker in parsed.carried.values()):
        project = resolve_project_root_resolution().project_root
        roots = reference_context_roots(project, include_work=True)
    for parameter, marker in parsed.carried.items():
        raw = parsed.arguments[parameter]
        values = cast("tuple[object, ...]", raw) if isinstance(raw, tuple) else (raw,)
        entries: dict[str, dict[str, str]] = {}
        for value in values:
            if not isinstance(value, str) or value == "-":
                continue
            path = Path(value)
            reference = marker.reference
            aliases = parsed.parameter_options[parameter]
            label = aliases[0]
            if reference and not path.is_absolute():
                continue
            why = None
            text = None
            if not path.is_absolute() and parsed.project_named:
                why = "a relative path beside -C/--project is ambiguous; use an absolute path"
            else:
                try:
                    info = path.stat()
                    if stat.S_ISDIR(info.st_mode):
                        why = "a folder"
                    elif not stat.S_ISREG(info.st_mode):
                        why = "not a regular file"
                    elif reference and info.st_size > MAX_FILE_SIZE_BYTES:
                        why = "over the 100 KiB reference limit"
                    else:
                        with path.open(encoding="utf-8", newline="") as source:
                            text = source.read(MAX_REQUEST_BYTES + 1)
                        if reference and "\0" in text:
                            why, text = "a binary file", None
                except UnicodeError:
                    why = "not UTF-8 text"
                except OSError as exc:
                    why = str(exc)
            entry = (
                {"text": text}
                if text is not None
                else {"none": f"{label} file not read on {machine}: {value} ({why})"}
            )
            if reference:
                resolved = path.resolve()
                for name, root in sorted(
                    roots.items(), key=lambda item: len(item[1].parts), reverse=True
                ):
                    if resolved.is_relative_to(root):
                        entry.update(context=name, path=resolved.relative_to(root).as_posix())
                        break
            entries[value] = entry
        result[parameter] = entries
    return result


__all__ = [
    "ParsedCommand",
    "fail",
    "forward_or_parse",
    "refuse",
    "request_argv",
]
