"""Compatibility output for a plugin-held launch captured by a script or requested as JSON.

Stdout is one shell line (``(cd DIR && <harness> ...)``, so ``eval`` leaves the caller's shell
where it was). A command that is long or holds a newline is written to a private script
under the harness's state directory and stdout is ``sh <script>``: some shells and the
agents that paste the line cap its length. ``env`` is only what the harness projects on top
of the caller's environment, never the child environment Meridian bound.
"""

from __future__ import annotations

import os
import shlex
import time
import uuid
from collections.abc import Mapping, Sequence
from pathlib import Path

from pydantic import BaseModel, ConfigDict, Field

from meridian.lib.core.util import FormatContext
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text

_ONE_LINER_MAX_CHARS = 240
_SCRIPT_MAX_AGE_SECONDS = 7 * 24 * 3600


def eval_hint(harness: str) -> str:
    from meridian.lib.machines.caller import command_for_reader

    command = command_for_reader(f"meridian {harness} ...")
    return f'eval "$({command})" runs it in your shell'


class PrintedLaunch(BaseModel):
    """``--json`` is this model; text output is ``command``."""

    model_config = ConfigDict(frozen=True)

    command: str
    argv: tuple[str, ...]
    cwd: str
    env: dict[str, str]
    script: str | None = None
    warnings: tuple[str, ...] = ()
    machine: str | None = Field(default=None, exclude_if=lambda value: value is None)

    def format_text(self, ctx: FormatContext | None = None) -> str:
        _ = ctx
        return self.command


def print_launch(
    *,
    argv: Sequence[str],
    cwd: Path,
    env: Mapping[str, str],
    warnings: Sequence[str],
    script_dir: Path,
) -> PrintedLaunch:
    from meridian.lib.machines.caller import machine_call_caller, machine_label

    caller = machine_call_caller()
    words = shlex.join([*(f"{key}={value}" for key, value in env.items()), *argv])
    where = shlex.quote(cwd.as_posix())
    one_liner = f"(cd {where} && {words})"
    script: Path | None = None
    if caller is not None:
        if caller.ssh is None:
            raise ValueError(
                "Cannot print a launch for the machine call: the caller supplied no SSH "
                "target. Update Meridian on the calling machine and run the command again."
            )
        path = f"export PATH={shlex.quote(os.environ.get('PATH', ''))}\n"
        script = _write_script(
            script_dir, f"{path}cd {where} && exec {'env ' if env else ''}{words}\n"
        )
        remote = shlex.join(["sh", script.as_posix()])
        command = f"ssh -t -- {shlex.quote(caller.ssh)} {shlex.quote(remote)}"
    elif len(one_liner) > _ONE_LINER_MAX_CHARS or "\n" in one_liner:
        script = _write_script(script_dir, f"cd {where} && exec {'env ' if env else ''}{words}\n")
        command = f"sh {shlex.quote(script.as_posix())}"
    else:
        command = one_liner
    return PrintedLaunch(
        command=command,
        machine=machine_label() if caller is not None else None,
        argv=tuple(argv),
        cwd=cwd.as_posix(),
        env=dict(env),
        script=script.as_posix() if script is not None else None,
        warnings=tuple(warnings),
    )


def _write_script(script_dir: Path, text: str) -> Path:
    script_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    _prune(script_dir)
    path = script_dir / f"{uuid.uuid4().hex[:12]}.sh"
    atomic_write_text(path, text, durable=False, permissions=PRIVATE_FILE_MODE)
    return path


def _prune(script_dir: Path) -> None:
    cutoff = time.time() - _SCRIPT_MAX_AGE_SECONDS
    for path in script_dir.glob("*.sh"):
        try:
            if path.stat().st_mtime < cutoff:
                os.unlink(path)
        except FileNotFoundError:
            continue  # another run pruned it first


__all__ = ["PrintedLaunch", "eval_hint", "print_launch"]
