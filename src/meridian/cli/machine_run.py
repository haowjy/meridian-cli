"""Receive v3, accept before starting a child, then leave its bytes to SSH."""

from __future__ import annotations

import errno
import json
import os
import select
import signal
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable, Generator
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path
from typing import IO, Final

import psutil

from meridian import __version__
from meridian.env_registry import ENV_VAR_BY_NAME, has_session_env
from meridian.lib.machines.call import (
    ACCEPTED_REQUEST_VERSIONS,
    ANSWER_MARKER,
    HANGUP_GRACE_SECONDS,
    READY_MARKER,
    RequestRefusal,
    WireRequest,
)
from meridian.lib.machines.caller import (
    MACHINE_CALL_ENV,
    MachineCaller,
    is_machine_call,
)
from meridian.lib.machines.discover import CHECK_WORD
from meridian.lib.machines.typed_path import recorded_path
from meridian.lib.platform import get_home_path, termios, tty
from meridian.lib.platform.python_module import installed_executable, module_argv, scripts_dir
from meridian.lib.state.machine_identity import read_or_create_machine_identity
from meridian.lib.state.user_paths import get_user_home
from meridian.lib.streaming.control_socket import MAX_REQUEST_BYTES
from meridian.lib.utils.json_shapes import json_object

_KEPT_ENV: Final = ("HOME", "PATH", "LANG", "USER", "LOGNAME", "SHELL", "TMPDIR", "MERIDIAN_HOME")


def _emit(marker: bytes, document: dict[str, object]) -> None:
    try:
        sys.stdout.buffer.write(
            marker + json.dumps(document, separators=(",", ":")).encode() + b"\n"
        )
        sys.stdout.buffer.flush()
    except OSError as exc:
        if exc.errno == errno.EIO:
            raise SystemExit(129) from exc
        raise


def _meridian_only_dir() -> Path:
    """A directory holding one entry, ``meridian``, a link to this build's script. Raises
    ``OSError`` when it can't be made."""

    script = installed_executable("meridian")
    if script is None:
        raise FileNotFoundError(f"no `meridian` script in {scripts_dir()}")
    link = get_user_home() / "machine" / "bin" / "meridian"
    with suppress(OSError):
        if os.readlink(link) == script:
            return link.parent
    link.parent.mkdir(parents=True, exist_ok=True)
    staged = link.with_name(f".meridian.{os.getpid()}.tmp")
    with suppress(FileNotFoundError):
        staged.unlink()
    os.symlink(script, staged)
    try:
        os.replace(staged, link)
    except OSError:
        with suppress(OSError):
            staged.unlink()
        raise
    return link.parent


def _limits(raw: object) -> dict[str, str] | str:
    """The caller's limits (``env_registry``'s caller limits) as the child's variables, or why
    the request can't be run. A limit this side can't read refuses the request: dropped, the
    command would run with less bound than its caller has."""

    if raw is None:
        return {}
    fields = json_object(raw)
    if fields is None:
        return "its `limits` is not an object"
    limits: dict[str, str] = {}
    for name, value in fields.items():
        entry = ENV_VAR_BY_NAME.get(name)
        if entry is None or entry.caller_limit is None or not isinstance(value, str):
            return f"its limit {name[:64]!r} is not one this build sets"
        try:
            limits[name] = entry.caller_limit.receive(value)
        except ValueError as exc:
            return str(exc)
    return limits


def _child_env(
    caller: MachineCaller, limits: dict[str, str], version: int = 3
) -> tuple[dict[str, str], str]:
    """The child's environment, and a warning for the caller when ``PATH`` had to fall back."""

    env = {
        key: value for key, value in os.environ.items() if key in _KEPT_ENV or key.startswith("LC_")
    }
    env.update(limits)
    # An SSH command's PATH is the system's, without the directory Meridian is installed in
    # or the harnesses a login shell adds: the command gets the PATH a person's shell gave
    # `meridian` here, when one was recorded. What it starts (an `inbox.received` hook row)
    # runs `meridian` by name. The install's own script directory also holds `python3`, which
    # must not shadow the system's.
    warning = ""
    try:
        first = _meridian_only_dir()
    except OSError as exc:
        first = scripts_dir()
        warning = (
            f"warning: can't link `meridian` under the Meridian home ({exc}); PATH for this "
            f"command starts with {first}, so its `python3` comes first too\n"
        )
    env["PATH"] = os.pathsep.join(filter(None, [str(first), recorded_path() or env.get("PATH")]))
    env[MACHINE_CALL_ENV] = caller.for_child(version)
    return env, warning


def _read_exact(fd: int, size: int) -> bytes:
    data = bytearray()
    while len(data) < size:
        chunk = os.read(fd, min(65536, size - len(data)))
        if not chunk:
            raise RequestRefusal("the request ended before its declared length")
        data.extend(chunk)
    return bytes(data)


def _child_signals() -> None:
    for number in (signal.SIGINT, signal.SIGQUIT, signal.SIGTSTP):
        signal.signal(number, signal.SIG_DFL)


def start_child(
    argv: list[str],
    env: dict[str, str],
    *,
    stdin: int | IO[bytes] | None,
    stdout: int | IO[bytes] | None,
    stderr: int | IO[bytes] | None,
    extra_fds: tuple[int, ...] = (),
) -> subprocess.Popen[bytes]:
    """The one v3 child-start seam: attachments choose wiring, not a second launch path."""

    return subprocess.Popen(
        module_argv("meridian", *argv),
        env=env,
        stdin=stdin,
        stdout=stdout,
        stderr=stderr,
        pass_fds=extra_fds,
        process_group=0,
        preexec_fn=_child_signals,
    )


def _child_exited(pid: int, *, resume_stopped: bool = False) -> bool:
    # Keep the PID reserved until every group signal is sent. Darwin lacks waitid.
    if sys.platform == "darwin":
        status = psutil.Process(pid).status()
        exited, stopped = status == psutil.STATUS_ZOMBIE, status == psutil.STATUS_STOPPED
    else:
        events = os.WEXITED | os.WNOHANG | os.WNOWAIT
        if resume_stopped:
            events |= os.WSTOPPED
        event = os.waitid(os.P_PID, pid, events)
        stopped = event is not None and event.si_code == os.CLD_STOPPED
        exited = event is not None and not stopped
    if resume_stopped and stopped:
        with suppress(ProcessLookupError):
            os.killpg(pid, signal.SIGCONT)
    return exited


def _hangup_group(child: subprocess.Popen[bytes]) -> None:
    # No wait/poll until escalation: even an exited group leader must remain unreaped so
    # its PID cannot be reused while we still signal its descendants.
    with suppress(ProcessLookupError):
        os.killpg(child.pid, signal.SIGHUP)
        os.killpg(child.pid, signal.SIGCONT)
    deadline = time.monotonic() + HANGUP_GRACE_SECONDS
    while time.monotonic() < deadline:
        if _child_exited(child.pid):
            break
        time.sleep(min(0.1, max(0, deadline - time.monotonic())))
    with suppress(ProcessLookupError):
        os.killpg(child.pid, signal.SIGKILL)


@contextmanager
def _hangup_watch(*, terminal: bool) -> Generator[Callable[[], bool]]:
    # kqueue observes EOF without reading the child's input; Darwin poll ignores ttys.
    if terminal and sys.platform == "darwin":
        queue = select.kqueue()
        try:
            queue.control(
                [select.kevent(1, filter=select.KQ_FILTER_READ, flags=select.KQ_EV_ADD)], 0, 0
            )
            yield lambda: any(event.flags & select.KQ_EV_EOF for event in queue.control(None, 1, 0))
        finally:
            queue.close()
    else:
        poller = select.poll()
        poller.register(1, select.POLLHUP | select.POLLERR)
        yield lambda: bool(poller.poll(0))


def _wait_child(child: subprocess.Popen[bytes], hung: Callable[[], bool], *, terminal: bool) -> int:
    with _hangup_watch(terminal=terminal) as disconnected:
        while True:
            if hung() or disconnected():
                _hangup_group(child)
                break
            if _child_exited(child.pid, resume_stopped=terminal):
                break
            time.sleep(0.05)
    status = child.wait()
    return 128 - status if status < 0 else 254 if status == 255 else status


def _text_input(fd: int, text: str) -> None:
    try:
        data = memoryview(text.encode("utf-8"))
        while data:
            data = data[os.write(fd, data) :]
    except BrokenPipeError:
        pass
    finally:
        os.close(fd)


def _set_foreground(group: int) -> None:
    previous = signal.signal(signal.SIGTTOU, signal.SIG_IGN)
    try:
        os.tcsetpgrp(0, group)
    finally:
        signal.signal(signal.SIGTTOU, previous)


@contextmanager
def _foreground_terminal() -> Generator[bool]:
    terminal = os.isatty(0)
    if not terminal:
        yield False
        return
    group = os.tcgetpgrp(0)
    try:
        yield True
    finally:
        with suppress(OSError):
            _set_foreground(group)


def _terminal_env(term: dict[str, str], env: dict[str, str]) -> None:
    env.update(term)
    try:
        found = (
            subprocess.run(
                ["infocmp", term["TERM"]],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            ).returncode
            == 0
        )
    except FileNotFoundError:
        found = False
    if not found:
        env["TERM"] = "xterm-256color"


def run_machine_call(*, check: bool) -> None:
    if is_machine_call():
        raise ValueError(
            "`meridian machine run` answers a call from another machine: "
            "a call from another machine can't reach a third"
        )
    if has_session_env(os.environ):
        raise ValueError(
            "`meridian machine run` answers a call from another machine over SSH, and this "
            "runs in a Meridian session: send the command with `meridian --machine <name> ...`"
        )
    if check:
        print(CHECK_WORD)
        return
    with ExitStack() as stack:
        attrs = termios.tcgetattr(0) if os.isatty(0) else None
        try:
            try:
                if attrs is not None:
                    tty.setraw(0, termios.TCSANOW)
                request, env, warning = _receive()
                try:
                    carried = stack.enter_context(tempfile.TemporaryFile())
                    carried.write(json.dumps(request.carried, ensure_ascii=False).encode("utf-8"))
                    carried.flush()
                except OSError as exc:
                    raise RequestRefusal(f"cannot prepare carried text: {exc}") from exc
                env[MACHINE_CALL_ENV] = request.caller.for_child(3, carried_fd=carried.fileno())
            finally:
                if attrs is not None:
                    with suppress(OSError, termios.error):
                        termios.tcsetattr(0, termios.TCSANOW, attrs)
        except RequestRefusal as exc:
            _emit(ANSWER_MARKER, {"ok": False, "kind": exc.kind, "text": str(exc)})
            return
        hung = False

        def hangup(_n: int, _f: object) -> None:
            nonlocal hung
            hung = True

        previous = signal.signal(signal.SIGHUP, hangup)
        read_fd, write_fd = os.pipe() if request.stdin.source == "text" else (None, None)
        try:
            _emit(ANSWER_MARKER, {"ok": True, "warnings": [warning] if warning else []})
            with _foreground_terminal() as terminal:
                if hung:
                    raise SystemExit(129)
                child = start_child(
                    request.argv,
                    env,
                    stdin=read_fd
                    if read_fd is not None
                    else 0
                    if request.stdin.source in ("pass", "terminal")
                    else subprocess.DEVNULL,
                    stdout=None,
                    stderr=None,
                    extra_fds=(carried.fileno(),),
                )
                if terminal:
                    _set_foreground(child.pid)
                    # It may have read before tcsetpgrp and stopped on SIGTTIN.
                    with suppress(ProcessLookupError):
                        os.killpg(child.pid, signal.SIGCONT)
                if read_fd is not None and write_fd is not None:
                    os.close(read_fd)
                    threading.Thread(
                        target=_text_input, args=(write_fd, request.stdin.text or ""), daemon=True
                    ).start()
                status = _wait_child(child, lambda: hung, terminal=terminal)
        finally:
            signal.signal(signal.SIGHUP, previous)
        raise SystemExit(status)


__all__ = ["run_machine_call"]


def _receive() -> tuple[WireRequest, dict[str, str], str]:
    identity = read_or_create_machine_identity()
    sys.stdout.buffer.write(b"\n")
    _emit(
        READY_MARKER,
        {
            "machine": identity.name,
            "id": identity.id,
            "version": __version__,
            "v": list(ACCEPTED_REQUEST_VERSIONS),
            "home": str(get_home_path()),
        },
    )
    first = os.read(0, 1)
    if first == b"{":
        from meridian.cli.machine_run_v2 import run_v2

        run_v2(first)
        raise SystemExit(0)
    if first != b"\0":
        raise RequestRefusal("the request is not one this build reads (versions 2, 3)", "version")
    for number in (signal.SIGINT, signal.SIGQUIT, signal.SIGTSTP):
        signal.signal(number, signal.SIG_IGN)
    size = int.from_bytes(first + _read_exact(0, 7), "big")
    if size > MAX_REQUEST_BYTES:
        raise RequestRefusal("the request is over the size limit", "too_large")
    try:
        request = WireRequest.decode(json.loads(_read_exact(0, size).decode("utf-8")))
    except (ValueError, UnicodeError) as exc:
        if isinstance(exc, RequestRefusal):
            raise
        raise RequestRefusal("the request is not UTF-8 JSON") from exc
    limits = _limits(request.caller.limits)
    if isinstance(limits, str):
        raise RequestRefusal(f"the request's caller can't be bounded here: {limits}")
    if request.caller.machine_id == identity.id:
        raise RequestRefusal(
            f"the calling machine has the ID of {identity.name}, the machine it called: one "
            "of the two is a copy. Remove `machine.json` from the copy's Meridian home "
            "so it gets its own ID"
        )
    env, warning = _child_env(request.caller, limits)
    if (request.stdin.source == "terminal") != os.isatty(0):
        raise RequestRefusal(
            "terminal stdin requires an SSH terminal, and stream stdin requires pipes"
        )
    if request.term is not None:
        _terminal_env(request.term, env)
    return request, env, warning
