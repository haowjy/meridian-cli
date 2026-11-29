"""A command about a session in another project runs inside that project.

A session belongs to its own project: its config, its work items and its harness's
per-directory session store. So a claimed ID that names a session in another project re-runs
the command as ``meridian -C <that project> ...``, through the same environment scrub as a
typed ``-C``: the caller's spawn, chat and work names are gone, and a continued session gets
no parent. The depth guard's counter is not project-scoped, so it rides along in the
environment.

Here that is ``--continue``. In a command another machine sent with no ``-C`` or
``--project`` that needs a project (its descriptor's ``needs_project``), it is every ``Target``
reference: the current directory there is that machine's home, which is no project the caller
named, so the claims are the only project such a command has, even when one names the home
directory's own.
"""

import os
from collections.abc import Sequence
from pathlib import Path

from meridian.lib.core.refs import RefNotFound, parse_ref
from meridian.lib.ops.locate import (
    Untracked,
    legacy_hint,
    local_ref,
    locate,
    require_project_dir,
)
from meridian.lib.ops.runtime import resolve_runtime_root_for_read
from meridian.lib.platform.python_module import module_argv
from meridian.lib.state.caller import same_runtime_root
from meridian.lib.state.machine_ids import claim_root


def continue_ref(argv: Sequence[str]) -> str | None:
    """The reference after ``--continue``, or ``None`` when it has none."""

    for index, token in enumerate(argv):
        if token == "--":
            break
        if token == "--continue":
            return argv[index + 1] if index + 1 < len(argv) else None
        if token.startswith("--continue="):
            return token.partition("=")[2] or None
    return None


def _owner_project(ref: str, project_root: Path, *, unnamed: bool) -> Path | None:
    """The directory of the project whose session *ref* names by its claim, when that is not
    the project at *project_root*, or whichever it is when *unnamed* (no project was named);
    ``None`` for one in this project, an ID with no claim (it looks in the project it is run
    from) and a reference that is no session ID."""

    # `<this machine>/<id>` is the bare ID. Another machine's sent the command there before
    # this ran.
    parsed = local_ref(parse_ref(ref))
    if parsed.kind not in ("spawn", "chat"):
        return None
    # Most references are to the project they run from: one readlink settles that, before
    # any journal is read.
    claimed = claim_root(parsed.value)
    if claimed is None and unnamed:
        # With no project named, an ID is found by its claim or not at all.
        raise RefNotFound(parsed.value, parsed.kind, legacy_hint=legacy_hint(parsed, None))
    own = None if unnamed else resolve_runtime_root_for_read(project_root)
    if claimed is None or (own is not None and same_runtime_root(claimed, own)):
        return None
    try:
        hit = locate(project_root, ref)
    except RefNotFound:
        if unnamed:
            raise
        return None  # the command reports it, with its own wording
    if isinstance(hit, Untracked) or (own is not None and same_runtime_root(hit.runtime_root, own)):
        return None
    return require_project_dir(hit.project_root, ref)


def reenter_owner_project(
    argv: Sequence[str],
    refs: Sequence[str],
    *,
    project_root: Path,
    project_named: bool,
    unnamed: bool,
) -> bool:
    """Exec *argv* under ``-C`` when *refs* name sessions of one other project, or of any
    project when *unnamed*: the command must not run in the project at *project_root*.

    Returns ``False`` when none does. Raises ``ValueError`` when they name two projects,
    the user named a project other than theirs, or their project directory is gone, and
    ``RefNotFound`` when *unnamed* and one names no session.
    """

    owners = {
        owner
        for ref in refs
        if (owner := _owner_project(ref, project_root, unnamed=unnamed)) is not None
    }
    if not owners:
        return False
    if len(owners) > 1:
        raise ValueError(
            f"{', '.join(refs)} belong to sessions in {len(owners)} projects "
            f"({', '.join(sorted(map(str, owners)))}): name sessions of one project"
        )
    target = owners.pop()
    if project_named:
        raise ValueError(
            f"{' '.join(refs)} belongs to the project at {target}, but the project you named "
            f"is {project_root}. Don't name one: a session's command runs in its own project."
        )
    relaunch = module_argv("meridian", "-C", str(target), *argv)
    os.execv(relaunch[0], relaunch)


__all__ = ["continue_ref", "reenter_owner_project"]
