"""CLI command handlers for report.* operations."""

from collections.abc import Callable
from functools import partial
from typing import Annotated, Any

from cyclopts import Parameter

from meridian.cli.ext_registration import register_extension_cli_group
from meridian.cli.invocation import Emitter, emit
from meridian.cli.params import INSPECT_REF_FORMS, Target
from meridian.cli.utils import (
    resolve_cli_observer_context,
    resolve_cli_project_root,
)
from meridian.lib.extensions.registry import get_command_registry
from meridian.lib.machines.caller import require_own_session


def _report_show(
    emit: Emitter,
    spawn: Annotated[
        str | None,
        Target,
        Parameter(name="--spawn", help=f"Spawn whose report to show: {INSPECT_REF_FORMS}."),
    ] = None,
    observe: Annotated[
        bool,
        Parameter(
            name="--observe",
            help="Consume the terminal result. Use --no-observe for a pure read.",
        ),
    ] = True,
) -> None:
    from meridian.lib.ops.report import ReportShowInput, report_show_sync

    if spawn is None:
        require_own_session("`spawn report show`")
    project_root = resolve_cli_project_root()
    result = report_show_sync(
        ReportShowInput(
            spawn_id=spawn,
            observe=observe,
            project_root=project_root.as_posix(),
        ),
        # The caller ID also resolves the no-argument form; payload.observe still
        # decides whether showing the report consumes it.
        ctx=resolve_cli_observer_context(observe=True),
    )
    emit(result)


def _report_search(
    emit: Emitter,
    query: Annotated[
        str,
        Parameter(help="Case-insensitive text query."),
    ] = "",
    spawn: Annotated[
        str | None,
        Target,
        Parameter(
            name="--spawn",
            help=(
                f"Search only this spawn's reports: {INSPECT_REF_FORMS}. Omit to search your "
                "own inside a spawn, else every report in the project."
            ),
        ),
    ] = None,
    limit: Annotated[
        int,
        Parameter(name="--limit", help="Maximum number of matching reports to return."),
    ] = 20,
) -> None:
    from meridian.lib.ops.report import ReportSearchInput, report_search_sync

    emit(
        report_search_sync(
            ReportSearchInput(
                query=query,
                spawn_id=spawn,
                limit=limit,
            )
        )
    )


def register_report_commands(app: Any) -> None:
    handlers: dict[str, Callable[[], Callable[..., None]]] = {
        "meridian.report.show": lambda: partial(_report_show, emit),
        "meridian.report.search": lambda: partial(_report_search, emit),
    }
    register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="report",
        handlers=handlers,
        command_help_epilogues={
            "meridian.report.show": (
                "Inside a Meridian spawn, showing a terminal report consumes its pending "
                "completion notice, including when output is piped or redirected. Use "
                "--no-observe for a pure read.\n\nExample:\n\n"
                "  meridian spawn report show p107\n"
            ),
            "meridian.report.search": ('Example:\n\n  meridian spawn report search "auth bug"\n'),
        },
    )
