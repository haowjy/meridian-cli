"""Wake a finished spawn with a message: ``spawn --continue`` in the background.

It runs the command the sender would otherwise be told to run, so every check on
``--continue`` (the caller's limits, a parent cycle, the checkout) applies, and the sender is
owed the result.
"""

from __future__ import annotations

import asyncio
import os
import subprocess
import time
from dataclasses import replace
from pathlib import Path

from meridian.lib.config.loader import load_config
from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.process_start import starting_cwd, starting_env
from meridian.lib.idle.policy import IdlePolicyConfig, resolve_policy
from meridian.lib.machines.caller import command_for_reader, machine_call_caller
from meridian.lib.message.result import Delivered, Failed, Retry
from meridian.lib.ops.locate import RunTarget
from meridian.lib.ops.runtime import resolve_project_authority
from meridian.lib.platform.python_module import module_argv
from meridian.lib.state.launch_lock import lock_path, shared_try
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import read_derived
from meridian.lib.utils.json_shapes import json_object, loads_json_object

_OTHER_LAUNCH_TIMEOUT_SECONDS = 30.0
_OTHER_LAUNCH_POLL_SECONDS = 0.1


def idle_policy(target: RunTarget, harness: str | None) -> IdlePolicyConfig:
    """The idle settings of the receiver's own project."""

    project_root = target.project_root
    if project_root is None or not project_root.is_dir():
        project_root = resolve_project_authority().project_root
    return resolve_policy(harness or "", load_config(project_root))


def may_wake(failure: Failed, target: RunTarget, row: SpawnRecord, *, forced: bool) -> bool:
    """Whether this message starts the finished spawn it was refused by."""

    retry = failure.retry
    # A primary is a person's session: only they reopen it.
    if retry is None or retry.resume is None or row.kind == "primary":
        return False
    if forced:
        return True
    if row.status == "cancelled":
        return False
    match idle_policy(target, row.harness).wake:
        case "always":
            return True
        case "warm":
            return not retry.cache_expired
        case "never":
            return False


def _continue(retry: Retry, text: str, launch: LaunchPaths) -> tuple[int, str, str]:
    """Run the command and block on it: Codex's sandbox denies the socket write a worker
    thread wakes asyncio with, so ``asyncio.to_thread`` never returns there."""

    assert retry.resume is not None
    project = ["-C", retry.project] if retry.project is not None else []
    env = starting_env()
    env["_MERIDIAN_WAKE_LAUNCH"] = str(launch.dir.resolve())
    if config := os.environ.get("MERIDIAN_CONFIG"):
        env["MERIDIAN_CONFIG"] = str(Path(config).expanduser().absolute())
    # In a command another machine sent, the texts it carried are behind an inherited file.
    caller = machine_call_caller()
    carried = caller.carried_fd if caller is not None else None
    done = subprocess.run(
        module_argv(
            "meridian",
            *project,
            *("spawn", "--continue", retry.resume, "--bg", "--prompt-file", "-", "--json"),
        ),
        input=text.encode("utf-8"),
        capture_output=True,
        env=env,
        cwd=starting_cwd(),
        pass_fds=(carried,) if carried is not None else (),
        check=False,
    )
    return (
        done.returncode,
        done.stdout.decode("utf-8", errors="replace"),
        done.stderr.decode("utf-8", errors="replace"),
    )


def _answer(stdout: str, stderr: str, spawn_id: str) -> dict[str, object] | None:
    """The command's JSON: its result on stdout, or a refusal as a line on stderr."""

    if stdout.strip():
        result = loads_json_object(stdout)
        if result is None or result.get("spawn_id", spawn_id) != spawn_id:
            return None
        if result.get("status") == "running" and result.get("spawn_id") == spawn_id:
            return result
        if result.get("status") in ("failed", "cancelled") or result.get("ok") is False:
            return result
        return None
    # Structured logs can have an error field too. Only JsonSink.error is a refusal.
    for line in reversed(stderr.splitlines()):
        answer = loads_json_object(line)
        if answer is not None and isinstance(answer.get("error"), str) and answer.get("exit_code"):
            return answer
    return None


def _why(answer: dict[str, object]) -> str:
    error = answer.get("error")
    detail = json_object(error)
    for text in (detail.get("text") if detail is not None else None, answer.get("message"), error):
        if isinstance(text, str) and text.strip():
            return text.strip().rstrip(".")
    return "`spawn --continue` gave no reason"


async def _other_launch(runtime_root: Path, row: SpawnRecord) -> bool:
    """Wait for a competing continuation to publish a live row under the launch lock."""

    path = lock_path(runtime_root, row.id)
    deadline = time.monotonic() + _OTHER_LAUNCH_TIMEOUT_SECONDS
    while True:
        held = shared_try(path) is False
        current = read_derived(runtime_root, row.id)
        if current is None:
            return False
        if is_active_spawn_status(current.status):
            return True
        if not held or current.launch_number != row.launch_number or time.monotonic() >= deadline:
            return False
        await asyncio.sleep(_OTHER_LAUNCH_POLL_SECONDS)


async def wake_finished(
    failure: Failed, target: RunTarget, row: SpawnRecord, text: str
) -> Delivered | Failed | None:
    """Continue the finished *row* with *text*; ``None`` when another launch got there first,
    so the message goes to that one.

    Only a missing answer leaves the text's fate unknown: ``spawn --continue`` answers
    ``running`` once its worker has the text, and any other answer means it was not sent.
    """

    retry = failure.retry
    assert retry is not None and retry.resume is not None
    try:
        status, stdout, stderr = _continue(
            retry, text, LaunchPaths.for_row(target.runtime_root, row)
        )
    except OSError as exc:
        return replace(failure, text=f"{failure.text} Waking it failed: {exc}.")
    answer = _answer(stdout, stderr, row.id)
    if answer is None:
        detail = (stderr.strip().splitlines() or [f"exit status {status}"])[-1]
        return Failed(
            "maybe_delivered",
            f"waking {row.id} gave no usable answer ({detail}); the message may have been "
            "delivered and was not resent",
            failure.receiver,
        )
    if answer.get("status") != "running":
        # Its own failed launch names the spawn; a refusal before one doesn't.
        if answer.get("spawn_id") is None and await _other_launch(target.runtime_root, row):
            return None
        return replace(failure, text=f"{failure.text} Waking it failed: {_why(answer)}.")
    wait_command = command_for_reader(
        f"meridian spawn wait {row.id}",
        project=None if row.id in retry.claimed else target.project_root,
    )
    note = (
        f"{row.id} had finished ({row.status}), so the message woke it in the background. "
        f"Wait for its answer:\n  {wait_command}"
    )
    warning = answer.get("warning")
    if isinstance(warning, str) and warning.strip():
        note = f"{note}\n{warning.strip()}"
    return Delivered(
        DeliveryKind.QUEUED, f"spawn {row.id}", note, failure.receiver, wait_command=wait_command
    )


__all__ = ["idle_policy", "may_wake", "wake_finished"]
