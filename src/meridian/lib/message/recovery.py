"""Keep text that was definitively not sent as a private launch artifact."""

from __future__ import annotations

import shlex
import time
from dataclasses import replace
from pathlib import Path
from uuid import uuid4

from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.process_start import starting_cwd, starting_env
from meridian.lib.core.refs import project_is_named
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.idle.deadline import cache_deadline
from meridian.lib.idle.delivery import row_session
from meridian.lib.machines.caller import command_for_reader, is_machine_call
from meridian.lib.message.result import Failed, Recovery, Retry
from meridian.lib.ops.locate import RunTarget
from meridian.lib.ops.reference import resolve_session_reference
from meridian.lib.ops.runtime import resolve_project_authority
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.locking import lock_file
from meridian.lib.state.caller import caller_identity, caller_project_root
from meridian.lib.state.idle_store import IdleStore
from meridian.lib.state.machine_ids import claim_root
from meridian.lib.state.paths import (
    UNSENT_MESSAGES_DIRNAME,
    LaunchPaths,
    resolve_project_runtime_root_for_write,
)
from meridian.lib.state.session_identity import chat_owner_spawn
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_aggregate import (
    PublishedArtifactUnavailable,
    published_artifact_lock,
)
from meridian.lib.state.spawn_status import read_derived
from meridian.lib.state.timestamps import iso_timestamp_to_epoch
from meridian.lib.state.user_paths import get_user_home, project_lifetime_lock_path


def _can_continue(target: RunTarget, row: SpawnRecord) -> bool:
    project = target.project_root
    if project is None or not project.is_dir():
        return False
    try:
        source = resolve_session_reference(project, row.id, runtime_root=target.runtime_root)
        if target.chat_id is not None and target.chat_id != source.source_chat_id:
            return False
        session_id = source.authoritative_harness_session_id
        store = source.source_native_store
        if session_id is None or store is None:
            return False
        if source.source_execution_cwd and not Path(source.source_execution_cwd).is_dir():
            return False
        if source.source_chat_id and chat_owner_spawn(
            target.runtime_root, source.source_chat_id
        ) not in (None, row.id):
            return False
        reader = get_default_harness_registry().find_reader(source.harness)
        if reader is None:
            return False
        candidate = reader.resolve_native_session_file(
            session_id=session_id, native_store=Path(store)
        )
        return candidate is not None and candidate.is_file()
    except (ValueError, OSError):
        return False


def _write_unsent(directory: Path, text: str, prompt_path: Path | None) -> Path:
    directory = directory.resolve()
    if directory.name != UNSENT_MESSAGES_DIRNAME or not directory.is_relative_to(
        (get_user_home() / "projects").resolve()
    ):
        raise ValueError("Unsent messages must stay in Meridian's project state")
    if prompt_path is not None:
        source = prompt_path.resolve()
        if source.parent == directory and source.is_file():
            return source
    path = directory / f"{uuid4().hex}.md"
    directory.mkdir(parents=True, mode=0o700, exist_ok=True)
    atomic_write_text(path, text, permissions=PRIVATE_FILE_MODE)
    return path


def _write_launch(launch: LaunchPaths, text: str, prompt_path: Path | None) -> Path:
    with published_artifact_lock(launch.runtime_root, launch.spawn_id):
        return _write_unsent(launch.unsent_messages, text, prompt_path)


def _write_sender(text: str, prompt_path: Path | None) -> Path:
    # A local -C may already have changed cwd and dropped the sending session's environment.
    env = starting_env()
    caller = caller_identity(env)
    if caller is not None:
        row = read_derived(caller.runtime_root, caller.spawn_id)
        if row is not None:
            return _write_launch(LaunchPaths.for_row(caller.runtime_root, row), text, prompt_path)
    project = resolve_project_authority(caller_project_root(env) or starting_cwd())
    if project.project_id is None:
        raise ValueError("The sender's project has no state identity")
    root = resolve_project_runtime_root_for_write(project.project_root)
    with lock_file(project_lifetime_lock_path(root), mode="shared", read_only_existing=True):
        return _write_unsent(root / UNSENT_MESSAGES_DIRNAME, text, prompt_path)


def _render(retry: Retry, path: Path | None, machine: str | None = None) -> Recovery:
    project = Path(retry.project) if retry.project else None

    def command(argv: list[str], ref: str | None = None) -> str:
        # A machine-wide ID names its own project, and with its machine in front, its machine.
        # `--from` keeps --machine and -C: they start the new spawn in the source's project,
        # where its bare ID resolves.
        if ref is not None and ref in retry.claimed:
            named = f"{machine}/{ref}" if machine is not None else ref
            return command_for_reader(shlex.join([named if a == ref else a for a in argv]))
        return command_for_reader(shlex.join(argv), project=project, machine=machine)

    prompt_file = ["--prompt-file", str(path)] if path is not None else []
    prompt = prompt_file or ["--prompt", "<message>"]
    text = prompt_file or ["<message>"]
    saved = str(path) if path is not None else None
    if retry.resend is not None:
        resend = command(["meridian", "message", retry.resend, *text], retry.resend)
        alternative = None
        if retry.resume is not None:
            continue_cmd = (
                ["meridian", "--continue", retry.resume, *prompt]
                if retry.primary
                else ["meridian", "spawn", "--continue", retry.resume, *prompt]
            )
            alternative = command(continue_cmd, retry.resume)
        return Recovery(saved, resend, alternative=alternative)
    route = ["--from", retry.source] if retry.source else []
    if machine is not None:
        route += ["--task-dir", "."]
    fresh = command(["meridian", "spawn", *route, *prompt])
    if retry.resume:
        resume = command(["meridian", "spawn", "--continue", retry.resume, *prompt], retry.resume)
        if retry.cache_expired:
            return Recovery(saved, fresh, alternative=resume)
        return Recovery(saved, resume)
    if retry.moved_to is not None:
        # The running session the sender meant is in its new chat; `--from` starts another.
        message = command(["meridian", "message", retry.moved_to, *text], retry.moved_to)
        return Recovery(saved, message, alternative=fresh)
    wake = None
    if retry.wake is not None:
        wake = command(["meridian", "message", retry.wake, "--wake", *text], retry.wake)
    return Recovery(saved, fresh, wake)


def _cache_expired(runtime_root: Path, row: SpawnRecord) -> bool:
    """Whether a finished row's prompt cache has cooled since ``finished_at``.

    The rule that holds a running session as ``cold``: ``cache_deadline`` with the TTL its
    idle sensor recorded, and a harness with no deadline never expires.
    """

    finished = iso_timestamp_to_epoch(row.terminal.finished_at if row.terminal else None)
    if finished is None or not row.harness:
        return False
    session_id, _ = row_session(runtime_root, row)
    try:
        state = IdleStore().read(row.harness, session_id) if session_id else None
    except ValueError:  # a session id the store refuses as a filename
        state = None
    deadline = cache_deadline(row.harness, finished, state)
    return deadline is not None and deadline[0] <= time.time()


def plan_retry(failure: Failed, target: RunTarget, row: SpawnRecord | None) -> Failed:
    cold = failure.kind == "cold"
    no_route = failure.kind == "no_route"
    # A moved chat must not be resumed by its former run's ID, which now names a
    # different conversation. Start from the requested chat instead.
    source = (
        ((failure.receiver.chat_id if cold else target.chat_id) or row.id)
        if row is not None
        else None
    )
    remote = is_machine_call()
    project = target.project_root
    if remote and (project is None or not project.is_dir()):
        project = resolve_project_authority().project_root
    primary = no_route and row is not None and row.kind == "primary"
    resend = (target.chat_id or row.id) if no_route and row is not None else None
    # A row that still says running refuses `--continue` until its runner exits.
    # For `no_route`, the advice tells the sender to end it first.
    if no_route and row is not None:
        resume: str | None = (target.chat_id or row.id) if primary else row.id
    elif (
        row is not None
        and not cold
        and not is_active_spawn_status(row.status)
        and _can_continue(target, row)
    ):
        resume = row.id
    else:
        resume = None
    cache_expired = (
        not no_route
        and resume is not None
        and row is not None
        and _cache_expired(target.runtime_root, row)
    )
    if cache_expired:
        failure = replace(
            failure,
            text=f"{failure.text} Its prompt cache has expired: `--continue` re-reads the whole "
            "conversation.",
        )
    wake = (target.chat_id or row.id) if cold and row is not None else None
    # Still running, but no longer in the chat the sender named: it ran `/clear`.
    moved_to = (
        row.current_chat_id
        if row is not None
        and not cold
        and not no_route
        and is_active_spawn_status(row.status)
        and not target.is_live(row)
        else None
    )
    return replace(
        failure,
        retry=Retry(
            source=source,
            resume=resume,
            project=str(project)
            if project is not None and (remote or project_is_named())
            else None,
            wake=wake,
            moved_to=moved_to,
            resend=resend,
            primary=primary,
            cache_expired=cache_expired,
            claimed=tuple(
                dict.fromkeys(
                    ref
                    for ref in (resume, wake, moved_to, resend)
                    if ref is not None and claim_root(ref) is not None
                )
            ),
        ),
    )


def recover_for_sender(
    failure: Failed, text: str, *, machine: str | None, prompt_path: Path | None
) -> Failed:
    retry = failure.retry
    if retry is None:
        return failure
    try:
        path = _write_sender(text, prompt_path)
    except (OSError, ValueError, PublishedArtifactUnavailable):
        return replace(
            failure,
            text=f"{failure.text} The message could not be saved.",
            recovery=_render(retry, None, machine),
            retry=None,
        )
    return replace(failure, recovery=_render(retry, path, machine), retry=None)
