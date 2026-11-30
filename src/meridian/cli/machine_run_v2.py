"""V2 receiving compatibility, unchanged wire semantics until removal in 0.31.0."""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import threading
from contextlib import suppress
from typing import Final

from meridian.cli.machine_run import (
    _child_env,  # pyright: ignore[reportPrivateUsage] - v2 shares the receiver environment
    _limits,  # pyright: ignore[reportPrivateUsage] - v2 shares the receiver limits
)
from meridian.lib.machines.caller import (
    MachineCaller,
    parse_machine_caller,
)
from meridian.lib.machines.ssh import CappedReader
from meridian.lib.platform.python_module import module_argv
from meridian.lib.state.machine_identity import read_or_create_machine_identity
from meridian.lib.streaming.control_socket import MAX_REQUEST_BYTES
from meridian.lib.utils.json_shapes import json_list, json_object

CALL_LIMIT_SECONDS: Final = 3600
ACCEPTED_REQUEST_VERSIONS: Final = (2,)
RESULT_MARKER: Final = b"meridian-result "

STDOUT_CAP: Final = 8 * 1024 * 1024
STDERR_CAP: Final = 16 * 1024
_PIPE_WAIT_SECONDS: Final = 2.0
_REQUEST_HEADROOM: Final = 64 * 1024  # argv, caller and the line break around the text


def _emit(marker: bytes, document: dict[str, object]) -> None:
    sys.stdout.buffer.write(marker + json.dumps(document, separators=(",", ":")).encode() + b"\n")
    sys.stdout.buffer.flush()


def _run_child(
    argv: list[str],
    stdin: str | None,
    limit: int,
    caller: MachineCaller,
    version: int,
    limits: dict[str, str],
) -> dict[str, object]:
    env, warning = _child_env(caller, limits, version)
    child = subprocess.Popen(
        module_argv("meridian", *argv),
        stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        # Its own process group, so stopping it stops what it started too: the group of the
        # child this process started, never a process it didn't.
        start_new_session=True,
    )
    assert child.stdout is not None and child.stderr is not None
    out, err = CappedReader(child.stdout, STDOUT_CAP), CappedReader(child.stderr, STDERR_CAP)
    if stdin is not None:
        threading.Thread(target=_feed, args=(child, stdin), daemon=True).start()
    threading.Thread(target=_stop_when_caller_leaves, args=(child,), daemon=True).start()
    timed_out = False
    try:
        child.wait(timeout=limit)
    except subprocess.TimeoutExpired:
        # Only the process this one started, through its handle: nothing recorded, no PID guessed.
        timed_out = True
        _stop(child)
        child.wait()
    return {
        "exit": child.returncode,
        "stdout": out.collect(_PIPE_WAIT_SECONDS).decode("utf-8", "replace"),
        "stderr": warning + err.collect(_PIPE_WAIT_SECONDS).decode("utf-8", "replace"),
        "timed_out": timed_out,
        "truncated": out.truncated,
    }


def _stop(child: subprocess.Popen[bytes]) -> None:
    """Kill the child's process group while the child is unreaped, so its pid is still ours."""

    if child.poll() is None:
        with suppress(ProcessLookupError, PermissionError):
            os.killpg(child.pid, signal.SIGKILL)


def _feed(child: subprocess.Popen[bytes], text: str) -> None:
    assert child.stdin is not None
    try:
        child.stdin.write(text.encode("utf-8"))
        child.stdin.close()
    except OSError:
        pass


def _stop_when_caller_leaves(child: subprocess.Popen[bytes]) -> None:
    """Without a terminal, ending the caller's ``ssh`` leaves this process running: EOF on the
    channel is the only sign the caller is gone."""

    while os.read(0, 65536):
        pass
    _stop(child)


def run_v2(first: bytes) -> None:
    line = first + sys.stdin.buffer.readline(MAX_REQUEST_BYTES + _REQUEST_HEADROOM - 1)
    identity = read_or_create_machine_identity()
    try:
        request = json_object(json.loads(line.decode("utf-8")))
    except ValueError:
        request = None
    parsed = _parse_request(request) if request is not None else None
    if request is None or parsed is None:
        too_big = len(line) >= MAX_REQUEST_BYTES + _REQUEST_HEADROOM and not line.endswith(b"\n")
        _emit(
            RESULT_MARKER,
            _refused(
                "the request is over the size limit"
                if too_big
                else "the request is not one this build reads (versions "
                f"{', '.join(map(str, ACCEPTED_REQUEST_VERSIONS))})"
            ),
        )
        return
    argv, stdin, limit, version = parsed
    caller = json_object(request.get("caller"))
    parsed_caller = parse_machine_caller(caller)
    if caller is None or parsed_caller is None:
        _emit(RESULT_MARKER, _refused("the request names no usable caller"))
        return
    limits = _limits(caller.get("limits"))
    if isinstance(limits, str):
        _emit(RESULT_MARKER, _refused(f"the request's caller can't be bounded here: {limits}"))
        return
    if parsed_caller.machine_id == identity.id:
        # Two machines with one identity file (a cloned home, a restored backup): the caller's
        # sessions would pass for this machine's own.
        _emit(
            RESULT_MARKER,
            _refused(
                f"the calling machine has the ID of {identity.name}, the machine it called: one "
                "of the two is a copy. Remove `machine.json` from the copy's Meridian home so "
                "it gets its own ID"
            ),
        )
        return
    _emit(RESULT_MARKER, _run_child(argv, stdin, limit, parsed_caller, version, limits))


def _parse_request(request: dict[str, object]) -> tuple[list[str], str | None, int, int] | None:
    argv, stdin, limit = request.get("argv"), request.get("stdin"), request.get("limit")
    version = request.get("v")
    arguments = json_list(argv)
    if (
        not isinstance(version, int)
        or isinstance(version, bool)
        or version not in ACCEPTED_REQUEST_VERSIONS
        or arguments is None
        or not arguments
        or not all(isinstance(item, str) for item in arguments)
        or not (stdin is None or isinstance(stdin, str))
        or not isinstance(limit, int)
        or isinstance(limit, bool)
        or not 0 < limit <= CALL_LIMIT_SECONDS
    ):
        return None
    return [str(item) for item in arguments], stdin, limit, version


def _refused(text: str) -> dict[str, object]:
    return {"exit": 2, "stdout": "", "stderr": "", "refused": text}


__all__ = ["run_v2"]
