"""Wake a finished spawn with a message: ``spawn --continue`` in the background.

The command runs as the spawn's recorded owner, so the owner stays its parent and is owed the
result, and nothing about how the sender ends reaches the spawn. The sender's limits stay on
it: a message starts nothing its sender may not.
"""

from __future__ import annotations

import asyncio
import os
import sqlite3
import subprocess
import time
from dataclasses import replace
from pathlib import Path

from meridian.env_registry import env_toward_project
from meridian.lib.config.loader import load_config
from meridian.lib.core.caller_boundary import CallerBoundaryCheck, launcher_may_spawn
from meridian.lib.core.delivery import DeliveryKind
from meridian.lib.core.depth import (
    CALLER_MAX_DEPTH_ENV,
    DEPTH_ENV,
    current_meridian_depth,
    max_depth_reached,
)
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.permission_policy import build_permission_policy
from meridian.lib.core.process_start import starting_cwd, starting_env
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.bundle import project_effective_policy
from meridian.lib.harness.plugin_hosted import native_store
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.idle.delivery import row_session
from meridian.lib.idle.policy import IdlePolicyConfig, resolve_policy
from meridian.lib.machines.caller import (
    command_for_reader,
    machine_call_caller,
    max_depth_to_send,
)
from meridian.lib.message.result import Delivered, Failed, Retry
from meridian.lib.ops.locate import RunTarget
from meridian.lib.ops.runtime import resolve_project_authority
from meridian.lib.platform.python_module import module_argv
from meridian.lib.state.history_index import indexed_chat_record
from meridian.lib.state.launch_lock import lock_path, shared_try
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.session_identity import TERMINAL_OWNER_CHAT_ID
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_status import read_derived
from meridian.lib.state.spawn_tree import iter_ancestor_ids
from meridian.lib.utils.json_shapes import json_object, loads_json_object

WAKE_LAUNCH_ENV = "_MERIDIAN_WAKE_LAUNCH"
_OTHER_LAUNCH_TIMEOUT_SECONDS = 30.0
_OTHER_LAUNCH_POLL_SECONDS = 0.1


def idle_policy(target: RunTarget, harness: str | None) -> IdlePolicyConfig:
    """The idle settings of the receiver's own project."""

    project_root = target.project_root
    if project_root is None or not project_root.is_dir():
        project_root = resolve_project_authority().project_root
    return resolve_policy(harness or "", load_config(project_root))


def _context_tokens(target: RunTarget, row: SpawnRecord) -> int | None:
    """The size of *row*'s session, or None when it can't be told."""

    session_id, _ = row_session(target.runtime_root, row)
    reader = get_default_harness_registry().find_reader(row.harness)
    if session_id is None or reader is None:
        return None
    try:
        # A plugin-hosted harness's layout names its store; for any other, the chat records it.
        store = native_store(row.harness or "")
        if store is None:
            chat = indexed_chat_record(target.runtime_root, row.continue_chat_id)
            store = chat.native_store if chat is not None else None
        if store is None:
            return None
        native = reader.resolve_native_session_file(session_id=session_id, native_store=Path(store))
        if native is None:
            return None
        return reader.read_context_tokens(session_id=session_id, native=native)
    except (OSError, ValueError, RuntimeError, sqlite3.Error):
        return None


def spawn_refusal() -> str | None:
    """Why this session may not start a spawn, or ``None``."""

    if not launcher_may_spawn():
        return "this session may not start spawns"
    limit = int(max_depth_to_send())
    if max_depth_reached(current_meridian_depth(), limit):
        return f"this session is at the spawn depth limit ({limit})"
    return None


def continue_refusal(snapshot: LaunchPolicySnapshot | None) -> str | None:
    """Why this session may not continue a spawn launched with *snapshot*, or ``None``.

    ``--continue`` replays the spawn's own policy and takes no ``--sandbox``, so one that may
    do more than this session may hand on can't be continued from here at all.
    """

    if (refusal := spawn_refusal()) is not None:
        return refusal
    check = CallerBoundaryCheck.recorded(os.environ)
    if check.caller is None or snapshot is None or snapshot.execution_policy.network is None:
        return None
    policy = snapshot.execution_policy
    permissions = build_permission_policy(
        rules=snapshot.tool_rules,
        sandbox=policy.sandbox,
        network=snapshot.execution_policy.network,
        approval=policy.approval or "default",
    )
    harness = HarnessId(snapshot.harness)
    bounds = project_effective_policy(harness, permissions, native_config=policy.native_config)
    try:
        check.enforce_passthrough_args(snapshot.extra_args)
        check.enforce(
            bounds.widest, requested_sandbox=permissions.sandbox, harness=snapshot.harness
        )
    except ValueError:
        return "it runs with more access than this session may give a spawn"
    return None


def _cold_hold(target: RunTarget, row: SpawnRecord, policy: IdlePolicyConfig) -> str | None:
    """Why ``wake = "warm"`` holds a message to *row*, whose cache has expired, or ``None``."""

    if policy.min_warm_tokens == 0:
        size = "`min_warm_tokens` is 0, so messages are held whatever its size."
    else:
        tokens = _context_tokens(target, row)
        if policy.is_small(tokens):
            return None
        limit = f"`min_warm_tokens` ({policy.min_warm_tokens:,})"
        size = (
            f"Its context size is unknown, so {limit} doesn't let the message through."
            if tokens is None
            else f"Its context is {tokens:,} tokens, not under {limit}."
        )
    return f"{size} Add `--wake` to wake it anyway."


def held_reason(target: RunTarget, row: SpawnRecord, *, cache_expired: bool) -> str | None:
    """Why the ``wake`` setting keeps a message from reaching *row*, a finished spawn or an idle
    session, or ``None``."""

    if row.status == "cancelled":
        return "A message doesn't restart cancelled work unless you add `--wake`."
    policy = idle_policy(target, row.harness)
    match policy.wake:
        case "always":
            return None
        case "warm":
            return _cold_hold(target, row, policy) if cache_expired else None
        case "never":
            return (
                f'`wake = "never"` (under `[idle]` or `[harness.{row.harness}.idle]`) keeps a '
                "message from waking it unless you add `--wake`."
            )


def _owner_env(target: RunTarget, row: SpawnRecord) -> dict[str, str]:
    """The sender's environment with *row*'s owner in place of the sender.

    Only identity changes hands. What bounds the sender (its sandbox, whether it may spawn, its
    depth) stays. Its `max_depth` can come from its own project's config, which the command
    won't read, so it goes along as a value.
    """

    assert target.project_root is not None
    env = env_toward_project(starting_env(), target.project_root)
    env["_MERIDIAN_RUNTIME_DIR"] = str(target.runtime_root)
    if row.parent_id is not None:
        env["MERIDIAN_SPAWN_ID"] = row.parent_id
    if row.owner_chat_id is not None and row.owner_chat_id != TERMINAL_OWNER_CHAT_ID:
        env["MERIDIAN_CHAT_ID"] = row.owner_chat_id

    rows = {row.id: row}

    def parent_of(spawn_id: str) -> str | None:
        found = rows.get(spawn_id) or read_derived(target.runtime_root, spawn_id)
        if found is None:
            return None
        rows[spawn_id] = found
        return found.parent_id

    above = tuple(iter_ancestor_ids(row.id, parent_of))
    owner_depth = sum(id_ in rows and rows[id_].kind != "primary" for id_ in above)
    env[DEPTH_ENV] = str(max(current_meridian_depth(env), owner_depth))
    env[CALLER_MAX_DEPTH_ENV] = max_depth_to_send()
    return env


def _continue(target: RunTarget, row: SpawnRecord, text: str) -> tuple[int, str, str]:
    """Run the command and block on it: Codex's sandbox denies the socket write a worker
    thread wakes asyncio with, so ``asyncio.to_thread`` never returns there."""

    env = _owner_env(target, row)
    env[WAKE_LAUNCH_ENV] = str(LaunchPaths.for_row(target.runtime_root, row).dir.resolve())
    if config := os.environ.get("MERIDIAN_CONFIG"):
        env["MERIDIAN_CONFIG"] = str(Path(config).expanduser().absolute())
    # In a command another machine sent, the texts it carried are behind an inherited file.
    caller = machine_call_caller()
    carried = caller.carried_fd if caller is not None else None
    # Without one, `spawn list` would describe the spawn by this message.
    desc = [f"--desc={row.display_label}"] if row.display_label else []
    done = subprocess.run(
        module_argv(
            "meridian",
            *("-C", str(target.project_root), "spawn", "--continue", row.id, "--bg"),
            *(*desc, "--prompt-file", "-", "--json"),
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
    """Whether another launch took *row*'s place, once no process is deciding that.

    The launch lock is held by the runner that finished *row* until it has exited, and by a
    competing continuation before it publishes its row.
    """

    path = lock_path(runtime_root, row.id)
    deadline = time.monotonic() + _OTHER_LAUNCH_TIMEOUT_SECONDS
    while True:
        held = shared_try(path) is False
        current = read_derived(runtime_root, row.id)
        if current is None:
            return False
        if is_active_spawn_status(current.status) or current.launch_number != row.launch_number:
            return True
        if not held or time.monotonic() >= deadline:
            return False
        await asyncio.sleep(_OTHER_LAUNCH_POLL_SECONDS)


def _wake_failed(failure: Failed, retry: Retry, why: str) -> Failed:
    return replace(
        failure,
        text=f"{failure.text} Waking it failed: {why}.",
        retry=replace(retry, wake=None),
    )


def wait_for_answer(target: RunTarget, row: SpawnRecord, retry: Retry) -> str:
    """The command that waits for a woken spawn, as whoever reads the output runs it."""

    return command_for_reader(
        f"meridian spawn wait {row.id}",
        project=None if row.id in retry.claimed else target.project_root,
    )


def wait_note(wait_command: str) -> str:
    return f"To get its answer, wait for it before you finish:\n  {wait_command}"


async def wake_finished(
    failure: Failed, target: RunTarget, row: SpawnRecord, text: str
) -> Delivered | Failed | None:
    """Continue the finished *row* with *text*; ``None`` when another launch got there first,
    so the message goes to that one.

    Only a missing answer leaves the text's fate unknown: ``spawn --continue`` answers
    ``running`` once its worker has the text, and any other answer means it was not sent.
    """

    retry = failure.retry
    assert retry is not None
    if await _other_launch(target.runtime_root, row):
        return None
    try:
        status, stdout, stderr = _continue(target, row, text)
    except OSError as exc:
        return _wake_failed(failure, retry, str(exc))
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
        return _wake_failed(failure, retry, _why(answer))
    wait_command = wait_for_answer(target, row, retry)
    note = (
        f"{row.id} had finished ({row.status}), so the message woke it. {wait_note(wait_command)}"
    )
    warning = answer.get("warning")
    if isinstance(warning, str) and warning.strip():
        note = f"{note}\n{warning.strip()}"
    return Delivered(
        DeliveryKind.QUEUED,
        f"spawn {row.id}",
        note,
        failure.receiver,
        woken=True,
        wait_command=wait_command,
    )


__all__ = [
    "continue_refusal",
    "held_reason",
    "idle_policy",
    "spawn_refusal",
    "wait_for_answer",
    "wait_note",
    "wake_finished",
]
