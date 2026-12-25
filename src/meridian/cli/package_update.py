"""The package update a launch by hand runs first, as ``primary.auto_update`` says.

It runs before the launch pipeline and hands it nothing: the pipeline reads what Mars installed.
The pipeline's own sync of a stale host row in ``.mars/machine.lock`` finds nothing to do after a
sync or upgrade here, which both leave a current row. Everything here prints to stderr, because a
launch's stdout may be parsed.
"""

from __future__ import annotations

import select
import subprocess
import sys
from collections.abc import Generator
from contextlib import closing, contextmanager, suppress
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, Field, ValidationError

from meridian.cli.invocation import get_global_options, placed_by_session
from meridian.cli.machine_prompt import is_terminal
from meridian.cli.mars_passthrough import (
    MarsPassthroughResult,
    execute_mars_passthrough,
    parse_mars_passthrough,
)
from meridian.lib.config.loader import load_config
from meridian.lib.config.project_root import resolve_project_root_resolution
from meridian.lib.mars_launch import MARS_NOT_FOUND, resolve_mars_executable
from meridian.lib.ops.mars import mars_root_report
from meridian.lib.platform import termios
from meridian.lib.platform.launch_gate import LaunchGate

# Every launch by hand waits for the check. It takes about half a second online and
# fails at once with no network; only a network that swallows packets reaches the limit.
_CHECK_TIMEOUT_SECONDS = 10

# A launch nobody is watching must still start.
_ANSWER_TIMEOUT_SECONDS = 15

# Mars's exit code for a source, I/O, HTTP or git failure; 2 is a config or resolution error.
_MARS_SOURCE_FAILURE = 3


class _Move(BaseModel):
    name: str
    from_: str = Field(alias="from")
    to: str
    # A sync would keep the locked version, so "no" can refuse this move.
    optional: bool


class _Preview(BaseModel):
    """What a Mars ``--diff --json`` says an upgrade or a sync would change."""

    has_changes: bool
    dependencies_moved: tuple[_Move, ...] = ()


class _MarsError(BaseModel):
    message: str


class _Failure(BaseModel):
    error: _MarsError


def update_packages(project_root: Path) -> None:
    """Upgrade or sync the project's Mars packages when a person at a terminal placed this
    launch. Never raises for a Mars failure or Ctrl-C: the launch goes on with what is installed.
    """

    if not is_terminal() or placed_by_session(get_global_options()):
        return
    project = resolve_project_root_resolution(project_root).project_root
    root = mars_root_report(project).root
    if root is None or root.kind != "project":
        return
    try:
        # The config of the project whose packages change, which can enclose this directory.
        mode = load_config(root.path).primary.auto_update
    except ValueError as exc:
        _say(f"Skipped the check for Mars package updates: {exc}")
        return
    if mode == "off":
        return
    if mode == "sync":
        _run(root.path, "sync")
        return
    preview = _preview(
        root.path, "upgrade", progress="Checking for Mars package updates (Ctrl-C to skip)…"
    )
    if preview is None or not preview.has_changes:
        return
    moves = preview.dependencies_moved
    offers = tuple(move for move in moves if move.optional)
    if offers:
        if _confirm(root.path, offers):
            _run(root.path, "upgrade")
            return
        if offers == moves:
            # The upgrade's preview counts the moves just refused, so it can't say what is left.
            rest = _preview(root.path, "sync")
            if rest is None or not rest.has_changes:
                return
    _run(root.path, "sync")


def _say(line: str) -> None:
    print(line, file=sys.stderr, flush=True)


def _run(root: Path, subcommand: Literal["sync", "upgrade"]) -> None:
    """Run ``meridian mars sync`` or ``upgrade`` with Mars's own output."""

    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), subcommand], executable=_executable()
        )
        result = execute_mars_passthrough(request, stdout=sys.stderr)
        if result.returncode == 0:
            return
        failure = f"exit code {result.returncode}, see above"
    except KeyboardInterrupt:
        _say("")
        failure = "interrupted"
    except SystemExit:
        # The passthrough printed why.
        failure = "see above"
    except (ValueError, OSError) as exc:
        failure = str(exc)
    _say(f"mars {subcommand} did not finish ({failure}). The launch goes on.")


def _executable() -> str:
    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError(MARS_NOT_FOUND)
    return executable


def _preview(
    root: Path, subcommand: Literal["sync", "upgrade"], *, progress: str = ""
) -> _Preview | None:
    """What a sync or an upgrade would change, or None when the check did not finish.

    A check stopped by the network says nothing, so an offline launch doesn't nag; a project
    whose packages can't be resolved says so.
    """

    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), subcommand, "--diff"],
            executable=_executable(),
            output_format="json",
        )
        with _progress_line(progress):
            result = execute_mars_passthrough(request, run=_run_unattended)
        if result.returncode == _MARS_SOURCE_FAILURE:
            return None
        if result.returncode == 0:
            return _Preview.model_validate_json(result.stdout_text)
        failure = _failure_line(result)
    except (subprocess.TimeoutExpired, SystemExit):
        return None
    except KeyboardInterrupt:
        _say("Skipped the check for Mars package updates.")
        return None
    except ValidationError:
        failure = "Mars's answer was not readable."
    except (ValueError, OSError) as exc:
        failure = str(exc)
    _say(f"Could not check for Mars package updates: {failure}")
    return None


@contextmanager
def _progress_line(text: str) -> Generator[None]:
    """Show *text* on the terminal while the check runs. At the end the line is cleared, with
    any ``^C`` the terminal echoed on it."""

    print(text, end="", file=sys.stderr, flush=True)
    try:
        yield
    finally:
        print("\r\x1b[K", end="", file=sys.stderr, flush=True)


def _failure_line(result: MarsPassthroughResult) -> str:
    try:
        message = _Failure.model_validate_json(result.stdout_text).error.message
    except ValidationError:
        message = ""
    return next(iter(message.splitlines()), "") or f"exit code {result.returncode}"


def _run_unattended(
    command: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    **_: object,
) -> subprocess.CompletedProcess[str]:
    """``subprocess.run`` for a check nobody asked for by name.

    It never asks for a password: it has no terminal, and git and ssh get no askpass program. The
    gate stops Mars and its git together, with SIGTERM first so that git removes a half-made clone
    from Mars's cache, then SIGKILL. It does so when this function leaves early and also when
    Meridian dies, so nothing is left holding ``.mars/sync.lock``.
    """

    gate = LaunchGate()
    unattended = env | {
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_ASKPASS": "",
        "SSH_ASKPASS_REQUIRE": "never",
    }
    with (
        closing(gate),
        subprocess.Popen(
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            **gate.spawn_kwargs(command, unattended, cwd=cwd),
        ) as process,
        # Closed before Popen waits for the child, because closing is what stops it.
        closing(gate),
    ):
        gate.adopt(process.pid)
        gate.open()
        stdout, _stderr = process.communicate(timeout=_CHECK_TIMEOUT_SECONDS)
        gate.stop()
    return subprocess.CompletedProcess(command, process.returncode, stdout, "")


def _confirm(root: Path, moves: tuple[_Move, ...]) -> bool:
    """Enter means yes, and so does ``--yes``. Ctrl-C, Ctrl-D and no answer in time mean no: they
    skip the upgrade, not the launch."""

    _say(f"Mars package updates in {root}:")
    for move in moves:
        _say(f"  {move.name} {move.from_} → {move.to}")
    if get_global_options().yes:
        return True
    while True:
        # Keys pressed before the question are not an answer to it.
        _discard_typed_keys()
        print(
            f"Upgrade before launching? [Y/n] (no in {_ANSWER_TIMEOUT_SECONDS}s) ",
            end="",
            file=sys.stderr,
            flush=True,
        )
        try:
            if not select.select([sys.stdin], [], [], _ANSWER_TIMEOUT_SECONDS)[0]:
                # An answer typed without Enter would otherwise reach the harness.
                _discard_typed_keys()
                _say("\nNo answer, so the launch goes on without the upgrade.")
                return False
            line = sys.stdin.readline()
        except KeyboardInterrupt:
            line = ""
        if not line:
            _say("")
            return False
        answer = line.strip().lower()
        if answer in ("", "y", "yes"):
            return True
        if answer in ("n", "no"):
            return False


def _discard_typed_keys() -> None:
    with suppress(OSError, termios.error):
        termios.tcflush(sys.stdin, termios.TCIFLUSH)


__all__ = ["update_packages"]
