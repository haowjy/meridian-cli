"""V3 handshake over fds, then buffered or streamed attachment to SSH's bytes."""

from __future__ import annotations

import json
import logging
import os
import select
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Generator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, field
from types import FrameType
from typing import Final, Literal, Never

from meridian.lib.core.refs import is_machine_id, is_machine_name
from meridian.lib.machines.caller import MachineCaller, caller_path, is_machine_call
from meridian.lib.machines.discover import Discovery, discover, read_cached_path, write_cache
from meridian.lib.machines.home_write import best_effort
from meridian.lib.machines.results import Answered, CallResult, NotSent, Unanswered
from meridian.lib.machines.ssh import RawSshProcess, SshExit, SshUnavailable, not_connected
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
REQUEST_VERSION: Final = 3
ACCEPTED_REQUEST_VERSIONS: Final = (2, 3)
BUFFER_CAP: Final = 8 * 1024 * 1024
STDERR_CAP: Final = 16 * 1024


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
    stdin: MachineStdin = field(default_factory=MachineStdin)
    carried: dict[str, object] = field(default_factory=lambda: dict[str, object]())
    term: dict[str, str] | None = None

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

    def pump(self, deadline: float, data: memoryview | None = None) -> int:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("the machine call reached its deadline")
        readers = ([] if self.eof else [self.read_fd]) + ([] if self.err_eof else [self.stderr_fd])
        readable, writable, _ = select.select(
            readers, [self.write_fd] if data else [], [], remaining
        )
        if not readable and not writable:
            raise TimeoutError("the machine call reached its deadline")
        for fd in readable:
            chunk = os.read(fd, 65536)
            if fd == self.read_fd:
                self.pending.extend(chunk)
                self.eof = not chunk
            else:
                cap = self.stderr_cap if self.written else STDERR_CAP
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
    deadline: float,
    *,
    label: str,
    expect_id: str | None = None,
) -> AcceptedConnection | NotSent | Unanswered:
    """Only the ready/request/answer exchange. No subprocess or attachment policy here."""

    try:
        while True:
            line = fds.line(deadline)
            if line is None:
                raise _NoReady
            if line.startswith(READY_MARKER):
                ready = _ready(line)
                if ready is None:
                    return NotSent("failed", f"{label} sent a bad ready line")
                break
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
            if kind in ("refused", "version", "too_large") and isinstance(text, str):
                return NotSent(str(kind), text)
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


def call_machine(
    target: str,
    argv: list[str],
    stdin: str | None,
    limit: int | None,
    expect_id: str | None = None,
    *,
    caller: MachineCaller | None = None,
    binary: str | None = None,
    label: str | None = None,
    stream: bool = False,
    pass_stdin: bool = False,
) -> CallResult:
    """Connect once per call; stream forwarded commands, buffer internal reads with a deadline."""

    label = label or target
    if is_machine_call():
        return NotSent("refused", "a call from another machine can't reach a third machine")
    if caller is None:
        return NotSent("refused", "the request names no caller")
    source = (
        MachineStdin("text", stdin)
        if stdin is not None
        else MachineStdin("pass" if pass_stdin else "none")
    )
    try:
        data = MachineRequest(argv, caller, source).encode()
    except UnicodeEncodeError as exc:
        return NotSent("usage", f"the text can't be sent as UTF-8: {exc.reason}")
    except ValueError as exc:
        return NotSent("too_large", str(exc))
    deadline = time.monotonic() + limit if limit is not None else None
    path = binary or (read_cached_path(expect_id) if expect_id else None)
    discovered = False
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
                process = RawSshProcess(target, (path, "machine", "run"))
            except SshUnavailable as exc:
                return NotSent("failed", str(exc))
            fds = CallFds(
                process.stdout.fileno(),
                process.stdin.fileno(),
                process.stderr.fileno(),
                stderr_cap=None if stream else STDERR_CAP,
            )
            try:
                try:
                    accepted = handshake(
                        fds,
                        data,
                        min(deadline or float("inf"), time.monotonic() + CONNECT_SECONDS),
                        label=label,
                        expect_id=expect_id,
                    )
                except _NoReady:
                    try:
                        status = process.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        return NotSent("unreachable", f"{label} closed stdout without a ready line")
                    exited = SshExit(status, bytes(fds.stderr).decode("utf-8", "replace"))
                    if status == 255:
                        return not_connected(exited, label, target)
                    if status < 0:
                        return NotSent("unreachable", f"the ssh call to {label} was interrupted")
                    if discovered:
                        return NotSent(
                            "failed",
                            f"`{path} machine run` fails on {target}: {exited.last_line or status}",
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
                if stream:
                    try:
                        return attach_stream(accepted, process, pass_stdin=source.source == "pass")
                    except BrokenPipeError:
                        raise
                    except OSError as exc:
                        return Unanswered(str(exc))
                assert deadline is not None
                return attach_buffered(accepted, process, deadline)
            finally:
                process.reap()


def _outcome(
    accepted: AcceptedConnection, status: int, stdout: str = "", stderr: str = ""
) -> CallResult:
    if status == 255 or status < 0:
        name = accepted.machine
        return Unanswered(
            f"the connection to {name} was lost; what ran there may still be running "
            f"until {name} notices. "
            f"`meridian spawn list --machine {name}` shows it; "
            f"`meridian --continue {name}/<id>` resumes a session, "
            f"`meridian spawn cancel {name}/<id>` stops one."
        )
    return Answered(
        status, stdout, stderr, accepted.machine, accepted.id, accepted.version, accepted.home
    )


def attach_buffered(
    accepted: AcceptedConnection, process: RawSshProcess, deadline: float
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


def _write_all(fd: int, data: bytes | bytearray) -> None:
    remaining = memoryview(data)
    while remaining:
        remaining = remaining[os.write(fd, remaining) :]


def attach_stream(
    accepted: AcceptedConnection, process: RawSshProcess, *, pass_stdin: bool = False
) -> CallResult:
    """Raw chunks, separate output streams, no cap or command deadline."""

    fds = accepted.fds
    _write_all(sys.stderr.fileno(), "".join(accepted.warnings).encode())
    _write_all(sys.stderr.fileno(), fds.stderr)
    _write_all(sys.stdout.fileno(), fds.pending)
    fds.pending.clear()
    readers = ([] if fds.eof else [fds.read_fd]) + ([] if fds.err_eof else [fds.stderr_fd])
    keyboard = sys.stdin.fileno() if pass_stdin else None
    pending = bytearray()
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
            chunk = os.read(fd, 65536)
            if fd == keyboard:
                pending.extend(chunk)
                if not chunk:
                    keyboard = None
                    process.close_stdin()
            elif chunk:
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
    return _outcome(accepted, process.wait())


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
