"""Keep text that was definitively not sent as a private launch artifact."""

from __future__ import annotations

import shlex
from pathlib import Path
from uuid import uuid4

from meridian.lib.core.refs import project_is_named
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.machines.caller import is_machine_call, machine_label
from meridian.lib.message.result import Failed, Recovery
from meridian.lib.ops.locate import RunTarget
from meridian.lib.ops.reference import resolve_session_reference
from meridian.lib.platform.atomic import PRIVATE_FILE_MODE, atomic_write_text
from meridian.lib.state.paths import LaunchPaths
from meridian.lib.state.session_identity import chat_owner_spawn
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.spawn_aggregate import (
    PublishedArtifactUnavailable,
    published_artifact_lock,
)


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


def save_unsent(
    failure: Failed,
    target: RunTarget,
    row: SpawnRecord,
    text: str,
) -> Failed:
    """Save before printing a command; a failed write must not change the delivery outcome."""

    launch = LaunchPaths.for_row(target.runtime_root, row)
    directory = launch.unsent_messages.absolute()
    path = directory / f"{uuid4().hex}.md"
    try:
        with published_artifact_lock(target.runtime_root, target.spawn_id):
            directory.mkdir(mode=0o700, exist_ok=True)
            atomic_write_text(path, text, permissions=PRIVATE_FILE_MODE)
    except (OSError, PublishedArtifactUnavailable):
        return Failed(
            failure.kind, f"{failure.text} The message could not be saved.", failure.receiver
        )

    cold = failure.kind == "cold"
    remote = is_machine_call()
    scope = []
    if (
        target.project_root is not None
        and target.project_root.is_dir()
        and (remote or project_is_named())
    ):
        scope = ["-C", str(target.project_root)]
    # A moved chat must not be resumed by its former run's ID, which now names a
    # different conversation. Start from the requested chat instead.
    source = (failure.receiver.chat_id if cold else target.chat_id) or row.id
    route = (
        ["--continue", row.id] if not cold and _can_continue(target, row) else ["--from", source]
    )
    command = shlex.join(["meridian", "spawn", *route, "--prompt-file", str(path), *scope])
    wake_command = None
    if cold:
        wake_command = (
            shlex.join(["meridian", "message", target.chat_id or row.id, "-", "--wake", *scope])
            + f" < {shlex.quote(str(path))}"
        )
    where = f" on {machine_label()}" if remote else ""
    return Failed(
        failure.kind,
        f"{failure.text} Use the saved text{where}:",
        failure.receiver,
        Recovery(str(path), command, wake_command),
    )
