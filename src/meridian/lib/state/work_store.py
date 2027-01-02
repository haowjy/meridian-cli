from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

from meridian.lib.machines.caller import command_for_reader
from meridian.lib.state.machine_identity import machine_identity_or_none
from meridian.lib.state.saved_machines import SavedMachinesError, read_saved_machines
from meridian.lib.state.work_state import (
    PathField,
    UnsupportedWorkStateVersion,
    WorkItem,
    active_work_dir,
    archived_work_dir,
    is_work_slug,
    load_work_item_from_dir,
    locate_work_dirs,
    project_paths_for_work_store,
    serialize_work_item_state,
    status_path,
    stored_state_from_item,
    warn_both_locations,
)


def _list_work_item_dirs(root_dir: Path) -> list[Path]:
    if not root_dir.is_dir():
        return []
    return [child for child in root_dir.iterdir() if child.is_dir() and is_work_slug(child.name)]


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
    here, and ``not_here`` says where the recorded one is when it is not a folder here."""

    work_id: str
    path: Path | None = None
    not_here: str | None = None

    def note(self, destination: Path, *, project: Path) -> str | None:
        if self.not_here is None:
            return None
        update = command_for_reader("meridian work task-dir <dir>", project=project)
        return (
            f"Work item '{self.work_id}' task folder is {self.not_here}; using "
            f"{destination.as_posix()} here; run '{update}' to update it."
        )


def _machine_name(machine_id: str, recorded_name: str) -> str:
    """The name this machine saved the other under, else the one it had when it wrote."""

    try:
        saved = read_saved_machines()
    except SavedMachinesError:
        return recorded_name
    return next((entry.name for entry in saved if entry.id == machine_id), recorded_name)


@dataclass(frozen=True)
class PathHere:
    """One of a work item's paths on this machine: ``path`` when it is this machine's or no
    record says whose, ``elsewhere`` saying why its recorded ownership cannot be confirmed."""

    path: str | None = None
    elsewhere: str | None = None


def path_here(item: WorkItem, field: PathField) -> PathHere:
    """The one answer to "what is *item*'s *field* on this machine"."""

    from meridian.lib.machines.caller import machine_label

    path, owner = item.recorded(field)
    if path is None or owner is None:
        return PathHere(path)
    if owner.path != path:
        return PathHere(elsewhere="not confirmed by its machine record (recorded path differs)")
    here = machine_identity_or_none()
    if here is None:
        return PathHere(
            elsewhere=f"not confirmed here ({machine_label()}'s identity is unavailable)"
        )
    if owner.id == here.id:
        return PathHere(path)
    name = _machine_name(owner.id, owner.name)
    if name == here.name:
        # A removed machine.json gives this machine a new ID under its old name.
        return PathHere(elsewhere=f"recorded by an earlier identity of {machine_label()}")
    return PathHere(elsewhere=f"on {name}")


def task_dir_here(item: WorkItem) -> TaskDirHere:
    """*item*'s task folder here: ``path_here``, and a folder on this machine."""

    from meridian.lib.machines.caller import machine_label

    recorded = path_here(item, "task_dir")
    if recorded.elsewhere is not None:
        return TaskDirHere(item.name, not_here=recorded.elsewhere)
    if recorded.path is None:
        return TaskDirHere(item.name)
    path = Path(recorded.path).expanduser()
    # Deleted here, or written on a machine with no record of it: both read the same.
    # Resolving a path that is not here would rewrite it through this machine's
    # symlinks (`/home` is `/System/Volumes/Data/home` on macOS).
    if not path.is_dir():
        return TaskDirHere(
            item.name, not_here=f"{recorded.path}, not a folder on {machine_label()}"
        )
    return TaskDirHere(item.name, path.resolve())


def item_task_dir(runtime_root: Path, work_id: str) -> TaskDirHere:
    item = get_work_item(runtime_root, work_id)
    return task_dir_here(item) if item is not None else TaskDirHere(work_id)


def item_checkout(item: WorkItem, project_root: Path) -> Path:
    return task_dir_here(item).path or project_root


def get_work_item_with_dir(runtime_root: Path, work_id: str) -> tuple[WorkItem, Path] | None:
    paths = project_paths_for_work_store(runtime_root)
    if paths.work_dir is None:
        return None
    active_dir, archived_dir = locate_work_dirs(paths, work_id)
    warn_both_locations(work_id, active_dir, archived_dir)
    if active_dir is not None:
        return (
            load_work_item_from_dir(active_dir, archived=False, mark_unsupported=True),
            active_dir,
        )
    if archived_dir is not None:
        return (
            load_work_item_from_dir(archived_dir, archived=True, mark_unsupported=True),
            archived_dir,
        )
    return None


def get_work_item(runtime_root: Path, work_id: str) -> WorkItem | None:
    found = get_work_item_with_dir(runtime_root, work_id)
    return found[0] if found is not None else None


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
        item = load_work_item_from_dir(child, archived=False, mark_unsupported=True)
        if item.status != "done":
            items.append(item)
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
    active_dirs = _list_work_item_dirs(paths.work_dir)
    archived_dirs = _list_work_item_dirs(paths.work_archive_dir)
    if not active_dirs and not archived_dirs:
        return [], []

    if limit < 0:
        raise ValueError("limit must be non-negative.")
    active_names = {child.name for child in active_dirs}

    items: list[WorkItem] = []
    warnings: list[str] = []
    for child in active_dirs:
        item = load_work_item_from_dir(child, archived=False, mark_unsupported=True)
        if item.status == "done":
            items.append(item)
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
