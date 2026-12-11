"""CLI command handlers for work.* operations."""

from collections.abc import Callable
from functools import partial
from typing import Annotated

from cyclopts import App, Parameter

from meridian.cli.ext_registration import register_extension_cli_group
from meridian.cli.invocation import Emitter, current_output_sink, emit, get_global_options
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.extensions.registry import get_command_registry

_CURRENT_ITEM_HELP = (
    "Work item id. Defaults to the active work item attached to this session; "
    "`current` names it explicitly."
)


def _runtime_chat_id() -> str:
    return RuntimeContext.from_environment().chat_id


def _work_dashboard(emit: Emitter) -> None:
    from meridian.lib.ops.work_dashboard import WorkDashboardInput, work_dashboard_sync

    emit(work_dashboard_sync(WorkDashboardInput()))


def _work_start(
    emit: Emitter,
    label: Annotated[
        str,
        Parameter(help="Label used to derive the work item slug."),
    ],
    description: Annotated[
        str,
        Parameter(name=["--description", "--desc"], help="Optional work item description."),
    ] = "",
    goal: Annotated[
        str | None,
        Parameter(name="--goal", help="Optional overarching work goal."),
    ] = None,
    task_dir: Annotated[
        str | None,
        Parameter(
            name="--task-dir",
            help=(
                "Set the source-code edit directory for the new work item. "
                "Spawns resolve relative -f paths against this directory."
            ),
        ),
    ] = None,
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkStartInput, work_start_sync

    output = work_start_sync(
        WorkStartInput(
            label=label,
            description=description,
            goal=goal,
            chat_id=_runtime_chat_id(),
            task_dir=task_dir,
        )
    )
    if output.warning:
        current_output_sink().warning(output.warning)
    emit(output)


def _work_list(
    emit: Emitter,
    done: Annotated[
        bool,
        Parameter(name="--done", help="Show only done/archived items."),
    ] = False,
    limit: Annotated[
        int,
        Parameter(
            name=["-n", "--limit"],
            help="Maximum archived items to show with --done.",
        ),
    ] = 10,
    all_archived: Annotated[
        bool,
        Parameter(name="--all", help="Show all archived items with --done."),
    ] = False,
) -> None:
    from meridian.lib.ops.work_dashboard import WorkListInput, work_list_sync

    emit(
        work_list_sync(
            WorkListInput(
                done_only=done,
                limit=limit,
                all_archived=all_archived,
            )
        )
    )


def _work_show(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(
            help=_CURRENT_ITEM_HELP + " If none is attached, prints how to start one (JSON: null)."
        ),
    ] = "",
) -> None:
    from meridian.lib.ops.work_dashboard import NO_WORK_ITEM_TEXT, WorkShowInput, work_show_sync

    output = work_show_sync(WorkShowInput(work_id=work_id)).root
    if output is None:
        emit(None if get_global_options().output.format == "json" else NO_WORK_ITEM_TEXT)
        return
    if output.warning:
        current_output_sink().warning(output.warning)
    emit(output)


def _work_sessions(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(help=_CURRENT_ITEM_HELP),
    ] = "",
    all: Annotated[
        bool,
        Parameter(name="--all", help="Include historical sessions."),
    ] = False,
    primary: Annotated[
        bool,
        Parameter(name="--primary", help="Show only the primary handoff chain."),
    ] = False,
) -> None:
    from meridian.lib.ops.work_dashboard import WorkSessionsInput, work_sessions_sync

    emit(work_sessions_sync(WorkSessionsInput(work_id=work_id, all=all, primary=primary)))


def _work_update(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(help=_CURRENT_ITEM_HELP),
    ] = "",
    status: Annotated[
        str | None,
        Parameter(name="--status", help="New work status label."),
    ] = None,
    description: Annotated[
        str | None,
        Parameter(name=["--description", "--desc"], help="Updated work item description."),
    ] = None,
    goal: Annotated[
        str | None,
        Parameter(name="--goal", help="Updated work item goal."),
    ] = None,
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkUpdateInput, work_update_sync

    emit(
        work_update_sync(
            WorkUpdateInput(
                work_id=work_id,
                status=status,
                description=description,
                goal=goal,
            )
        )
    )


def _work_done(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(help=_CURRENT_ITEM_HELP),
    ] = "",
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkDoneInput, work_done_sync

    emit(work_done_sync(WorkDoneInput(work_id=work_id)))


def _work_delete(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(help=_CURRENT_ITEM_HELP),
    ],
    force: Annotated[
        bool,
        Parameter(name="--force", help="Delete even if work item has artifacts."),
    ] = False,
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkDeleteInput, WorkDeleteOutput, work_delete_sync

    output: WorkDeleteOutput = work_delete_sync(WorkDeleteInput(work_id=work_id, force=force))
    emit(output)


def _work_switch(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(help=_CURRENT_ITEM_HELP),
    ],
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkSwitchInput, work_switch_sync

    output = work_switch_sync(WorkSwitchInput(work_id=work_id, chat_id=_runtime_chat_id()))
    if output.warning:
        current_output_sink().warning(output.warning)
    emit(output)


def _work_reopen(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(help=_CURRENT_ITEM_HELP),
    ],
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkReopenInput, work_reopen_sync

    emit(work_reopen_sync(WorkReopenInput(work_id=work_id)))


def _work_rename(
    emit: Emitter,
    work_id: Annotated[
        str,
        Parameter(
            help=(
                f"{_CURRENT_ITEM_HELP} With one argument it is the new name, "
                "renaming the current item."
            )
        ),
    ] = "",
    new_name: Annotated[
        str,
        Parameter(help="New name (slug) for the work item when the first names the item."),
    ] = "",
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkRenameInput, work_rename_sync

    # One argument renames the session's current item, the way `git branch -m <new>`
    # renames the checked-out branch; two name the item first.
    work_id, new_name = (work_id, new_name) if new_name else ("", work_id)
    emit(
        work_rename_sync(
            WorkRenameInput(
                work_id=work_id,
                new_name=new_name,
            )
        )
    )


def _work_clear(emit: Emitter) -> None:
    from meridian.lib.ops.work_lifecycle import WorkClearInput, work_clear_sync

    emit(work_clear_sync(WorkClearInput(chat_id=_runtime_chat_id())))


def _work_task_dir(
    emit: Emitter,
    task_dir: Annotated[
        str | None,
        Parameter(help=("Directory to set as task_dir. Omit to print resolved task_dir.")),
    ] = None,
    clear: Annotated[
        bool,
        Parameter(
            name="--clear",
            help=("Unset task_dir for the active work item (reverts to project root)."),
        ),
    ] = False,
) -> None:
    from meridian.lib.ops.work_lifecycle import WorkTaskDirInput, work_task_dir_sync

    output = work_task_dir_sync(
        WorkTaskDirInput(
            task_dir=task_dir,
            clear=clear,
            chat_id=_runtime_chat_id(),
        )
    )
    if output.warning:
        current_output_sink().warning(output.warning)
    emit(output)


def _work_current(emit: Emitter) -> None:
    from meridian.lib.ops.context import WorkCurrentInput, work_current_sync

    emit(work_current_sync(WorkCurrentInput()))


def _work_root(emit: Emitter) -> None:
    from meridian.lib.ops.context import WorkRootInput, work_root_sync

    emit(work_root_sync(WorkRootInput()))


def _work_path(
    emit: Emitter,
    relpath: Annotated[
        str,
        Parameter(help="Relative path under the active work scope."),
    ],
) -> None:
    from meridian.lib.ops.context import WorkPathInput, work_path_sync

    emit(work_path_sync(WorkPathInput(relpath=relpath)))


def register_work_commands(app: App) -> None:
    """Register work CLI commands using registry metadata as source of truth."""

    handlers: dict[str, Callable[[], Callable[..., None]]] = {
        "meridian.work.current": lambda: partial(_work_current, emit),
        "meridian.work.path": lambda: partial(_work_path, emit),
        "meridian.work.root": lambda: partial(_work_root, emit),
        "meridian.work.start": lambda: partial(_work_start, emit),
        "meridian.work.list": lambda: partial(_work_list, emit),
        "meridian.work.show": lambda: partial(_work_show, emit),
        "meridian.work.sessions": lambda: partial(_work_sessions, emit),
        "meridian.work.update": lambda: partial(_work_update, emit),
        "meridian.work.done": lambda: partial(_work_done, emit),
        "meridian.work.delete": lambda: partial(_work_delete, emit),
        "meridian.work.switch": lambda: partial(_work_switch, emit),
        "meridian.work.reopen": lambda: partial(_work_reopen, emit),
        "meridian.work.rename": lambda: partial(_work_rename, emit),
        "meridian.work.clear": lambda: partial(_work_clear, emit),
        "meridian.work.task-dir": lambda: partial(_work_task_dir, emit),
    }
    register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="work",
        handlers=handlers,
        default_handler=partial(_work_dashboard, emit),
    )
