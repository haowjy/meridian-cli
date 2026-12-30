"""Keep text that was definitively not sent as a private launch artifact."""

from __future__ import annotations

import shlex
import time
from dataclasses import replace
from pathlib import Path
from uuid import uuid4

from meridian.lib.core.caller_boundary import launcher_boundary
from meridian.lib.core.domain import is_active_spawn_status
from meridian.lib.core.process_start import starting_cwd, starting_env
from meridian.lib.core.refs import project_is_named
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.registry import get_default_harness_registry, get_process_ports
from meridian.lib.idle.deadline import cache_deadline, cache_ttl, launch_cache_env
from meridian.lib.machines.caller import command_for_reader, is_machine_call
from meridian.lib.message.result import Failed, Recovery, Retry, Search
from meridian.lib.message.wake import continue_refusal, idle_policy, spawn_refusal
from meridian.lib.ops.locate import RunTarget
from meridian.lib.ops.reference import ResolvedSessionReference, resolve_session_reference
from meridian.lib.ops.runtime import resolve_project_authority
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.platform.locking import lock_file
from meridian.lib.state.caller import caller_identity, caller_project_root, same_runtime_root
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


def _continuable(target: RunTarget, row: SpawnRecord) -> ResolvedSessionReference | None:
    """The session ``--continue`` would resume, when it can."""

    project = target.project_root
    if project is None or not project.is_dir():
        return None
    try:
        source = resolve_session_reference(project, row.id, runtime_root=target.runtime_root)
        if target.chat_id is not None and target.chat_id != source.source_chat_id:
            return None
        session_id = source.authoritative_harness_session_id
        store = source.source_native_store
        if session_id is None or store is None:
            return None
        if source.source_execution_cwd and not Path(source.source_execution_cwd).is_dir():
            return None
        if source.source_chat_id and chat_owner_spawn(
            target.runtime_root, source.source_chat_id
        ) not in (None, row.id):
            return None
        reader = get_default_harness_registry().find_reader(source.harness)
        if reader is None:
            return None
        candidate = reader.resolve_native_session_file(
            session_id=session_id, native_store=Path(store)
        )
        return source if candidate is not None and candidate.is_file() else None
    except (ValueError, OSError):
        return None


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
        if ref is not None and ref in claimed:
            named = f"{machine}/{ref}" if machine is not None else ref
            return command_for_reader(shlex.join([named if a == ref else a for a in argv]))
        return command_for_reader(shlex.join(argv), project=project, machine=machine)

    claimed = {*retry.claimed, *(s.chat_id for s in retry.successors if s.claimed)}
    prompt_file = ["--prompt-file", str(path)] if path is not None else []
    prompt = prompt_file or ["--prompt", "<message>"]
    text = prompt_file or ["<message>"]
    saved = str(path) if path is not None else None

    def message(ref: str, *flags: str) -> str:
        return command(["meridian", "message", ref, *flags, *text], ref)

    route = ["--from", retry.source] if retry.source else []
    if machine is not None:
        route += ["--task-dir", "."]
    if retry.agent is not None:
        route += ["--agent", retry.agent]
    boundary = launcher_boundary()
    if boundary is not None and boundary.is_floored:
        # Without it the new spawn asks for more than this session may give.
        route += ["--sandbox", boundary.sandbox]
    fresh = command(["meridian", "spawn", *route, *prompt])
    resume = None
    if retry.resume is not None:
        launch = ["meridian"] if retry.primary else ["meridian", "spawn"]
        resume = command([*launch, "--continue", retry.resume, *prompt], retry.resume)
    may_spawn = spawn_refusal() is None
    refused = frozenset(
        offered
        for offered, allowed in (
            (fresh, may_spawn),
            (resume, may_spawn and not retry.resume_refused),
        )
        if offered is not None and not allowed
    )
    if retry.resend is not None:
        return Recovery(saved, message(retry.resend), alternative=resume, refused=refused)
    wake = message(retry.wake, "--wake") if retry.wake is not None else None
    # Resuming a session whose work is already running elsewhere would put two on it.
    carried_on = any(entry.live for entry in retry.successors)
    if resume is not None and not retry.cache_expired and not carried_on:
        # A sender that may start a spawn but not continue this one still has a use for the text.
        own = Recovery(saved, resume, wake, alternative=fresh if retry.resume_refused else None)
    else:
        own = Recovery(saved, fresh, wake, alternative=resume)
    own = replace(
        own,
        refused=refused,
        successors=tuple(
            entry.model_copy(update={"command": message(entry.chat_id)}) if entry.live else entry
            for entry in retry.successors
        ),
    )
    if own.redirect is None:
        return own
    # The addressed session's own command is now the other way, as the sender may run it.
    offers = [c for c in (own.command, own.alternative) if c is not None and c not in refused]
    return replace(own, command=own.redirect, alternative=offers[0] if offers else own.command)


def _provider(source: ResolvedSessionReference, row: SpawnRecord) -> str | None:
    """The provider in ``provider/model``, as OpenCode and Pi name their models."""

    snapshot = source.source_launch_policy_snapshot
    model = (snapshot.model_selection_harness_model_id if snapshot else None) or row.model
    provider, slash, _ = (model or "").partition("/")
    return provider if slash else None


def _cache_expired(target: RunTarget, row: SpawnRecord, source: ResolvedSessionReference) -> bool:
    """Whether a finished row's prompt cache has cooled since it finished.

    A row with no known end counts as cooled: nothing says the cache is still there.
    """

    session_id = source.authoritative_harness_session_id
    finished = iso_timestamp_to_epoch(row.terminal.finished_at if row.terminal else None)
    if finished is None or not row.harness or session_id is None:
        return True
    detect_ttl = get_process_ports(HarnessId(row.harness)).detect_ttl
    detected = None
    if detect_ttl is not None:
        detected = detect_ttl(
            session_id=session_id,
            native_store=Path(source.source_native_store) if source.source_native_store else None,
            provider=_provider(source, row),
            env={},
            launch_env=launch_cache_env(LaunchPaths.for_row(target.runtime_root, row)),
        )
    ttl = cache_ttl(idle_policy(target, row.harness).ttl_seconds, detected)
    deadline = cache_deadline(row.harness, finished, ttl)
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
    source_session = None
    if row is not None and not (cold or no_route) and not is_active_spawn_status(row.status):
        source_session = _continuable(target, row)
    # A row that still says running refuses `--continue` until its runner exits.
    # For `no_route`, the advice tells the sender to end it first.
    if no_route and row is not None:
        resume: str | None = (target.chat_id or row.id) if primary else row.id
    else:
        resume = row.id if row is not None and source_session is not None else None
    cache_expired = (
        row is not None
        and source_session is not None
        and _cache_expired(target, row, source_session)
    )
    # A primary is a person's session: only they reopen it.
    wakes = source_session is not None and row is not None and row.kind != "primary"
    refusal = (
        continue_refusal(source_session.source_launch_policy_snapshot)
        if source_session is not None
        else None
    )
    if refusal is not None:
        if wakes:
            failure = replace(
                failure,
                text=f"{failure.text} It can't be woken from here: {refusal}. Ask the session that "
                "started this one.",
            )
        wakes = False
    if cache_expired and refusal is None:
        failure = replace(
            failure,
            text=f"{failure.text} Its prompt cache has expired: `--continue` re-reads the whole "
            "conversation.",
        )
    wake = None
    if row is not None and (cold or wakes):
        wake = (target.chat_id or row.id) if cold else row.id
    return replace(
        failure,
        retry=Retry(
            source=source,
            resume=resume,
            resume_refused=refusal is not None,
            project=str(project)
            if project is not None and (remote or project_is_named())
            else None,
            wake=wake,
            resend=resend,
            primary=primary,
            cache_expired=cache_expired,
            claimed=tuple(
                dict.fromkeys(
                    ref
                    for ref in (resume, wake, resend)
                    if ref is not None
                    and (claim := claim_root(ref)) is not None
                    and same_runtime_root(claim, target.runtime_root)
                )
            ),
        ),
    )


def recover_for_sender(
    failure: Failed, text: str, *, machine: str | None, prompt_path: Path | None
) -> Failed:
    retry = failure.retry
    search = failure.search
    candidates = search.matches if search is not None and search.chosen is None else ()
    if retry is None and not candidates:
        return failure
    try:
        path = _write_sender(text, prompt_path)
    except (OSError, ValueError, PublishedArtifactUnavailable):
        path = None
        failure = replace(failure, text=f"{failure.text} The message could not be saved.")
    if retry is not None:
        return replace(failure, recovery=_render(retry, path, machine), retry=None)
    assert search is not None
    return _render_choice(failure, search, path)


def _render_choice(failure: Failed, search: Search, path: Path | None) -> Failed:
    """The command that sends to each session the search found, for the sender to pick from."""

    body = f"--prompt-file {shlex.quote(str(path))}" if path is not None else '"<message>"'

    def message(address: str) -> str:
        return command_for_reader(f"meridian message {address} {body}")

    matches = tuple(replace(match, command=message(match.address)) for match in search.matches)
    only = matches[0].address if len(matches) == 1 else "<address>"
    return replace(
        failure,
        search=replace(search, matches=matches),
        recovery=Recovery(str(path) if path is not None else None, message(only)),
    )
