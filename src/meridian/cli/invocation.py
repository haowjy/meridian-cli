"""Per-invocation CLI options and output routing."""

from __future__ import annotations

import shutil
import sys
from collections.abc import Generator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from pathlib import Path
from typing import Never, Protocol

from pydantic import BaseModel, ConfigDict

from meridian.cli.mode import RenderMode
from meridian.cli.output import (
    CLIOutputProtocol,
    OutputConfig,
    OutputFormat,
    create_sink,
    flush_sink,
)
from meridian.cli.output import emit as emit_output
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.formatting import fit_tables_to
from meridian.lib.core.logging import warning_cache_scope
from meridian.lib.core.sink import OutputSink
from meridian.lib.core.util import FormatContext
from meridian.lib.state.saved_machines import SavedMachine


@dataclass(frozen=True)
class Forwarding:
    """The peer and its global CLI options, resolved before local project setup."""

    machine: SavedMachine
    options: tuple[str, ...]


class GlobalOptions(BaseModel):
    """Top-level options that apply to all commands."""

    model_config = ConfigDict(frozen=True, arbitrary_types_allowed=True)

    output: OutputConfig
    config_file: str | None = None
    harness: str | None = None
    yes: bool = False
    no_input: bool = False
    render_mode: RenderMode = "human"
    passthrough_args: tuple[str, ...] = ()
    sink: OutputSink | None = None
    explicit_format: OutputFormat | None = None
    project_root: Path | None = None
    """The root to install (``chdir``, ``MERIDIAN_PROJECT_DIR``): ``-C``'s, or the folder
    ``--project`` found when it is not the current project."""
    project_named: bool = False
    """The user named the project, by ``-C`` or ``--project``, whether or not a root is
    installed."""
    caller: RuntimeContext | None = None
    """The caller set aside by cross-project selection; never restored to the environment."""
    forwarding: Forwarding | None = None
    machine_is_here: bool = False
    """``--machine`` named this machine: a command that looks on every machine looks only here."""


class Emitter(Protocol):
    """Callable shape shared by command handlers that emit CLI results."""

    def __call__(
        self,
        payload: object,
        *,
        format_ctx: FormatContext | None = None,
    ) -> None: ...


_GLOBAL_OPTIONS: ContextVar[GlobalOptions] = ContextVar("_GLOBAL_OPTIONS")


def placed_by_session(options: GlobalOptions) -> bool:
    """Whether an agent session ran this command, not a person: from inside it, under a ``-C``
    that set the session aside (``caller``), or from another machine."""

    from meridian.lib.core.depth import is_managed_meridian_session
    from meridian.lib.machines.caller import machine_call_caller

    remote = machine_call_caller()
    return (
        is_managed_meridian_session()
        or options.caller is not None
        or (remote is not None and remote.spawn_id is not None)
    )


def get_global_options() -> GlobalOptions:
    """Return parsed global options for the current command."""

    try:
        return _GLOBAL_OPTIONS.get()
    except LookupError:
        raise RuntimeError("global CLI options accessed outside an invocation scope") from None


@contextmanager
def invocation_scope(options: GlobalOptions) -> Generator[None]:
    """Install *options* for one CLI invocation and restore the prior context."""

    # Text written to a terminal is fitted to it; a pipe, a file and JSON get every column.
    fit = options.output.format == "text" and sys.stdout.isatty()
    width = shutil.get_terminal_size().columns if fit else None
    with warning_cache_scope(), fit_tables_to(width):
        token = _GLOBAL_OPTIONS.set(options)
        try:
            yield
        finally:
            _GLOBAL_OPTIONS.reset(token)


def _resolve_sink(options: GlobalOptions) -> tuple[OutputSink, bool]:
    if options.sink is not None:
        return options.sink, False
    return create_sink(options.output), True


def current_output_sink() -> OutputSink:
    """Return the sink selected for the current invocation."""

    sink, _ = _resolve_sink(get_global_options())
    return sink


def emit(payload: object, *, format_ctx: FormatContext | None = None) -> None:
    """Write command output using current output format settings."""

    options = get_global_options()
    sink, flush_after = _resolve_sink(options)
    if isinstance(payload, CLIOutputProtocol):
        emit_output(
            payload.to_cli_output(format=options.output.format),
            sink=sink,
            format_ctx=format_ctx,
        )
    else:
        emit_output(payload, sink=sink, format_ctx=format_ctx)
    if flush_after:
        flush_sink(sink)


def emit_error(message: str, *, exit_code: int = 1, kind: str | None = None) -> Never:
    """Write a command error through the current sink and exit. *kind* is the error's kind
    for a caller that branches on it (``not_found``); JSON output only."""

    sink, flush_after = _resolve_sink(get_global_options())
    sink.error(message, exit_code=exit_code, kind=kind)
    if flush_after:
        flush_sink(sink)
    raise SystemExit(exit_code)


__all__ = [
    "Emitter",
    "GlobalOptions",
    "current_output_sink",
    "emit",
    "emit_error",
    "get_global_options",
    "invocation_scope",
    "placed_by_session",
]
