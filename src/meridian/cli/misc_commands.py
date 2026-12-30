"""Non-core command registrations for the main CLI router."""

from __future__ import annotations

import asyncio
import sys
from pathlib import Path
from typing import Annotated, Literal, cast

from cyclopts import App, Parameter

from meridian.cli.invocation import current_output_sink, emit, get_global_options
from meridian.cli.params import INSPECT_REF_FORMS, Target
from meridian.lib.core.types import harness_names_text


def _normalize_completion_shell(shell: str) -> Literal["bash", "zsh", "fish"]:
    normalized = shell.strip().lower()
    if normalized not in {"bash", "zsh", "fish"}:
        raise ValueError("Unsupported shell. Expected one of: bash, zsh, fish.")
    return cast("Literal['bash', 'zsh', 'fish']", normalized)


def register_misc_commands(
    *,
    app: App,
    completion_app: App,
    context_app: App,
    scratch_app: App,
    standing_app: App,
    live_app: App,
    dashboard_app: App,
    streaming_app: App,
    test_app: App,
) -> None:
    def _emit_completion(shell: str) -> None:
        normalized = _normalize_completion_shell(shell)
        print(app.generate_completion(shell=normalized))

    def completion_bash() -> None:
        _emit_completion("bash")

    def completion_zsh() -> None:
        _emit_completion("zsh")

    def completion_fish() -> None:
        _emit_completion("fish")

    def completion_install(
        shell: Annotated[
            str,
            Parameter(
                name="--shell",
                help="Shell to generate completion for (bash, zsh, or fish).",
            ),
        ] = "bash",
        output: Annotated[
            str | None,
            Parameter(
                name="--output",
                help="Optional file path where completion script is written.",
            ),
        ] = None,
        add_to_startup: Annotated[
            bool,
            Parameter(
                name="--add-to-startup",
                help="Append completion setup to shell startup files.",
            ),
        ] = False,
    ) -> None:
        normalized_shell = _normalize_completion_shell(shell)
        destination = app.install_completion(
            shell=normalized_shell,
            output=Path(output).expanduser() if output is not None else None,
            add_to_startup=add_to_startup,
        )
        emit({"shell": normalized_shell, "path": destination.as_posix()})

    def streaming_serve_cmd(
        prompt: Annotated[
            str,
            Parameter(name=["--prompt", "-p"], help="Initial prompt for the streaming run."),
        ] = "",
        harness: Annotated[
            str | None,
            Parameter(name="--harness", help=f"Harness id: {harness_names_text()}."),
        ] = None,
        model: Annotated[
            str | None,
            Parameter(name=["--model", "-m"], help="Optional model override."),
        ] = None,
        agent: Annotated[
            str | None,
            Parameter(name=["--agent", "-a"], help="Optional agent profile."),
        ] = None,
        debug: Annotated[
            bool,
            Parameter(name="--debug", help="Enable wire-level debug tracing."),
        ] = False,
    ) -> None:
        """Deprecated: use `meridian spawn` instead."""

        print(
            "meridian: `streaming serve` is deprecated; use `meridian spawn` instead.",
            file=sys.stderr,
        )
        options = get_global_options()
        resolved_harness = (harness or options.harness or "").strip()
        if not resolved_harness:
            raise ValueError("harness required: pass --harness")
        if not prompt.strip():
            raise ValueError("prompt required: pass --prompt")
        from meridian.cli.streaming_serve import streaming_serve

        asyncio.run(
            streaming_serve(
                harness=resolved_harness,
                prompt=prompt,
                model=model,
                agent=agent,
                debug=debug,
            )
        )

    def context_cmd(
        name: Annotated[
            str | None,
            Parameter(
                help=(
                    "Optional context name to print as an absolute path "
                    "(work = active work dir, kb, or work.archive)."
                ),
            ),
        ] = None,
        verbose: Annotated[
            bool,
            Parameter(
                name="--verbose",
                help="Show source/path/resolved details for each context.",
            ),
        ] = False,
    ) -> None:
        """Query configured context paths."""

        from meridian.lib.ops.context import ContextInput, context_dir_sync, context_sync

        if name is None:
            emit(context_sync(ContextInput(verbose=verbose)))
            return
        emit(context_dir_sync(name))

    def scratch_cmd() -> None:
        """Print this session's throwaway folder, creating it if it is missing."""

        from meridian.lib.ops.scratch import scratch_sync

        emit(scratch_sync())

    def standing_cmd(
        ref: Annotated[
            str | None,
            Target,
            Parameter(help=f"Session to answer for: {INSPECT_REF_FORMS}. Omit for your own."),
        ] = None,
    ) -> None:
        """Show the standing orders for you on this project, then your work item."""

        from meridian.lib.ops.standing import standing_sync

        output = standing_sync(ref)
        sink = current_output_sink()
        for warning in output.warnings:
            sink.warning(warning)
        emit(output)

    def live_cmd(
        details: Annotated[
            bool,
            Parameter(
                name="--details",
                help="Add each session's spawn, agent, harness, directory and attach command.",
            ),
        ] = False,
        all_projects: Annotated[
            bool,
            Parameter(
                name="--global",
                help="List every project on this machine, not only the current one.",
            ),
        ] = False,
    ) -> None:
        """Show this project's live primary sessions, or every project's with --global."""

        from meridian.lib.ops.live import LiveInput, live_sync

        emit(live_sync(LiveInput(details=details, all_projects=all_projects)))

    def dashboard_cmd(
        port: Annotated[
            int,
            Parameter(name="--port", help="Port on 127.0.0.1; 0 picks a free one."),
        ] = 42021,
        open_browser: Annotated[
            bool,
            Parameter(name="--open", help="Open the page in your browser."),
        ] = False,
    ) -> None:
        """Serve a read-only page of your work items and sessions on 127.0.0.1."""

        from meridian.dashboard.server import run
        from meridian.lib.machines.caller import named_project
        from meridian.lib.state.project_identity import resolve_project_identity, state_id

        named = named_project()
        run(
            port=port,
            open_browser=open_browser,
            project_id=state_id(resolve_project_identity(named)) if named else None,
        )

    completion_app.command(completion_bash, name="bash")
    completion_app.command(completion_zsh, name="zsh")
    completion_app.command(completion_fish, name="fish")
    completion_app.command(completion_install, name="install")
    streaming_app.command(streaming_serve_cmd, name="serve")
    context_app.default(context_cmd)
    scratch_app.default(scratch_cmd)
    standing_app.default(standing_cmd)
    live_app.default(live_cmd)
    dashboard_app.default(dashboard_cmd)
