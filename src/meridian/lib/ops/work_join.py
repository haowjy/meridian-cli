"""Prove that an inherited work item is the same, up-to-date copy across machines."""

from __future__ import annotations

import subprocess
from pathlib import Path

from meridian.lib.autosync.state import GitContext, git_contexts
from meridian.lib.inbox.fields import visible
from meridian.lib.machines.caller import WorkEntry, command_for_reader, machine_label
from meridian.lib.state import work_store
from meridian.lib.state.paths import resolve_project_paths
from meridian.lib.state.project_identity import resolve_project_identity, state_id


def _git(context: GitContext, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(context.clone_path), *args],
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )


def _work_context(project_root: Path) -> GitContext | None:
    return next((context for context in git_contexts(project_root) if context.name == "work"), None)


def _sync(project_root: Path) -> str | None:
    from meridian.lib.ops.sync_daemon import sync_now_sync

    try:
        result = sync_now_sync("work", project_root=project_root)
    except (ValueError, OSError) as exc:
        return str(exc)
    if result.timed_out:
        return "its sync timed out"
    if not result.ok:
        why = "; ".join(row.error or row.reason or row.note or row.state for row in result.clones)
        return f"its sync did not finish ({why})"
    return None


def work_entry(project_root: Path, slug: str, *, sync: bool = False) -> tuple[WorkEntry, bool]:
    project = state_id(resolve_project_identity(project_root))
    context = _work_context(project_root)
    if context is None:
        return WorkEntry(slug, project, None, None, "its work root isn't a git clone"), False
    failure = _sync(project_root) if sync else None
    if failure is not None:
        return WorkEntry(slug, project, context.path, None, failure), False
    try:
        head = _git(context, "rev-parse", "HEAD")
        clean = _git(context, "status", "--porcelain")
        ahead = _git(context, "rev-list", "--count", "@{upstream}..HEAD")
    except (OSError, subprocess.TimeoutExpired) as exc:
        return WorkEntry(slug, project, context.path, None, str(exc)), False
    if head.returncode:
        return WorkEntry(
            slug, project, context.path, None, "its work root isn't a git clone"
        ), False
    synced = (
        clean.returncode == 0
        and not clean.stdout
        and ahead.returncode == 0
        and ahead.stdout.strip() == "0"
    )
    return WorkEntry(slug, project, context.path, head.stdout.strip()), synced


def join_work(
    slug: str,
    project_id: str | None,
    root: str | None,
    commit: str | None,
    *,
    project_root: Path,
    machine: str,
    failure: str | None = None,
    synced: bool = True,
) -> tuple[str | None, str | None]:
    """The attached slug and optional warning. Another project silently drops inheritance."""

    if project_id is not None and project_id != state_id(resolve_project_identity(project_root)):
        return None, None

    def skipped(why: str, *, sync_machine: str | None = None) -> tuple[None, str]:
        why = visible(" ".join(why.split()))
        status = (
            f"meridian sync status --machine {sync_machine}"
            if sync_machine is not None
            else command_for_reader("meridian sync status")
        )
        return None, (
            f"not joined to work item `{slug}`: {why}. "
            f"Run `{status}`. "
            f"`--work {slug}` attaches to {machine_label()}'s copy as it is."
        )

    if failure:
        return skipped(f"{machine}: {failure}", sync_machine=machine)
    if commit is None:
        return skipped(
            f"{machine}: its Meridian is older: update it there"
            if root is None
            else f"{machine}'s work root isn't a git clone"
        )
    if project_id is None:
        return skipped(f"{machine} did not report its project ID")
    context = _work_context(project_root)
    if context is None:
        return skipped(f"{machine_label()}'s work root isn't a git clone")
    if context.path != root:
        return skipped("the work roots name different places in the clone")
    try:
        contains = _git(context, "merge-base", "--is-ancestor", commit, "HEAD").returncode == 0
        if not contains:
            problem = _sync(project_root)
            if problem is not None:
                return skipped(f"{machine_label()}: {problem}")
            contains = _git(context, "merge-base", "--is-ancestor", commit, "HEAD").returncode == 0
        if not contains:
            return skipped(
                "the commit is absent after sync (unrelated repositories, "
                "or the source commit never reached the remote)"
            )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return skipped(f"{machine_label()}: {exc}")
    if not work_store.work_item_exists(resolve_project_paths(project_root).root_dir, slug):
        return skipped(f"{machine_label()} has no item of that slug in this project")
    warning = (
        (
            f"{visible(machine)} has changes in `{slug}` that aren't synced yet; "
            "they arrive with its next sync"
        )
        if not synced
        else None
    )
    return slug, warning
