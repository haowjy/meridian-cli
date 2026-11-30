"""Caller checks shared by commands that launch children."""

from collections.abc import Iterable

from meridian.lib.config.loader import load_config
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.caller_boundary import CallerBoundaryCheck
from meridian.lib.core.depth import caller_max_depth, max_depth_reached
from meridian.lib.ops.runtime import inspect_runtime_authority_for_read, runtime_context

from .models import SpawnActionOutput


def refuse_child_launch(
    project_root: str | None,
    *,
    dry_run: bool,
    passthrough_args: Iterable[str] = (),
    ctx: RuntimeContext | None = None,
) -> CallerBoundaryCheck | SpawnActionOutput:
    """Check caller facts and depth before resolving or persisting a child launch."""

    check = CallerBoundaryCheck.from_environment(dry_run=dry_run, passthrough_args=passthrough_args)
    if dry_run:
        return check
    authority = inspect_runtime_authority_for_read(project_root)
    config = load_config(authority.project_root, authority=authority)
    max_depth = config.max_depth
    current_depth = runtime_context(ctx).depth
    ceiling = caller_max_depth()
    why = ""
    if ceiling is not None and ceiling < max_depth:
        max_depth, why = ceiling, f": this session's caller allows depth {ceiling}"
    if not max_depth_reached(current_depth, max_depth):
        return check
    return SpawnActionOutput(
        command="spawn.create",
        status="failed",
        message=f"Max agent depth ({max_depth}) reached{why}. Complete this task directly.",
        error="max_depth_exceeded",
        current_depth=current_depth,
        max_depth=max_depth,
    )
