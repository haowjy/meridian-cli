"""V3 handshake over fds, then buffered or streamed attachment to SSH's bytes."""

from __future__ import annotations

import errno
import json
import logging
import os
import re
import select
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Generator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, field, replace
from types import FrameType
from typing import Final, Literal, Never, Protocol, cast

from meridian.lib.core.refs import is_machine_id, is_machine_name
from meridian.lib.machines.caller import (
    CALLER_FIELDS,
    MachineCaller,
    caller_path,
    is_machine_call,
    machine_call_caller,
    parse_machine_caller,
)
from meridian.lib.machines.discover import Discovery, discover, read_cached_path, write_cache
from meridian.lib.machines.home_write import best_effort
from meridian.lib.machines.results import Answered, CallResult, NotSent, Unanswered
from meridian.lib.machines.ssh import RawSshProcess, SshExit, SshUnavailable, not_connected
from meridian.lib.machines.terminal import TerminalSshProcess
from meridian.lib.state.saved_machines import (
    NameTaken,
    SavedMachine,
    SavedMachinesError,
    read_saved_machines,
    set_machine_name,
    update_saved_machines,
)
from meridian.lib.streaming.control_socket import MAX_REQUEST_BYTES
from meridian.lib.utils.json_shapes import json_list, json_object

logger = logging.getLogger(__name__)
CONNECT_SECONDS: Final = 15.0
MESSAGE_LIMIT_SECONDS: Final = 70
READ_LIMIT_SECONDS: Final = 30
HANGUP_GRACE_SECONDS: Final = 15.0
"""Claude's 10 s connection shutdown, plus 5 s for recording the cancelled outcome."""
READY_MARKER: Final = b"meridian-ready "
ANSWER_MARKER: Final = b"meridian-answer "
TERM_VALUE_RE: Final = re.compile(r"[A-Za-z0-9._+-]{1,64}")
REQUEST_VERSION: Final = 3
ACCEPTED_REQUEST_VERSIONS: Final = (2, 3)
BUFFER_CAP: Final = 8 * 1024 * 1024
STDERR_CAP: Final = 16 * 1024


class RequestRefusal(ValueError):
    def __init__(self, text: str, kind: str = "refused") -> None:
        super().__init__(text)
        self.kind = kind


@dataclass(frozen=True)
class MachineStdin:
    source: Literal["none", "text", "pass", "terminal"] = "none"
    text: str | None = None

    def to_wire(self) -> dict[str, object]:
        return {"source": self.source, **({"text": self.text} if self.source == "text" else {})}


@dataclass(frozen=True)
class MachineRequest:
    argv: list[str]
    caller: MachineCaller
    carried: dict[str, dict[str, dict[str, str]]] = field(
        default_factory=lambda: dict[str, dict[str, dict[str, str]]]()
    )
    in_process_read: bool = field(default=False, kw_only=True)
    """Local permission set only by ask_machine after checking the read descriptor."""


@dataclass(frozen=True)
class WireRequest:
    argv: list[str]
    caller: MachineCaller
    carried: dict[str, dict[str, dict[str, str]]] = field(
        default_factory=lambda: dict[str, dict[str, dict[str, str]]]()
    )
    stdin: MachineStdin = field(default_factory=MachineStdin)
    term: dict[str, str] | None = None

    @classmethod
    def decode(cls, raw: object) -> WireRequest:
        request = json_object(raw)
        if request is None:
            raise RequestRefusal("the request is not an object")
        if (
            type(request.get("v")) is not int
            or request.get("v") != 3
            or request.keys()
            - {
                "v",
                "argv",
                "caller",
                "stdin",
                "carried",
                "term",
            }
        ):
            raise RequestRefusal(
                "the request is not one this build reads: update Meridian there", "version"
            )
        argv = json_list(request.get("argv"))
        if not argv or not all(isinstance(arg, str) and "\0" not in arg for arg in argv):
            raise RequestRefusal("the request's `argv` is not a nonempty list of arguments")
        try:
            for arg in argv:
                assert isinstance(arg, str)
                arg.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise RequestRefusal("the request's argv is not UTF-8 text") from exc
        raw_caller = json_object(request.get("caller"))
        if raw_caller is not None and raw_caller.keys() - CALLER_FIELDS:
            raise RequestRefusal(
                "the caller has fields this build doesn't read: update Meridian there", "version"
            )
        if raw_caller is not None and "v" in raw_caller:
            raise RequestRefusal("the caller can't set the request version", "version")
        caller = parse_machine_caller({**raw_caller, "v": 3}) if raw_caller is not None else None
        if caller is None:
            raise RequestRefusal("the request names no usable caller")
        stdin = json_object(request.get("stdin"))
        if stdin is None:
            raise RequestRefusal("the request's `stdin` is not an object")
        source = stdin.get("source")
        if source not in ("none", "text", "pass", "terminal"):
            raise RequestRefusal("the request names no usable stdin source")
        if stdin.keys() != ({"source", "text"} if source == "text" else {"source"}):
            raise RequestRefusal("the stdin source has fields this build doesn't read", "version")
        if source == "text" and not isinstance(stdin.get("text"), str):
            raise RequestRefusal("the request's stdin text is not text")
        if source == "text":
            text = stdin["text"]
            assert isinstance(text, str)
            try:
                text.encode("utf-8")
            except UnicodeEncodeError as exc:
                raise RequestRefusal("the request's stdin is not UTF-8 text") from exc
        from meridian.lib.machines.caller import parse_carried

        try:
            carried = parse_carried(request.get("carried"))
        except (ValueError, UnicodeError) as exc:
            raise RequestRefusal(str(exc)) from exc
        term = json_object(request.get("term"))
        if source == "terminal":
            if term is None or "TERM" not in term or term.keys() - {"TERM", "COLORTERM"}:
                raise RequestRefusal("terminal stdin needs TERM and optional COLORTERM")
            if not all(
                isinstance(value, str) and TERM_VALUE_RE.fullmatch(value) for value in term.values()
            ):
                raise RequestRefusal("terminal values must match [A-Za-z0-9._+-]{1,64}")
        elif "term" in request:
            raise RequestRefusal("only terminal stdin can carry terminal values")
        return WireRequest(
            cast("list[str]", argv),
            caller,
            carried,
            MachineStdin(
                source,
                cast("str | None", stdin.get("text")),
            ),
            cast("dict[str, str] | None", term),
        )

    def encode(self) -> bytes:
        fields: dict[str, object] = {
            "v": REQUEST_VERSION,
            "argv": self.argv,
            "caller": self.caller.to_wire(),
            "stdin": self.stdin.to_wire(),
            "carried": self.carried,
        }
        if self.term is not None:
            fields["term"] = self.term
        data = json.dumps(fields, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
        if len(data) > MAX_REQUEST_BYTES:
            raise ValueError(
                f"the request is over the {MAX_REQUEST_BYTES // (1024 * 1024)} MiB limit"
            )
        return len(data).to_bytes(8, "big") + data


@dataclass
class CallFds:
    """Owns read-ahead through the answer; attachment must consume it before reading again."""

    read_fd: int
    write_fd: int
    stderr_fd: int
    pending: bytearray = field(default_factory=bytearray)
    stderr: bytearray = field(default_factory=bytearray)
    eof: bool = False
    err_eof: bool = False
    written: int = 0
    stderr_cap: int | None = STDERR_CAP
    terminal: bool = False
    before_ready: bytearray = field(default_factory=bytearray)
    held_keys: bytearray = field(default_factory=bytearray)
    interrupt: bytes = b"\x03"

    def hold_keys(self) -> None:
        if not self.terminal:
            return
        fd = sys.stdin.fileno()
        if select.select([fd], [], [], 0)[0]:
            self.held_keys.extend(os.read(fd, 65536))
        if self.interrupt in self.held_keys:
            raise KeyboardInterrupt

    def pump(self, deadline: float, data: memoryview | None = None) -> int:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("the machine call reached its deadline")
        self.hold_keys()
        readers = ([] if self.eof else [self.read_fd]) + ([] if self.err_eof else [self.stderr_fd])
        readable, writable, _ = select.select(
            readers + ([sys.stdin.fileno()] if self.terminal else []),
            [self.write_fd] if data else [],
            [],
            remaining,
        )
        if not readable and not writable:
            raise TimeoutError("the machine call reached its deadline")
        self.hold_keys()
        for fd in readable:
            if self.terminal and fd == sys.stdin.fileno():
                continue
            chunk = _read(fd, terminal=self.terminal and fd == self.read_fd)
            if fd == self.read_fd:
                self.pending.extend(chunk)
                self.eof = not chunk
            else:
                cap = self.stderr_cap if self.written else STDERR_CAP
                if not self.written:
                    self.stderr.extend(chunk)
                    del self.stderr[:-STDERR_CAP]
                else:
                    self.stderr.extend(
                        chunk if cap is None else chunk[: max(0, cap - len(self.stderr))]
                    )
                self.err_eof = not chunk
        if writable and data:
            try:
                count = os.write(self.write_fd, data[:65536])
            except BrokenPipeError:
                return -1
            self.written += count
            return count
        return 0

    def line(self, deadline: float) -> bytes | None:
        while b"\n" not in self.pending:
            if self.eof:
                return None
            if len(self.pending) > 65536:
                raise ValueError("the handshake line is over the size limit")
            self.pump(deadline)
        end = self.pending.index(b"\n") + 1
        self.hold_keys()
        line = bytes(self.pending[:end])
        del self.pending[:end]
        return line.rstrip(b"\r\n")


@dataclass(frozen=True)
class AcceptedConnection:
    fds: CallFds
    machine: str
    id: str
    version: str
    home: str | None
    warnings: tuple[str, ...]


def _ready(line: bytes) -> dict[str, object] | None:
    if not line.startswith(READY_MARKER):
        return None
    try:
        return json_object(json.loads(line[len(READY_MARKER) :].decode("utf-8")))
    except ValueError:
        return None


def _check_ready(ready: Mapping[str, object]) -> tuple[str, str, str, list[int]] | str:
    name, ident, version, versions = (ready.get(key) for key in ("machine", "id", "version", "v"))
    if not isinstance(name, str) or not is_machine_name(name):
        return "its `machine` is not a machine name"
    if not isinstance(ident, str) or not is_machine_id(ident):
        return "its `id` is not 12 hex characters"
    listed = json_list(versions)
    if listed is None or not all(
        isinstance(item, int) and not isinstance(item, bool) for item in listed
    ):
        return "its `v` is not a list of integers"
    return (
        name,
        ident,
        version if isinstance(version, str) else "",
        [item for item in listed if isinstance(item, int)],
    )


class _NoReady(Exception):
    pass


def handshake(
    fds: CallFds,
    request: bytes,
    deadline: float | None,
    *,
    label: str,
    expect_id: str | None = None,
) -> AcceptedConnection | NotSent | Unanswered:
    """Only the ready/request/answer exchange. No subprocess or attachment policy here."""

    try:
        connect_deadline = min(deadline or float("inf"), time.monotonic() + CONNECT_SECONDS)
        while True:
            line = fds.line(connect_deadline)
            if line is None:
                raise _NoReady
            if line.startswith(READY_MARKER):
                ready = _ready(line)
                if ready is None:
                    return NotSent("failed", f"{label} sent a bad ready line")
                break
            fds.before_ready.extend(line + b"\n")
            del fds.before_ready[:-STDERR_CAP]
        deadline = min(deadline or float("inf"), time.monotonic() + CONNECT_SECONDS)
        checked = _check_ready(ready)
        if isinstance(checked, str):
            return NotSent("failed", f"{label} sent a ready line that can't be used: {checked}")
        name, ident, version, versions = checked
        if REQUEST_VERSION not in versions:
            return NotSent(
                "version", f"this needs Meridian 0.30 or newer on {label}: update it there"
            )
        if expect_id is not None and ident != expect_id:
            return NotSent(
                "refused",
                f"{label} now leads to another machine (`{name}`), not the saved machine; "
                "check its identity before adding it again",
            )
        os.set_blocking(fds.write_fd, False)
        data = memoryview(request)
        while data:
            count = fds.pump(deadline, data)
            if count < 0:
                break  # A refusal can close stdin before we've finished writing. Read it.
            data = data[count:]
            if b"\n" in fds.pending:
                break
        line = fds.line(deadline)
        if line is None:
            raise ValueError("the connection ended without an answer")
        if not line.startswith(ANSWER_MARKER):
            raise ValueError("the machine sent no usable answer line")
        answer = json_object(json.loads(line[len(ANSWER_MARKER) :].decode("utf-8")))
        if answer is None:
            raise ValueError("the machine sent no usable answer object")
        if answer.get("ok") is False:
            kind, text = answer.get("kind"), answer.get("text")
            if isinstance(text, str):
                return NotSent(
                    str(kind) if kind in ("refused", "version", "too_large") else "refused", text
                )
        warnings = json_list(answer.get("warnings"))
        if (
            answer.get("ok") is not True
            or warnings is None
            or not all(isinstance(w, str) for w in warnings)
        ):
            raise ValueError("the machine sent no usable acceptance")
        home = ready.get("home")
        return AcceptedConnection(
            fds,
            name,
            ident,
            version,
            caller_path(home if isinstance(home, str) else None),
            tuple(str(w) for w in warnings),
        )
    except (OSError, ValueError, TimeoutError) as exc:
        return Unanswered(str(exc)) if fds.written else NotSent("unreachable", str(exc))


def _visible(text: str) -> str:
    return "".join(char if char.isprintable() else f"\\x{ord(char):02x}" for char in text)


def _correct_name(saved: SavedMachine, new_name: str, own_name: str) -> None:
    """The saved machine says it has a new name: record it. Never fails the call."""

    def record() -> None:
        outcome = update_saved_machines(
            lambda entries, raw: set_machine_name(entries, raw, saved.id, new_name, own_name)
        )
        if isinstance(outcome, NameTaken):
            logger.warning(
                "%s now calls itself `%s`, which is %s; keeping the saved name",
                saved.name,
                new_name,
                outcome.holder,
            )

    best_effort(f"record that {saved.name} is now called {new_name}", record)


@contextmanager
def _stop_signals() -> Generator[None]:
    if threading.current_thread() is not threading.main_thread():
        yield
        return

    def stop(number: int, _frame: FrameType | None) -> Never:
        raise SystemExit(128 + number)

    previous = {number: signal.signal(number, stop) for number in (signal.SIGTERM, signal.SIGHUP)}
    try:
        yield
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)


class CallProcess(Protocol):
    def poll(self) -> int | None: ...
    def close_stdin(self) -> None: ...
    def wait(self, timeout: float | None = None) -> int: ...
    def reap(self) -> None: ...


class Attachment(Protocol):
    @property
    def deadline(self) -> float | None: ...
    def bind(self, request: MachineRequest) -> WireRequest: ...
    def start(self, target: str, path: str) -> tuple[CallProcess, CallFds]: ...
    def attach(
        self, accepted: AcceptedConnection, process: CallProcess, request: WireRequest
    ) -> CallResult: ...


class CallInterrupted(KeyboardInterrupt):
    def __init__(self, written: bool) -> None:
        self.written = written


def call_machine(
    target: str,
    request: MachineRequest,
    attachment: Attachment,
    *,
    expect_id: str | None = None,
    binary: str | None = None,
    label: str | None = None,
) -> CallResult:
    """Discover and handshake; the caller owns the request and attachment policy."""

    label = label or target
    incoming = machine_call_caller()
    if is_machine_call() and (
        not request.in_process_read or incoming is None or incoming.inside_call
    ):
        return NotSent("refused", "a call from another machine can't reach a third machine")
    try:
        bound = attachment.bind(request)
        data = bound.encode()
    except RequestRefusal as exc:
        return NotSent(exc.kind, str(exc))
    except UnicodeEncodeError as exc:
        return NotSent("usage", f"the text can't be sent as UTF-8: {exc.reason}")
    except ValueError as exc:
        return NotSent("too_large", str(exc))
    path = binary or (read_cached_path(expect_id) if expect_id else None)
    discovered = False
    held_keys = bytearray()
    with _stop_signals():
        while True:
            if path is None:
                found = discover(target, label)
                if isinstance(found, NotSent):
                    return found
                if found.path is None:
                    return NotSent("version", missing_text(label, found))
                path, discovered = found.path, True
            try:
                process, fds = attachment.start(target, path)
                fds.held_keys = held_keys
            except SshUnavailable as exc:
                return NotSent("failed", str(exc))
            try:
                try:
                    accepted = handshake(
                        fds,
                        data,
                        attachment.deadline,
                        label=label,
                        expect_id=expect_id,
                    )
                except _NoReady:
                    try:
                        status = process.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        return NotSent("unreachable", f"{label} closed stdout without a ready line")
                    diagnostics = fds.before_ready + fds.pending if fds.terminal else fds.stderr
                    exited = SshExit(status, bytes(diagnostics).decode("utf-8", "replace"))
                    if status == 255:
                        return not_connected(exited, label, target)
                    if status < 0:
                        return NotSent("unreachable", f"the ssh call to {label} was interrupted")
                    if discovered:
                        return NotSent(
                            "failed",
                            f"`{path} machine run` fails on {target}: "
                            f"{_visible(exited.last_line) if exited.last_line else status}",
                        )
                    path = None
                    continue
                if not isinstance(accepted, AcceptedConnection):
                    return accepted
                if expect_id is not None:
                    saved = next(
                        (entry for entry in _saved_or_empty() if entry.id == expect_id), None
                    )
                    if saved is not None and saved.name != accepted.machine:
                        from meridian.lib.machines.resolve import this_machine

                        _correct_name(saved, accepted.machine, this_machine().name)
                    best_effort(
                        "cache the path of Meridian there",
                        lambda accepted=accepted, path=path: write_cache(
                            accepted.id, path=path, version=accepted.version
                        ),
                    )
                try:
                    return attachment.attach(accepted, process, bound)
                except BrokenPipeError:
                    raise
                except OSError as exc:
                    return Unanswered(str(exc))
            except KeyboardInterrupt as exc:
                raise CallInterrupted(bool(fds.written)) from exc
            finally:
                process.reap()


@dataclass(frozen=True)
class Buffered:
    deadline: float
    text: str | None = None

    def bind(self, request: MachineRequest) -> WireRequest:
        return WireRequest(
            request.argv,
            request.caller,
            request.carried,
            MachineStdin("text", self.text) if self.text is not None else MachineStdin(),
        )

    @classmethod
    def for_seconds(cls, seconds: float, *, text: str | None = None) -> Buffered:
        return cls(time.monotonic() + seconds, text)

    def start(self, target: str, path: str) -> tuple[RawSshProcess, CallFds]:
        return _start_piped(target, path, STDERR_CAP)

    def attach(
        self, accepted: AcceptedConnection, process: CallProcess, request: WireRequest
    ) -> CallResult:
        return attach_buffered(accepted, process, self.deadline)


@dataclass(frozen=True)
class Streamed:
    pass_: bool = False
    text: str | None = None

    def __post_init__(self) -> None:
        if self.pass_ and self.text is not None:
            raise ValueError("streamed stdin can't be both text and pass-through")

    def bind(self, request: MachineRequest) -> WireRequest:
        stdin = (
            MachineStdin("text", self.text)
            if self.text is not None
            else MachineStdin("pass" if self.pass_ else "none")
        )
        return WireRequest(request.argv, request.caller, request.carried, stdin)

    deadline: None = field(default=None, init=False)

    def start(self, target: str, path: str) -> tuple[RawSshProcess, CallFds]:
        return _start_piped(target, path, None)

    def attach(
        self, accepted: AcceptedConnection, process: CallProcess, request: WireRequest
    ) -> CallResult:
        return attach_stream(accepted, process, pass_stdin=request.stdin.source == "pass")


@dataclass(frozen=True)
class Terminal:
    deadline: None = field(default=None, init=False)

    def bind(self, request: MachineRequest) -> WireRequest:
        term = {key: os.environ[key] for key in ("TERM", "COLORTERM") if os.environ.get(key)}
        term.setdefault("TERM", "xterm-256color")
        if not all(TERM_VALUE_RE.fullmatch(value) for value in term.values()):
            raise RequestRefusal("TERM and COLORTERM must match [A-Za-z0-9._+-]{1,64}", "usage")
        return WireRequest(
            request.argv, request.caller, request.carried, MachineStdin("terminal"), term
        )

    def start(self, target: str, path: str) -> tuple[TerminalSshProcess, CallFds]:
        process = TerminalSshProcess(target, path)
        return process, CallFds(
            process.master_fd,
            process.master_fd,
            process.stderr.fileno(),
            stderr_cap=None,
            terminal=True,
            interrupt=process.interrupt,
        )

    def attach(
        self, accepted: AcceptedConnection, process: CallProcess, request: WireRequest
    ) -> CallResult:
        return attach_stream(accepted, process, pass_stdin=True)


def _start_piped(target: str, path: str, stderr_cap: int | None) -> tuple[RawSshProcess, CallFds]:
    process = RawSshProcess(target, (path, "machine", "run"))
    return process, CallFds(
        process.stdout.fileno(),
        process.stdin.fileno(),
        process.stderr.fileno(),
        stderr_cap=stderr_cap,
    )


def _outcome(
    accepted: AcceptedConnection,
    status: int,
    stdout: str = "",
    stderr: str = "",
) -> CallResult:
    if status == 255 or status < 0:
        return Unanswered(
            f"the connection to {accepted.machine} was lost before its answer finished"
        )
    return Answered(
        status, stdout, stderr, accepted.machine, accepted.id, accepted.version, accepted.home
    )


def attach_buffered(
    accepted: AcceptedConnection, process: CallProcess, deadline: float
) -> CallResult:
    fds = accepted.fds
    sys.stderr.write("".join(accepted.warnings))
    sys.stderr.flush()
    process.close_stdin()
    try:
        while not (fds.eof and fds.err_eof):
            if len(fds.pending) > BUFFER_CAP:
                return Unanswered(
                    "the answer is over the size limit: narrow the read (`--tail`, `--limit`)",
                    too_large=True,
                )
            fds.pump(deadline)
        if len(fds.pending) > BUFFER_CAP:
            return Unanswered(
                "the answer is over the size limit: narrow the read (`--tail`, `--limit`)",
                too_large=True,
            )
        status = process.wait(timeout=max(0, deadline - time.monotonic()))
    except (TimeoutError, OSError, subprocess.TimeoutExpired) as exc:
        return Unanswered(str(exc))
    return _outcome(
        accepted,
        status,
        bytes(fds.pending).decode("utf-8", "replace"),
        bytes(fds.stderr).decode("utf-8", "replace"),
    )


def _read(fd: int, *, terminal: bool) -> bytes:
    try:
        return os.read(fd, 65536)
    except OSError as exc:
        if terminal and exc.errno == errno.EIO:
            return b""
        raise


def _write_all(fd: int, data: bytes | bytearray) -> None:
    remaining = memoryview(data)
    while remaining:
        remaining = remaining[os.write(fd, remaining) :]


def attach_stream(
    accepted: AcceptedConnection,
    process: CallProcess,
    *,
    pass_stdin: bool = False,
) -> CallResult:
    """Raw chunks, separate output streams, no cap or command deadline."""

    fds = accepted.fds
    session_ref: str | None = None
    status_tail = b""

    def observe_status(chunk: bytes | bytearray) -> None:
        nonlocal session_ref, status_tail
        # Only the launcher's status stream, not a streamed harness transcript. Keep
        # enough tail for a status line split across chunks, never the growing output.
        text = status_tail + chunk
        found = re.search(rb"(?:^|[\r\n])Spawn id: (p[0-9]+)[\r\n]", text)
        if found is not None:
            session_ref = found[1].decode("ascii")
        status_tail = text[-128:]

    observe_status(fds.pending if fds.terminal else fds.stderr)
    _write_all(sys.stderr.fileno(), "".join(accepted.warnings).encode())
    _write_all(sys.stderr.fileno(), fds.stderr)
    _write_all(sys.stdout.fileno(), fds.pending)
    fds.pending.clear()
    readers = ([] if fds.eof else [fds.read_fd]) + ([] if fds.err_eof else [fds.stderr_fd])
    keyboard = sys.stdin.fileno() if pass_stdin else None
    pending = bytearray(fds.held_keys)
    if not pass_stdin:
        process.close_stdin()
    while readers or keyboard is not None or pending:
        # EOF on the outputs doesn't say the command has finished reading its input.
        # With no output fd left to wake select, observe SSH's exit as well.
        if not readers and process.poll() is not None:
            break
        ready, writable, _ = select.select(
            readers + ([keyboard] if keyboard is not None and not pending else []),
            [fds.write_fd] if pending else [],
            [],
            0.2 if not readers else None,
        )
        for fd in ready:
            chunk = _read(fd, terminal=fds.terminal and fd == fds.read_fd)
            if fd == keyboard:
                pending.extend(chunk)
                if not chunk:
                    keyboard = None
                    process.close_stdin()
            elif chunk:
                if fd == (fds.read_fd if fds.terminal else fds.stderr_fd):
                    observe_status(chunk)
                _write_all(sys.stdout.fileno() if fd == fds.read_fd else sys.stderr.fileno(), chunk)
            else:
                readers.remove(fd)
        if writable:
            try:
                del pending[: os.write(fds.write_fd, pending)]
            except BrokenPipeError:
                pending.clear()
                keyboard = None
                process.close_stdin()
    outcome = _outcome(accepted, process.wait())
    return replace(outcome, session_ref=session_ref) if isinstance(outcome, Unanswered) else outcome


def _saved_or_empty() -> list[SavedMachine]:
    try:
        return read_saved_machines()
    except SavedMachinesError:
        return []


def missing_text(label: str, found: Discovery) -> str:
    """Why discovery on *label* found no Meridian that can take a call."""

    if found.bad_path is not None:
        return (
            f"the install path on {label} can't be used ({found.bad_path}): link Meridian into "
            "~/.local/bin"
        )
    if found.old is not None:
        path, version = found.old
        return (
            f"Meridian on {label} is too old to take calls from other machines "
            f"({version or 'unknown version'} at {path}); run `uv tool install --upgrade "
            "meridian-cli` there"
        )
    return (
        f"no Meridian on {label}: install it there with `uv tool install meridian-cli`, or if it "
        "is installed elsewhere, link it into ~/.local/bin (the search looks at "
        "`command -v meridian`, ~/.local/bin, /opt/homebrew/bin, /usr/local/bin, ~/.cargo/bin)"
    )
