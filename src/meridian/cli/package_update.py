"""The package update a launch by hand runs first, as ``primary.auto_update`` says.

It runs before the launch pipeline and hands it nothing: the pipeline reads what Mars installed.
The pipeline's own sync of a stale host row in ``.mars/machine.lock`` finds nothing to do after a
sync or upgrade here, which both leave a current row. Everything here prints to stderr, because a
launch's stdout may be parsed.
"""

from __future__ import annotations

import os
import signal
import subprocess
import sys
from contextlib import suppress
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

# Every launch by hand waits for this check. It takes 1-2 seconds online and fails at once with
# no network; only a network that swallows packets reaches the limit.
_CHECK_TIMEOUT_SECONDS = 10

# Mars's exit code for a source, I/O, HTTP or git failure; 2 is a config or resolution error.
_MARS_SOURCE_FAILURE = 3


class _Move(BaseModel):
    name: str
    from_: str = Field(alias="from")
    to: str


class _Preview(BaseModel):
    """What ``mars upgrade --diff --json`` says an upgrade would change.

    ``kept`` is left out: a hand-edited file stays kept, so it would sync on every launch.
    """

    dependencies_moved: tuple[_Move, ...]
    installed: int
    updated: int
    removed: int
    dropped_targets: tuple[str, ...]
    pending_targets: tuple[str, ...]
    dropped_outputs: tuple[str, ...]
    native_emitted: int
    native_removed: int
    hook_files_rewritten: int
    mcp_files_changed: int

    @property
    def changes_anything(self) -> bool:
        return any(value for _name, value in self)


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
    resolved = resolve_project_root_resolution(project_root).project_root
    mode = load_config(resolved).primary.auto_update
    if mode == "off":
        return
    root = mars_root_report(resolved).root
    if root is None or root.kind != "project":
        return
    if mode == "sync":
        _run(root.path, "sync")
        return
    preview = _preview_upgrade(root.path)
    if preview is None or not preview.changes_anything:
        return
    if not (preview.dependencies_moved and _confirm(preview.dependencies_moved)):
        _run(root.path, "sync")
    elif _run(root.path, "upgrade") == "interrupted":
        # Ctrl-C can stop Mars between writes; the sync removes the items it had half installed.
        _run(root.path, "sync")


def _say(line: str) -> None:
    print(line, file=sys.stderr, flush=True)


def _run(
    root: Path, subcommand: Literal["sync", "upgrade"]
) -> Literal["finished", "failed", "interrupted"]:
    """Run ``meridian mars sync`` or ``upgrade`` with Mars's own output."""

    outcome = "failed"
    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), subcommand], executable=_executable()
        )
        result = execute_mars_passthrough(request, stdout=sys.stderr)
        if result.returncode == 0:
            return "finished"
        failure = f"exit code {result.returncode}, see above"
    except KeyboardInterrupt:
        _say("")
        outcome = failure = "interrupted"
    except SystemExit:
        # The passthrough printed why.
        failure = "see above"
    except (ValueError, OSError) as exc:
        failure = str(exc)
    _say(f"mars {subcommand} did not finish ({failure}). The launch goes on.")
    return outcome


def _executable() -> str:
    executable = resolve_mars_executable()
    if executable is None:
        raise ValueError(MARS_NOT_FOUND)
    return executable


def _preview_upgrade(root: Path) -> _Preview | None:
    """What an upgrade would change, or None when the check did not finish.

    A check stopped by the network says nothing, so an offline launch doesn't nag; a project
    whose packages can't be resolved says so.
    """

    try:
        request = parse_mars_passthrough(
            ["--root", root.as_posix(), "upgrade", "--diff"],
            executable=_executable(),
            output_format="json",
        )
        result = execute_mars_passthrough(request, run=_run_unattended)
    except subprocess.TimeoutExpired:
        return None
    except KeyboardInterrupt:
        _say("\nSkipped the check for Mars package updates.")
        return None
    except SystemExit:
        return None
    except (ValueError, OSError) as exc:
        _say(f"Could not check for Mars package updates: {exc}")
        return None
    if result.returncode == _MARS_SOURCE_FAILURE:
        return None
    if result.returncode != 0:
        _say(f"Could not check for Mars package updates: {_failure_line(result)}")
        return None
    try:
        return _Preview.model_validate_json(result.stdout_text)
    except ValidationError:
        _say("Could not check for Mars package updates: Mars's answer was not readable.")
        return None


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

    It never asks for a password: it has no terminal, and git and ssh get no askpass program. It
    runs in its own process group so that stopping it also stops git, whose SIGTERM handler
    removes a half-made clone from Mars's cache.
    """

    process = subprocess.Popen(
        command,
        cwd=cwd,
        env=env | {"GIT_TERMINAL_PROMPT": "0", "GIT_ASKPASS": "", "SSH_ASKPASS_REQUIRE": "never"},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        start_new_session=True,
    )
    try:
        stdout, _stderr = process.communicate(timeout=_CHECK_TIMEOUT_SECONDS)
    except BaseException:
        with suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGTERM)
        process.communicate()
        raise
    return subprocess.CompletedProcess(command, process.returncode, stdout, "")


def _confirm(moves: tuple[_Move, ...]) -> bool:
    """Enter means yes, and so does ``--yes``. Ctrl-C and Ctrl-D mean no: they skip the upgrade,
    not the launch."""

    _say("Mars package updates:")
    for move in moves:
        _say(f"  {move.name} {move.from_} → {move.to}")
    if get_global_options().yes:
        return True
    while True:
        print("Upgrade before launching? [Y/n] ", end="", file=sys.stderr, flush=True)
        try:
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


__all__ = ["update_packages"]
