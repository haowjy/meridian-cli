import re
from pathlib import Path
from typing import Final, get_args

from pydantic import BaseModel, TypeAdapter, ValidationError

from meridian.lib.core.context_ref import (
    ContextRef,
    SessionContextRef,
    SpawnContextRef,
)
from meridian.lib.core.refs import (
    RefNotFound,
    is_chat_id,
    is_project_id_form,
    is_spawn_id,
    parse_ref,
)
from meridian.lib.inbox.fields import visible
from meridian.lib.machines.ask import ask_machine
from meridian.lib.machines.caller import WorkEntry, machine_call_caller, machine_label
from meridian.lib.machines.resolve import MachineError, other_machine
from meridian.lib.ops.locate import Located, SpawnHit, Untracked, chat_spawn, locate
from meridian.lib.ops.runtime import resolve_runtime_root_for_read
from meridian.lib.ops.session_target import untracked_target
from meridian.lib.ops.work_attachment import resolve_active_work_id
from meridian.lib.state import session_store, spawn_store, work_store
from meridian.lib.state.caller import same_runtime_root
from meridian.lib.state.native_identity import NativeSessionUnavailable
from meridian.lib.state.paths import LaunchPaths, resolve_project_paths
from meridian.lib.state.project_identity import resolve_project_identity, state_id
from meridian.lib.state.saved_machines import SavedMachine
from meridian.lib.state.spawn.model import SpawnRecord
from meridian.lib.state.work_state import is_work_slug
from meridian.plugin_api.types import SpawnKind

from .query import read_report, read_spawn_row

_WINDOWS_DRIVE_PATH_RE = re.compile(r"^[A-Za-z]:[\\/]")
_CONTEXT_REF: Final = TypeAdapter[ContextRef](ContextRef)
_CONTEXT_READ: Final = ("spawn", "context")
"""The read that resolves a ``--from`` source on its own machine, for one on another."""


class ContextReadError(ValueError):
    def __init__(self, text: str, kind: str) -> None:
        super().__init__(text)
        self.kind = kind


class OwnSessionRef(ValueError):
    def __init__(self, ref: str, machine: str) -> None:
        self.offer_advice = (
            f"`{ref}` is your own session on {machine}. For the session here, write "
            f"`{machine_label()}/{ref}`. To offer to your own session, run the offer on "
            "the machine holding the message, without forwarding the command."
        )
        super().__init__(
            f"`{ref}` is your own session on {machine}; write "
            f"`{machine}/{ref}`, or `{machine_label()}/{ref}` for the one here."
        )


def _is_machine_ref(value: str) -> bool:
    try:
        return parse_ref(value).kind == "machine"
    except ValueError:
        return False


def _is_filesystem_path_ref(value: str) -> bool:

    normalized = value.strip()
    if not normalized or normalized.startswith("@") or _is_machine_ref(normalized):
        return False
    if normalized.startswith(("./", "../", "/", "~")):
        return True
    if "\\" in normalized:
        return True
    if "/" in normalized:
        return True
    return bool(_WINDOWS_DRIVE_PATH_RE.match(normalized))


def _reject_filesystem_path_context_ref(value: str) -> None:
    if not _is_filesystem_path_ref(value):
        return
    raise ValueError(
        f"--from does not accept filesystem paths ({value!r}). "
        "Use a spawn id (p123), chat id (c123), `<machine>/<id>`, or harness session id. "
        "To include file contents in the prompt, use --file/-f instead."
    )


def _load_report_text(runtime_root: Path, row: SpawnRecord) -> str | None:
    return read_report(LaunchPaths.for_row(runtime_root, row))


def resolve_context_ref(project_root: Path, ref: str, *, label: str = "--from") -> ContextRef:
    """Resolve one --from value to concrete prior context payload.

    A spawn ref (or selector) names that spawn's report; a chat ref, a primary's
    spawn ref or a native ID names that chat's session, with the report of the spawn
    that ran it when it has one. A native ID with no record names the harness's own
    session, when its transcript can be read here. ``<machine>/<id>`` for another
    machine is resolved there, by ``meridian spawn context``.
    """

    found, _, _ = _resolve_context(project_root, ref, label=label)
    return found


def _resolve_context(
    project_root: Path, ref: str, *, label: str = "--from"
) -> tuple[ContextRef, Path | None, Located | None]:
    normalized = ref.strip()
    if not normalized:
        raise ValueError("context reference is required")

    _reject_filesystem_path_context_ref(normalized)
    caller = machine_call_caller()
    parsed = parse_ref(normalized)
    if (
        caller is not None
        and parsed.kind != "machine"
        and normalized in (caller.spawn_id, caller.reply_id)
    ):
        raise OwnSessionRef(normalized, caller.machine)
    try:
        machine = other_machine([normalized], option_machine=None)
    except MachineError as exc:
        raise ContextReadError(visible(exc.text), exc.kind) from exc
    if machine is not None:
        return (
            _remote_context_ref(machine, parse_ref(normalized).value, project_root, label=label),
            None,
            None,
        )

    located = locate(project_root, normalized)
    if isinstance(located, Untracked):
        return _untracked_context_ref(project_root, located.native_id), None, None
    root = located.runtime_root
    same_project, source_checkout = _resolve_source_checkout(project_root, located)
    if isinstance(located, SpawnHit):
        row = read_spawn_row(project_root, located.spawn.id, runtime_root=root)
        if row is None:
            raise RefNotFound(located.spawn.id, "spawn")
        if row.kind != "primary" or not row.continue_chat_id:
            return (
                _spawn_context_ref(row, source_checkout, root, same_project=same_project),
                source_checkout,
                located,
            )
        # A primary's spawn is its conversation: show the session form, built from the
        # row the caller named so its status, report and ID stay theirs.
        chat_hit = locate(project_root, row.continue_chat_id, runtime_root=root)
        if isinstance(chat_hit, SpawnHit | Untracked):
            return (
                _spawn_context_ref(row, source_checkout, root, same_project=same_project),
                source_checkout,
                located,
            )
        return (
            _session_context_ref(
                row, chat_hit.chat, source_checkout, root, same_project=same_project
            ),
            source_checkout,
            located,
        )

    chat = located.chat
    owner = chat_spawn(located)
    owner_row = spawn_store.get_spawn(root, owner) if owner is not None else None
    if owner_row is not None:
        return (
            _session_context_ref(owner_row, chat, source_checkout, root, same_project=same_project),
            source_checkout,
            located,
        )
    if not (chat.harness_session_id or "").strip():
        raise ValueError(
            f"Session '{chat.chat_id}' exists but no transcript is available yet "
            "(no harness session id recorded)."
        )
    return (
        _session_context_ref_from_record(chat, source_checkout, same_project=same_project),
        source_checkout,
        located,
    )


def _remote_context_ref(
    machine: SavedMachine, ref_id: str, project_root: Path, *, label: str
) -> ContextRef:
    """What ``--from`` shows for *ref_id* on *machine*, resolved there: its report, its session
    pointer and the steps to catch up, never its transcript."""

    shown = f"{machine.name}/{ref_id}"
    try:
        answer = ask_machine(machine, [*_CONTEXT_READ, ref_id])
    except MachineError as exc:
        # Its own "not found" hints at `--machine` and `-C`, and "too large" at `--limit`,
        # none of which `--from` can pass.
        if exc.kind == "not_found":
            why = f"{machine.name} has no session `{ref_id}`"
        elif exc.kind == "too_large":
            why = (
                f"what {machine.name} sends for it is over the size limit, likely a very large "
                f"report: read it with `meridian spawn show {shown}` instead"
            )
        else:
            why = exc.text
        raise ContextReadError(visible(f"{label} {shown}: {why}"), exc.kind) from exc
    unreadable = f"{label} {shown}: {machine.name} sent an answer this build can't read"
    try:
        found = _CONTEXT_REF.validate_python(answer)
    except ValidationError as exc:
        raise ValueError(unreadable) from exc
    # The IDs go into commands the block names: only ID-shaped text is used. The other
    # fields are rendered as one line each (`core/context_ref.py`).
    if found.ref_kind == "session":
        if found.chat_id is None:
            raise ValueError(unreadable)
        ids = (found.chat_id, found.primary_spawn_id)
    else:
        ids = (found.spawn_id, found.chat_id)
    if not all(value is None or is_chat_id(value) or is_spawn_id(value) for value in ids):
        raise ValueError(unreadable)
    if found.kind is not None and found.kind not in get_args(SpawnKind):
        raise ValueError(unreadable)
    if found.project_id is not None and not is_project_id_form(found.project_id):
        raise ValueError(unreadable)
    # Its work item is looked up here by name, and named in a command.
    if found.work_id is not None and not is_work_slug(found.work_id):
        raise ValueError(unreadable)
    if found.work_id is not None:
        try:
            WorkEntry.parse(
                {
                    "work": found.work_id,
                    "project": found.project_id,
                    "root": found.work_root,
                    "commit": found.work_commit,
                    "failure": found.work_failure,
                }
            )
        except ValueError as exc:
            raise ValueError(unreadable) from exc
    settings = found.launch_settings
    return found.model_copy(
        update={
            **_visible_strings(found),
            "machine": machine.name,
            "same_project": False,
            "work_here": False,
            "work_dir": None,
            "launch_settings": settings.model_copy(update=_visible_strings(settings))
            if settings is not None
            else None,
        }
    )


def _visible_strings(model: BaseModel) -> dict[str, str]:
    """Another machine's text fields made fit to print here."""
    return {
        key: visible(value) for key, value in model.model_dump().items() if isinstance(value, str)
    }


def _resolve_source_checkout(project_root: Path, located: Located) -> tuple[bool, Path | None]:
    launching_runtime_root = resolve_runtime_root_for_read(project_root)
    same_project = launching_runtime_root is not None and same_runtime_root(
        located.runtime_root, launching_runtime_root
    )
    candidate = (
        located.project_root
        if located.project_root is not None
        else (project_root if same_project else None)
    )
    if candidate is None or not candidate.is_dir():
        return same_project, None
    # A recorded checkout path is only a hint: verify that the project at that path
    # still resolves to the located runtime root before reading its identity or work store.
    checkout_runtime_root = resolve_runtime_root_for_read(candidate)
    if checkout_runtime_root is None or not same_runtime_root(
        checkout_runtime_root, located.runtime_root
    ):
        return same_project, None
    return same_project, candidate


def _source_project_id(source_checkout: Path | None) -> str | None:
    if source_checkout is None:
        return None
    return state_id(resolve_project_identity(source_checkout))


def context_for_machine(project_root: Path, ref: str) -> ContextRef:
    """Add the work proof and explicit launch settings only to the answer another machine reads."""
    from meridian.lib.launch.inherit import source_launch_settings
    from meridian.lib.ops.reference import reference_from_located
    from meridian.lib.ops.work_join import work_entry

    found, source_checkout, located = _resolve_context(project_root, ref)
    updates: dict[str, object] = {"work_dir": None}
    if located is not None:
        # Settings travel without their provenance; the caller keeps them only for its project.
        resolved = reference_from_located(located, project_root, ref=ref, launching="from")
        updates["launch_settings"] = source_launch_settings(resolved)
    if found.work_id is not None and source_checkout is not None:
        entry, synced = work_entry(source_checkout, found.work_id)
        updates.update(
            {
                "work_root": entry.root,
                "work_commit": entry.commit,
                "work_synced": synced,
                "work_failure": entry.failure,
            }
        )
    return found.model_copy(update=updates)


def _resolve_source_work(
    source_checkout: Path | None, work_id: str | None
) -> tuple[str | None, str | None]:
    if source_checkout is None or work_id is None:
        return None, None
    found = work_store.get_work_item_with_dir(
        resolve_project_paths(source_checkout).root_dir, work_id
    )
    if found is None:
        return None, None
    item, existing_dir = found
    goal = (item.goal or item.description or "").strip() or None
    return goal, existing_dir.as_posix()


def _spawn_context_ref(
    row: SpawnRecord,
    source_checkout: Path | None,
    runtime_root: Path,
    *,
    same_project: bool,
) -> SpawnContextRef:
    work_id = (row.work_id or "").strip() or None
    if work_id is None and row.continue_chat_id:
        if source_checkout is not None:
            work_id = resolve_active_work_id(
                source_checkout, runtime_root, chat_id=row.continue_chat_id
            )
        else:
            chat_rec = session_store.chat_record(runtime_root, row.continue_chat_id)
            work_id = (
                (chat_rec.active_work_id or "").strip() or None if chat_rec is not None else None
            )
    work_goal, work_dir = _resolve_source_work(source_checkout, work_id)
    return SpawnContextRef(
        project_id=_source_project_id(source_checkout),
        same_project=same_project,
        kind=row.kind,
        spawn_id=row.id,
        status=row.status,
        agent=row.agent or "",
        desc=row.desc or "",
        model=row.model or "",
        harness=row.harness or "",
        report_text=_load_report_text(runtime_root, row),
        harness_session_id=row.harness_session_id,
        chat_id=row.continue_chat_id,
        history_id=row.history_id,
        work_id=work_id,
        work_goal=work_goal,
        work_dir=work_dir,
        work_here=bool(same_project and work_dir is not None),
        task_cwd=(row.task_cwd or "").strip() or None,
    )


def _session_context_ref(
    primary_row: SpawnRecord,
    record: session_store.SessionRecord,
    source_checkout: Path | None,
    runtime_root: Path,
    *,
    same_project: bool,
) -> SessionContextRef:
    """Name the session ``record`` as its owner ran it: a chat ID names its own session."""

    if source_checkout is not None:
        work_id = resolve_active_work_id(source_checkout, runtime_root, chat_id=record.chat_id)
    else:
        work_id = (record.active_work_id or primary_row.work_id or "").strip() or None
    work_goal, work_dir = _resolve_source_work(source_checkout, work_id)
    return SessionContextRef(
        project_id=_source_project_id(source_checkout),
        same_project=same_project,
        kind=primary_row.kind,
        chat_id=record.chat_id,
        primary_spawn_id=primary_row.id,
        history_id=record.history_id or primary_row.history_id,
        status=primary_row.status,
        agent=primary_row.agent or "",
        model=primary_row.model or "",
        harness=primary_row.harness or "",
        report_text=_load_report_text(runtime_root, primary_row),
        harness_session_id=(record.harness_session_id or "").strip() or None,
        work_id=work_id,
        work_goal=work_goal,
        work_dir=work_dir,
        work_here=bool(same_project and work_dir is not None),
        task_cwd=(primary_row.task_cwd or "").strip() or None,
    )


def _untracked_context_ref(project_root: Path, native_id: str) -> SessionContextRef:
    try:
        source = untracked_target(project_root=project_root, session_ref=native_id).source
    except (NativeSessionUnavailable, FileNotFoundError) as exc:
        raise RefNotFound(native_id, "native") from exc
    return SessionContextRef(
        chat_id=None,
        status="unknown",
        agent="",
        model="",
        harness=source.harness or "",
        harness_session_id=native_id,
    )


def _session_context_ref_from_record(
    session: session_store.SessionRecord,
    source_checkout: Path | None,
    *,
    same_project: bool,
) -> SessionContextRef:
    work_id = (session.active_work_id or "").strip() or None
    work_goal, work_dir = _resolve_source_work(source_checkout, work_id)
    return SessionContextRef(
        project_id=_source_project_id(source_checkout),
        same_project=same_project,
        chat_id=session.chat_id,
        history_id=session.history_id,
        status="stopped" if session.stopped_at is not None else "running",
        agent=session.agent,
        model=session.model,
        harness=session.harness,
        harness_session_id=(session.harness_session_id or "").strip() or None,
        work_id=work_id,
        work_goal=work_goal,
        work_dir=work_dir,
        work_here=bool(same_project and work_dir is not None),
        task_cwd=(session.task_cwd or session.execution_cwd or "").strip() or None,
    )


__all__ = ["ContextReadError", "OwnSessionRef", "context_for_machine", "resolve_context_ref"]
