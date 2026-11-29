from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

from meridian.lib.machines.caller import command_for_reader
from meridian.lib.state.machine_identity import machine_identity_or_none
from meridian.lib.state.saved_machines import SavedMachinesError, read_saved_machines
from meridian.lib.state.work_state import (
    UnsupportedWorkStateVersion,
    WorkItem,
    active_work_dir,
    archived_work_dir,
    load_work_item_from_dir,
    locate_work_dirs,
    project_paths_for_work_store,
    serialize_work_item_state,
    slugify,
    status_path,
    stored_state_from_item,
    warn_both_locations,
)


def _is_valid_work_slug(name: str) -> bool:
    return bool(name) and slugify(name) == name


def _list_work_item_dirs(root_dir: Path) -> list[Path]:
    if not root_dir.is_dir():
        return []
    return [
        child for child in root_dir.iterdir() if child.is_dir() and _is_valid_work_slug(child.name)
    ]


def work_item_needs_repair(runtime_root: Path, work_id: str) -> bool:

    paths = project_paths_for_work_store(runtime_root)
    active_dir, archived_dir = locate_work_dirs(paths, work_id)
    warn_both_locations(work_id, active_dir, archived_dir)
    work_dir = active_dir or archived_dir
    if work_dir is None:
        return False
    try:
        item = load_work_item_from_dir(work_dir, archived=active_dir is None)
    except UnsupportedWorkStateVersion:
        return False
    # Content, not bytes: an older build writes the fields it doesn't know last, and a context
    # synced between machines on both builds would be rewritten by each doctor run.
    expected = json.loads(serialize_work_item_state(stored_state_from_item(item)))
    try:
        return json.loads(status_path(work_dir).read_text(encoding="utf-8")) != expected
    except (OSError, ValueError):
        return True


def work_item_exists(runtime_root: Path, work_id: str) -> bool:
    paths = project_paths_for_work_store(runtime_root)
    return paths.work_dir is not None and any(locate_work_dirs(paths, work_id))


@dataclass(frozen=True)
class TaskDirHere:
    """A work item's task folder on this machine: ``path`` is ``None`` when the item has none
    here, and ``elsewhere`` says where the recorded one is when it is not a folder here."""

    work_id: str
    path: Path | None = None
    elsewhere: str | None = None

    def note(self, destination: Path, *, project: Path) -> str | None:
        if self.elsewhere is None:
            return None
        update = command_for_reader("meridian work task-dir <dir>", project=project)
        return (
            f"Work item '{self.work_id}' task folder is {self.elsewhere}; using "
            f"{destination.as_posix()} here; run '{update}' to update it."
        )


def _machine_name(machine_id: str, recorded_name: str) -> str:
    """The name this machine saved the other under, else the one it had when it wrote."""

    try:
        saved = read_saved_machines()
    except SavedMachinesError:
        return recorded_name
    return next((entry.name for entry in saved if entry.id == machine_id), recorded_name)


def task_dir_recorded_elsewhere(item: WorkItem) -> str | None:
    """Where ``task_dir_machine`` puts the item's task folder, when that is another machine."""

    owner = item.task_dir_machine
    # No record, or one for a path an older build has since replaced: nothing says where.
    if item.task_dir is None or owner is None or owner.task_dir != item.task_dir:
        return None
    # Without a usable identity here there is nothing to compare.
    here = machine_identity_or_none()
    if here is None or owner.id == here.id:
        return None
    name = _machine_name(owner.id, owner.name)
    if name == here.name:
        # A removed machine.json gives this machine a new ID under its old name.
        return "recorded by an earlier identity of this machine"
    return f"on {name}"


def task_dir_here(item: WorkItem) -> TaskDirHere:
    """The one answer to "which task folder does *item* have on this machine"."""

    if item.task_dir is None:
        return TaskDirHere(item.name)
    elsewhere = task_dir_recorded_elsewhere(item)
    if elsewhere is not None:
        return TaskDirHere(item.name, elsewhere=elsewhere)
    path = Path(item.task_dir).expanduser()
    # Deleted here, or written on a machine with no record of it: both read the same.
    # Resolving a path that is not here would rewrite it through this machine's
    # symlinks (`/home` is `/System/Volumes/Data/home` on macOS).
    if not path.is_dir():
        return TaskDirHere(item.name, elsewhere=f"{item.task_dir}, not a folder on this machine")
    return TaskDirHere(item.name, path.resolve())


def item_task_dir(runtime_root: Path, work_id: str) -> TaskDirHere:
    item = get_work_item(runtime_root, work_id)
    return task_dir_here(item) if item is not None else TaskDirHere(work_id)


def item_checkout(item: WorkItem, project_root: Path) -> Path:
    return task_dir_here(item).path or project_root


def get_work_item(runtime_root: Path, work_id: str) -> WorkItem | None:

    paths = project_paths_for_work_store(runtime_root)
    if paths.work_dir is None or paths.work_archive_dir is None:
        return None
    active_dir, archived_dir = locate_work_dirs(paths, work_id)
    warn_both_locations(work_id, active_dir, archived_dir)
    if active_dir is not None:
        return load_work_item_from_dir(active_dir, archived=False, mark_unsupported=True)
    if archived_dir is not None:
        return load_work_item_from_dir(archived_dir, archived=True, mark_unsupported=True)
    return None


def work_scratch_dir(runtime_root: Path, work_id: str) -> Path:
    paths = project_paths_for_work_store(runtime_root)
    active_dir, archived_dir = locate_work_dirs(paths, work_id)
    warn_both_locations(work_id, active_dir, archived_dir)
    return active_dir or archived_dir or active_work_dir(paths, work_id)


def list_work_items(runtime_root: Path) -> tuple[list[WorkItem], list[str]]:
    paths = project_paths_for_work_store(runtime_root)
    if paths.work_dir is None or paths.work_archive_dir is None:
        return [], []
    active_dirs = _list_work_item_dirs(paths.work_dir)
    if not active_dirs:
        return [], []
    archived_names = {child.name for child in _list_work_item_dirs(paths.work_archive_dir)}

    items: list[WorkItem] = []
    warnings: list[str] = []
    for child in active_dirs:
        if child.name in archived_names:
            warnings.append(
                f"Work item '{child.name}' exists in both active and archive directories. "
                "Remove one to resolve: "
                f"active={child}, archive={archived_work_dir(paths, child.name)}"
            )
        items.append(load_work_item_from_dir(child, archived=False, mark_unsupported=True))
    return sorted(items, key=lambda item: (item.created_at, item.name)), warnings


def list_archived_work_items(
    runtime_root: Path,
    *,
    limit: int = 10,
    all_archived: bool = False,
) -> tuple[list[WorkItem], list[str]]:
    paths = project_paths_for_work_store(runtime_root)
    if paths.work_dir is None or paths.work_archive_dir is None:
        return [], []
    archived_dirs = _list_work_item_dirs(paths.work_archive_dir)
    if not archived_dirs:
        return [], []

    if limit < 0:
        raise ValueError("limit must be non-negative.")
    active_names = {child.name for child in _list_work_item_dirs(paths.work_dir)}

    items: list[WorkItem] = []
    warnings: list[str] = []
    for child in archived_dirs:
        if child.name in active_names:
            warnings.append(
                f"Work item '{child.name}' exists in both active and archive directories. "
                "Remove one to resolve: "
                f"active={active_work_dir(paths, child.name)}, archive={child}"
            )
            continue
        items.append(load_work_item_from_dir(child, archived=True, mark_unsupported=True))

    items.sort(
        key=lambda item: (
            item.archived_at is not None,
            item.archived_at or "",
            item.name,
        ),
        reverse=True,
    )
    if all_archived:
        return items, warnings
    return items[:limit], warnings
