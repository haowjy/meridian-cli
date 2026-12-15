"""Preview and manage the bundled harness statuslines."""

from __future__ import annotations

import sys
from dataclasses import asdict
from typing import Annotated, Literal

from cyclopts import App, Parameter

from meridian.cli.invocation import emit, emit_error, get_global_options
from meridian.lib.core.depth import is_managed_meridian_session
from meridian.lib.statusline.fast_config import load_fast_statusline_config
from meridian.lib.statusline.install import (
    get_statusline_statuses,
    install_statuslines,
    uninstall_statuslines,
)


def statusline() -> None:
    """Open the customizer in a terminal, or show status."""
    options = get_global_options()
    if (
        not options.no_input
        and options.output.format != "json"
        and not is_managed_meridian_session()
        and sys.stdin.isatty()
        and sys.stdout.isatty()
    ):
        from meridian.cli.statusline_tui import run_customizer

        run_customizer()
    else:
        status()


def status() -> None:
    """Show installation status and the configured segments."""
    harnesses = get_statusline_statuses()
    segments = load_fast_statusline_config().segments
    if get_global_options().output.format == "json":
        emit({"harnesses": [asdict(harness) for harness in harnesses], "segments": segments})
        return

    lines = [f"Segments: {', '.join(segments) or '(none)'}"]
    for harness in harnesses:
        lines.append(f"{harness.harness}: {harness.state.replace('_', ' ')}")
        if harness.settings_path is not None:
            if harness.harness == "pi":
                lines.append(f"  {harness.settings_path}")
            else:
                backup = "backup saved" if harness.has_backup else "no backup"
                lines.append(f"  {harness.settings_path} ({backup})")
        lines.append(f"  {harness.detail}")
    emit("\n".join(lines))


type _Target = Annotated[
    Literal["all", "claude", "agy", "pi"],
    Parameter(help="Choose a harness, or all detected harnesses."),
]


def _change(harness: str, *, install: bool) -> None:
    if get_global_options().harness is not None:
        emit_error("Put --harness after the statusline subcommand.", exit_code=2)
    action = install_statuslines if install else uninstall_statuslines
    results = action(None if harness == "all" else (harness,))
    if get_global_options().output.format == "json":
        emit({"harnesses": [asdict(result) for result in results]})
    else:
        emit("\n".join(f"{r.harness}: {r.outcome.replace('_', ' ')} — {r.detail}" for r in results))
    if any(result.outcome == "error" for result in results):
        raise SystemExit(1)


def install(*, harness: _Target = "all") -> None:
    """Install Meridian's statuslines, saving prior Claude and agy settings."""
    _change(harness, install=True)


def uninstall(*, harness: _Target = "all") -> None:
    """Uninstall Meridian's statuslines and restore saved settings."""
    _change(harness, install=False)


def render(
    *,
    harness: Annotated[
        Literal["claude", "agy"],
        Parameter(help="Harness supplying a statusline JSON payload on stdin."),
    ],
) -> None:
    """Render one statusline from a harness payload on stdin."""
    from meridian.lib.statusline.render import run_render_fast_path

    raise SystemExit(run_render_fast_path(("--harness", harness)))


def register_statusline_commands(app: App) -> None:
    app.default(statusline)
    app.command(status)
    app.command(install)
    app.command(uninstall)
    app.command(render)
