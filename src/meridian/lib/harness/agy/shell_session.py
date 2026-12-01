"""Recover the plugin's held session from an Antigravity shell's native ID."""

from collections.abc import Mapping
from pathlib import Path

from meridian.lib.core.types import SpawnId


def resolve(
    environ: Mapping[str, str], project_root: Path | None
) -> tuple[SpawnId, str, Path] | None:
    conversation = environ.get("ANTIGRAVITY_CONVERSATION_ID", "").strip()
    if not conversation:
        return None

    from meridian.lib.harness.agy.state import is_safe_id

    if not is_safe_id(conversation):
        return None

    from meridian.lib.config.project_root import resolve_project_root_resolution
    from meridian.lib.harness.agy.state import (
        conversation_present,
        process_dirs,
        read_json,
        row_path,
    )
    from meridian.lib.state.caller import same_runtime_root
    from meridian.lib.state.project_identity import is_same_project
    from meridian.lib.state.runtime_root import environment_runtime_root
    from meridian.lib.state.session_store import chat_record
    from meridian.lib.state.spawn.repository import SpawnStateQuarantined
    from meridian.lib.state.spawn_status import read_derived

    root = project_root or resolve_project_root_resolution().project_root
    runtime = environment_runtime_root(root, environ)
    if runtime is None:
        return None

    try:
        bindings: set[tuple[SpawnId, str]] = set()
        for proc, alive in process_dirs():
            if not alive:
                continue
            held = read_json(row_path(proc, conversation))
            if held is None:
                continue
            held_project, held_runtime = held.get("project_root"), held.get("runtime_root")
            spawn_id, chat_id = held.get("spawn_id"), held.get("chat_id")
            if (
                not isinstance(held_project, str)
                or not isinstance(held_runtime, str)
                or not isinstance(spawn_id, str)
                or not isinstance(chat_id, str)
                or not is_safe_id(spawn_id)
                or not is_safe_id(chat_id)
                or not same_runtime_root(Path(held_runtime), runtime)
                or not (Path(held_project) == root or is_same_project(Path(held_project), root))
                or not conversation_present(conversation)
            ):
                continue
            spawn = read_derived(runtime, spawn_id)
            if (
                spawn is not None
                and spawn.status == "running"
                and spawn.harness == "agy"
                and spawn.kind == "primary"
                and spawn.continue_chat_id == chat_id
                and spawn.harness_session_id == conversation
            ):
                chat = chat_record(runtime, chat_id)
                if (
                    chat is not None
                    and chat.harness == "agy"
                    and chat.harness_session_id == conversation
                    and chat.spawn_id == spawn_id
                    and chat.stopped_at is None
                ):
                    bindings.add((SpawnId(spawn_id), chat_id))
    except (PermissionError, SpawnStateQuarantined):
        return None
    if len(bindings) != 1:
        return None
    ((spawn_id, chat_id),) = bindings
    return spawn_id, chat_id, root
