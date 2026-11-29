from __future__ import annotations

import os
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Literal

from meridian.lib.autosync.clones import enclosing_clone
from meridian.lib.launch.errors import WorkTaskDirMissing
from meridian.lib.state import work_store
from meridian.lib.state.spawn_scope import read_spawn_scope


@dataclass(frozen=True)
class EffectiveTaskDir:
    """Resolved task-dir for the current process (not a child launch)."""

    task_dir: Path
    source: Literal["scope", "work-item", "inherited", "project-root"]
    warning: str | None = None


@dataclass(frozen=True)
class TaskCwdResolution:
    """Resolved task-directory decision for one spawn."""

    task_cwd: Path
    source: str
    work_item: str | None
    warning: str | None = None


@dataclass(frozen=True)
class LaunchDirectoryContext:
    """Resolved directory contract for launch composition and execution."""

    authority_root: Path
    logical_task_cwd: Path
    reference_anchor: Path
    actual_process_cwd: Path
    task_cwd_source: str
    work_item: str | None

    @classmethod
    def from_task_cwd_resolution(
        cls,
        *,
        authority_root: Path,
        task_cwd_resolution: TaskCwdResolution,
    ) -> LaunchDirectoryContext:
        resolved_authority_root = authority_root.expanduser().resolve()
        resolved_task_cwd = task_cwd_resolution.task_cwd.expanduser().resolve()
        return cls(
            authority_root=resolved_authority_root,
            logical_task_cwd=resolved_task_cwd,
            reference_anchor=resolved_task_cwd,
            actual_process_cwd=resolved_authority_root,
            task_cwd_source=task_cwd_resolution.source,
            work_item=task_cwd_resolution.work_item,
        )

    def with_actual_process_cwd(self, actual_process_cwd: Path) -> LaunchDirectoryContext:
        return replace(
            self,
            actual_process_cwd=actual_process_cwd.expanduser().resolve(),
        )

    @property
    def has_distinct_task_cwd(self) -> bool:
        return self.logical_task_cwd != self.authority_root


def _set_aside(here: work_store.TaskDirHere) -> work_store.TaskDirHere | None:
    """The item's recorded task folder when it is not one here: resolution goes on as if
    none were recorded, and says so where it lands."""

    return here if here.elsewhere is not None else None


def _fallback(
    set_aside: work_store.TaskDirHere | None, project_root: Path
) -> tuple[Path, str | None]:
    if set_aside is None:
        return project_root, None
    if not project_root.is_dir():
        raise WorkTaskDirMissing(
            f"Work item '{set_aside.work_id}' task folder is {set_aside.elsewhere}.\n"
            f"No fallback project directory exists: {project_root}"
        )
    return project_root, set_aside.note(project_root, project=project_root)


def _validated_explicit_task_dir(task_dir: Path) -> Path:
    if task_dir.exists() and task_dir.is_dir():
        return task_dir
    if not task_dir.exists():
        raise ValueError(f"task_dir does not exist: {task_dir}")
    raise ValueError(f"task_dir is not a directory: {task_dir}")


def _validated_inherited_task_dir(task_dir: Path) -> Path:
    resolved = task_dir.expanduser().resolve()
    if resolved.is_dir():
        return resolved
    raise ValueError(
        f"Inherited MERIDIAN_TASK_DIR does not exist: {resolved}\n"
        "Use --task-dir to set a valid directory, or meridian task-dir clear to reset "
        "past the stale bootstrap value."
    )


def _validated_scope_task_dir(task_dir: Path) -> Path:
    resolved = task_dir.expanduser().resolve()
    if resolved.is_dir():
        return resolved
    raise ValueError(f"Spawn scope task_dir does not exist: {resolved}")


def inheritable_task_dir(project_root: Path, spawn_id: str | None) -> Path | None:
    # In managed runs the environment value is a link, not an explicit pin to inherit.
    normalized_spawn_id = (spawn_id or "").strip()
    if normalized_spawn_id:
        return read_spawn_scope(project_root.expanduser().resolve(), normalized_spawn_id).task_dir
    exported = os.getenv("MERIDIAN_TASK_DIR", "").strip()
    return Path(exported).expanduser().resolve() if exported else None


def resolve_effective_task_dir(
    *,
    project_root: Path,
    project_state_dir: Path,
    spawn_id: str | None = None,
    inherited_task_dir: Path | None = None,
    work_id: str | None = None,
) -> EffectiveTaskDir:
    resolved_project_root = project_root.expanduser().resolve()
    normalized_spawn_id = (spawn_id or "").strip() or None
    normalized_work_id = (work_id or "").strip() or None

    if normalized_spawn_id is not None:
        scope = read_spawn_scope(resolved_project_root, normalized_spawn_id)
        if scope.task_dir is not None:
            return EffectiveTaskDir(
                task_dir=_validated_scope_task_dir(scope.task_dir),
                source="scope",
            )

    set_aside = None
    if normalized_work_id is not None:
        here = work_store.item_task_dir(project_state_dir, normalized_work_id)
        if here.path is not None:
            return EffectiveTaskDir(task_dir=here.path, source="work-item")
        set_aside = _set_aside(here)

    if inherited_task_dir is not None:
        if set_aside is None:
            resolved_inherited = _validated_inherited_task_dir(inherited_task_dir)
            return EffectiveTaskDir(task_dir=resolved_inherited, source="inherited")
        resolved_inherited = inherited_task_dir.expanduser().resolve()
        if resolved_inherited.is_dir():
            return EffectiveTaskDir(
                task_dir=resolved_inherited,
                source="inherited",
                warning=set_aside.note(resolved_inherited, project=resolved_project_root),
            )

    task_dir, warning = _fallback(set_aside, resolved_project_root)
    return EffectiveTaskDir(task_dir=task_dir, source="project-root", warning=warning)


def _path_is_within(path: Path, root: Path) -> bool:
    try:
        path.resolve().relative_to(root.resolve())
        return True
    except ValueError:
        return False


def _infer_caller_cwd_outside_project(
    caller_cwd: Path | None,
    authority_root: Path,
) -> Path | None:
    if caller_cwd is None:
        return None
    resolved_caller = caller_cwd.expanduser().resolve()
    resolved_authority = authority_root.resolve()
    if resolved_caller == resolved_authority:
        return None
    if _path_is_within(resolved_caller, resolved_authority):
        return None
    if not resolved_caller.is_dir():
        return None
    # Agents cd into KB/docs clones routinely; skipping keeps the spawn out of the clone.
    if enclosing_clone(resolved_caller) is not None:
        return None
    return resolved_caller


def resolve_task_cwd(
    authority_root: Path,
    *,
    project_state_dir: Path,
    explicit_task_dir: str | Path | None = None,
    explicit_work_id: str | None = None,
    inherited_task_dir: str | Path | None = None,
    ambient_work_id: str | None = None,
    caller_cwd: str | Path | None = None,
) -> TaskCwdResolution:
    resolved_authority_root = authority_root.resolve()
    explicit_override = str(explicit_task_dir).strip() if explicit_task_dir is not None else ""
    if explicit_override:
        selected_work_id = (
            (explicit_work_id or "").strip() or (ambient_work_id or "").strip() or None
        )
        explicit_task_dir_path = _validated_explicit_task_dir(
            Path(explicit_override).expanduser().resolve()
        )
        return TaskCwdResolution(
            task_cwd=explicit_task_dir_path,
            source="explicit-task-dir",
            work_item=selected_work_id,
        )

    selected_work_id = (explicit_work_id or "").strip() or None
    ambient_selected_work_id = (ambient_work_id or "").strip() or None

    set_aside = None
    if selected_work_id is not None:
        here = work_store.item_task_dir(project_state_dir, selected_work_id)
        if here.path is not None:
            return TaskCwdResolution(
                task_cwd=here.path,
                source="explicit-work-task-dir",
                work_item=selected_work_id,
            )
        set_aside = _set_aside(here)
        if set_aside is None:
            return TaskCwdResolution(
                task_cwd=resolved_authority_root,
                source="explicit-work-authority-root",
                work_item=selected_work_id,
            )

    inherited_override = str(inherited_task_dir).strip() if inherited_task_dir is not None else ""
    if inherited_override:
        inherited_candidate = Path(inherited_override).expanduser().resolve()
        if set_aside is None:
            inherited_path = _validated_inherited_task_dir(inherited_candidate)
        elif inherited_candidate.is_dir():
            inherited_path = inherited_candidate
        else:
            inherited_path = None
        if inherited_path is not None:
            return TaskCwdResolution(
                task_cwd=inherited_path,
                source="inherited-task-dir",
                work_item=selected_work_id or ambient_selected_work_id,
                warning=set_aside.note(inherited_path, project=resolved_authority_root)
                if set_aside is not None
                else None,
            )

    if selected_work_id is None and ambient_selected_work_id is not None:
        here = work_store.item_task_dir(project_state_dir, ambient_selected_work_id)
        if here.path is not None:
            return TaskCwdResolution(
                task_cwd=here.path,
                source="ambient-work-task-dir",
                work_item=ambient_selected_work_id,
            )
        set_aside = _set_aside(here)
        if set_aside is None:
            return TaskCwdResolution(
                task_cwd=resolved_authority_root,
                source="ambient-work-authority-root",
                work_item=ambient_selected_work_id,
            )

    inferred_caller_cwd = _infer_caller_cwd_outside_project(
        Path(caller_cwd) if caller_cwd is not None else None,
        resolved_authority_root,
    )
    if inferred_caller_cwd is not None:
        return TaskCwdResolution(
            task_cwd=inferred_caller_cwd,
            source="ambient-cwd",
            work_item=selected_work_id or ambient_selected_work_id,
            warning=set_aside.note(inferred_caller_cwd, project=resolved_authority_root)
            if set_aside is not None
            else None,
        )

    task_cwd, warning = _fallback(set_aside, resolved_authority_root)
    return TaskCwdResolution(
        task_cwd=task_cwd,
        source=(
            "explicit-work-authority-root"
            if selected_work_id is not None
            else (
                "ambient-work-authority-root"
                if ambient_selected_work_id is not None
                else "authority-root"
            )
        ),
        work_item=selected_work_id or ambient_selected_work_id,
        warning=warning,
    )
