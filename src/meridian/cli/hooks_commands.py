"""CLI command handlers for hooks.* operations."""

from collections.abc import Callable
from functools import partial
from pathlib import Path
from typing import Annotated

from cyclopts import App, Parameter

from meridian.cli.ext_registration import register_extension_cli_group
from meridian.cli.hooks_authority import (
    manual_hook_authority_scope,
    should_suppress_manual_hook_authority,
)
from meridian.cli.invocation import Emitter, emit
from meridian.cli.utils import resolve_cli_project_root
from meridian.lib.config.project_root import resolve_project_root_resolution
from meridian.lib.core.refs import project_is_named
from meridian.lib.extensions.registry import get_command_registry
from meridian.lib.hooks.types import HookEventName
from meridian.lib.ops.hooks import (
    HookCheckInput,
    HookListInput,
    HookRunInput,
    hooks_check_sync,
    hooks_list_sync,
    hooks_run_sync,
)


def _resolved_project_root() -> str:
    # A named project (`-C`, `--project`) is the one the hooks are for. Otherwise they are
    # the working directory's, not the calling session's inherited MERIDIAN_PROJECT_DIR.
    if project_is_named():
        return resolve_cli_project_root().as_posix()
    return resolve_project_root_resolution(
        execution_cwd=Path.cwd().resolve(),
        ignore_env=True,
    ).project_root.as_posix()


def _hooks_list(emit: Emitter) -> None:
    with manual_hook_authority_scope(suppress=should_suppress_manual_hook_authority()):
        output = hooks_list_sync(HookListInput(project_root=_resolved_project_root()))
        emit(output)


def _hooks_check(emit: Emitter) -> None:
    output = hooks_check_sync(HookCheckInput(project_root=_resolved_project_root()))
    emit(output)
    if not output.ok:
        raise SystemExit(1)


def _hooks_run(
    emit: Emitter,
    name: Annotated[
        str,
        Parameter(help="Hook name to execute manually."),
    ],
    event: Annotated[
        HookEventName | None,
        Parameter(
            name="--event",
            help="Optional event context to simulate (for example: spawn.finished).",
        ),
    ] = None,
    verbose: Annotated[
        bool,
        Parameter(
            name="--verbose",
            help="Include captured stdout and stderr in JSON output.",
        ),
    ] = False,
) -> None:
    with manual_hook_authority_scope(suppress=should_suppress_manual_hook_authority()):
        output = hooks_run_sync(
            HookRunInput(
                name=name,
                event=event,
                include_output=verbose,
                project_root=_resolved_project_root(),
            )
        )
        emit(output)


def register_hooks_commands(app: App) -> None:
    """Register hooks CLI commands using registry metadata as source of truth."""

    handlers: dict[str, Callable[[], Callable[..., None]]] = {
        "meridian.hooks.list": lambda: partial(_hooks_list, emit),
        "meridian.hooks.check": lambda: partial(_hooks_check, emit),
        "meridian.hooks.run": lambda: partial(_hooks_run, emit),
    }
    register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="hooks",
        handlers=handlers,
        command_help_epilogues={
            "meridian.hooks.run": ("Examples:\n\n  meridian hooks run sync-notes\n")
        },
        default_handler=partial(_hooks_list, emit),
    )
