from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import structlog

from meridian.lib.core.context_ref import ContextRef, resolved_context_ref_value
from meridian.lib.core.logging import warn_once
from meridian.lib.launch.cwd import LaunchDirectoryContext, TaskCwdResolution, resolve_task_cwd
from meridian.lib.launch.reference import reference_context_roots, resolve_reference_source
from meridian.lib.state.paths import resolve_kb_dir

logger = structlog.get_logger(__name__)


@dataclass(frozen=True)
class LaunchInputResolution:
    """Resolved work, task cwd, and reference path surface shared by launch callers."""

    effective_work_id: str | None
    context_work_id: str | None
    task_cwd_resolution: TaskCwdResolution
    directory_context: LaunchDirectoryContext
    reference_files: tuple[Path, ...]
    reference_copies: dict[str, dict[str, str]]
    context_refs: tuple[ContextRef, ...]
    inherited_from_task_dir: Path | None = None
    warnings: tuple[str, ...] = ()

    @property
    def request_updates(self) -> dict[str, object]:
        return {
            "context_refs": self.context_refs,
            "work_id_hint": self.effective_work_id,
            "reference_files": tuple(path.as_posix() for path in self.reference_files),
            "reference_copies": self.reference_copies,
            "authority_root": self.directory_context.authority_root.as_posix(),
            "task_cwd": self.directory_context.logical_task_cwd.as_posix(),
            "reference_anchor": self.directory_context.reference_anchor.as_posix(),
            "task_cwd_source": self.directory_context.task_cwd_source,
            "task_cwd_work_item": self.directory_context.work_item,
        }

    @property
    def runtime_updates(self) -> dict[str, str]:
        task_cwd = self.directory_context.logical_task_cwd.as_posix()
        return {
            "requested_task_cwd": task_cwd,
            "project_paths_execution_cwd": task_cwd,
        }


def resolve_launch_inputs(
    *,
    authority_root: Path,
    project_state_dir: Path,
    context_refs: tuple[ContextRef, ...],
    reference_files: tuple[str, ...],
    reference_copies: dict[str, dict[str, str]] | None = None,
    explicit_task_dir: str | Path | None = None,
    explicit_work_id: str | None = None,
    inherited_task_dir: str | Path | None = None,
    from_task_dir: str | Path | None = None,
    from_source_label: str | None = None,
    ambient_work_id: str | None = None,
    caller_cwd: str | Path | None = None,
    inherit_context_work: bool = True,
) -> LaunchInputResolution:
    resolved_authority_root = authority_root.expanduser().resolve()
    normalized_explicit_work_id = (explicit_work_id or "").strip() or None
    normalized_ambient_work_id = (ambient_work_id or "").strip() or None
    context_work_id = None
    warnings: list[str] = []
    joined_ref: ContextRef | None = None
    from meridian.lib.machines.caller import machine_call_caller
    from meridian.lib.ops.work_join import join_work

    caller = machine_call_caller()
    if (
        inherit_context_work
        and normalized_explicit_work_id is None
        and normalized_ambient_work_id is None
        and caller is not None
        and caller.work is not None
    ):
        entry = caller.work
        context_work_id, warning = join_work(
            entry.work,
            entry.project,
            entry.root,
            entry.commit,
            project_root=resolved_authority_root,
            machine=caller.machine,
            failure=entry.failure,
        )
        if warning:
            warnings.append(warning)
    if (
        inherit_context_work
        and normalized_explicit_work_id is None
        and normalized_ambient_work_id is None
        and context_work_id is None
        and not (caller is not None and caller.work is not None)
    ):
        # The one place a `--from` source's item is taken or skipped. The new session can
        # attach only to an item in this project: one a rename or delete since removed, one
        # in the source's other project, or one on the source's machine is no item here.
        for ref in context_refs:
            candidate = (ref.work_id or "").strip()
            if not candidate:
                continue
            if ref.machine:
                joined, warning = join_work(
                    candidate,
                    ref.project_id,
                    ref.work_root,
                    ref.work_commit,
                    project_root=resolved_authority_root,
                    machine=ref.machine,
                    failure=ref.work_failure,
                    synced=ref.work_synced,
                )
                if warning:
                    warnings.append(warning)
                if joined:
                    joined_ref = ref
                    context_work_id = joined
                    break
                continue
            if ref.work_here:
                context_work_id = candidate
                break
            source = resolved_context_ref_value(ref)
            warn_once(
                ("from-work-not-here", source, candidate),
                lambda source=source, candidate=candidate: logger.warning(
                    f"--from {source}: its work item `{candidate}` is not in this project, so "
                    "the new session doesn't take it. Pass --work to name one."
                ),
            )

    # The one place a `--from` source's task directory is taken or warned on.
    # Precedence matches cwd.py: explicit --task-dir > explicit --work > --from task dir >
    # inherited task dir > ambient/context work.
    effective_inherited_task_dir = inherited_task_dir
    inherited_from_task_dir: Path | None = None
    normalized_from_task_dir = str(from_task_dir).strip() if from_task_dir is not None else ""
    has_explicit_task_dir = bool(explicit_task_dir and str(explicit_task_dir).strip())
    if (
        normalized_from_task_dir
        and not has_explicit_task_dir
        and normalized_explicit_work_id is None
    ):
        candidate = Path(normalized_from_task_dir).expanduser().resolve()
        if candidate.is_dir():
            if candidate != resolved_authority_root:
                effective_inherited_task_dir = candidate
                inherited_from_task_dir = candidate
        else:
            label = (from_source_label or "").strip() or "source"
            warnings.append(
                f"--from {label}: task directory '{normalized_from_task_dir}' no longer exists; "
                "using default."
            )

    effective_work_id = normalized_explicit_work_id or normalized_ambient_work_id or context_work_id
    task_explicit_work_id = normalized_explicit_work_id
    task_ambient_work_id = normalized_ambient_work_id
    if context_work_id is not None:
        task_ambient_work_id = context_work_id

    task_cwd_resolution = resolve_task_cwd(
        resolved_authority_root,
        project_state_dir=project_state_dir,
        explicit_task_dir=explicit_task_dir,
        explicit_work_id=task_explicit_work_id,
        inherited_task_dir=effective_inherited_task_dir,
        ambient_work_id=task_ambient_work_id,
        caller_cwd=caller_cwd,
    )
    directory_context = LaunchDirectoryContext.from_task_cwd_resolution(
        authority_root=resolved_authority_root,
        task_cwd_resolution=task_cwd_resolution,
    )
    roots = (
        reference_context_roots(resolved_authority_root, include_work=context_work_id is not None)
        if reference_copies
        else {}
    )
    kb_dir = resolve_kb_dir(resolved_authority_root)
    validated_reference_files: list[Path] = []
    used_copies: dict[str, dict[str, str]] = {}
    for raw in reference_files:
        entry = (reference_copies or {}).get(raw)
        if (
            entry is not None
            and entry.get("context") == "work"
            and (not context_work_id or Path(entry["path"]).parts[:1] != (context_work_id,))
        ):
            entry = {key: value for key, value in entry.items() if key not in {"context", "path"}}
        resolved, copy = resolve_reference_source(
            raw,
            reference_anchor=directory_context.reference_anchor,
            kb_dir=kb_dir,
            reference_copies={raw: entry} if entry is not None else {},
            context_roots=roots,
        )
        validated_reference_files.append(resolved)
        if copy is not None:
            used_copies[str(resolved)] = {key: copy[key] for key in ("text", "machine", "receiver")}

    return LaunchInputResolution(
        effective_work_id=effective_work_id,
        context_work_id=context_work_id,
        task_cwd_resolution=task_cwd_resolution,
        directory_context=directory_context,
        reference_files=tuple(validated_reference_files),
        reference_copies=used_copies,
        context_refs=tuple(
            ref.model_copy(update={"work_here": ref is joined_ref}) if ref.machine else ref
            for ref in context_refs
        ),
        inherited_from_task_dir=inherited_from_task_dir,
        warnings=tuple(warnings),
    )


__all__ = [
    "LaunchInputResolution",
    "resolve_launch_inputs",
]
