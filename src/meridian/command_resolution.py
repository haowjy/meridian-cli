"""Resolve CLI dispatch for the entry point and outside-sandbox tools.

This composition boundary loads the CLI lazily: importing a harness must not build the
CLI app. Resolution prepares no runtime state and runs no handler.
"""

from __future__ import annotations

from collections.abc import Callable, Sequence
from contextlib import suppress
from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal

if TYPE_CHECKING:
    from meridian.cli.invocation import GlobalOptions
    from meridian.cli.startup.catalog import CommandDescriptor


@dataclass(frozen=True)
class ResolvedInvocation:
    args: list[str]
    options: GlobalOptions
    machine_name: str | None
    project_id: str | None
    kind: Literal["command", "help", "version", "mars"]
    command_path: tuple[str, ...]
    command: Callable[..., object] | None
    arguments: dict[str, object]
    help_advanced: bool = False

    @property
    def descriptor(self) -> CommandDescriptor | None:
        from meridian.cli.startup.catalog import COMMAND_CATALOG, VERSION_DESCRIPTOR

        if self.kind in {"help", "version"}:
            return VERSION_DESCRIPTOR
        return COMMAND_CATALOG.get(self.command_path)


def resolve_invocation(argv: Sequence[str], *, print_error: bool = False) -> ResolvedInvocation:
    from cyclopts import App
    from cyclopts.exceptions import CycloptsError, MissingArgumentError

    from meridian.cli import root_commands

    _ = root_commands  # Register root handlers, not the entry point.
    from meridian.cli import dispatch as cli
    from meridian.cli.app_tree import app
    from meridian.cli.argv_normalization import canonicalize_argv
    from meridian.cli.bootstrap import is_root_help_request
    from meridian.cli.command_groups import supports_advanced_help
    from meridian.cli.cyclopts_internals import parse_command

    args = canonicalize_argv(argv)
    cleaned, options, machine_name, project_id = cli.extract_global_options(args)
    mars = bool(cleaned and cleaned[0] == "mars")
    if not mars:
        cleaned, passthrough = cli.split_passthrough_args(cleaned)
        options = options.model_copy(update={"passthrough_args": passthrough})
    advanced = False
    if cli.is_help_request(cleaned) and "--advanced" in cleaned:
        first = cli.first_command_token(cleaned)
        advanced = supports_advanced_help(first or "")
        if advanced:
            cleaned = [arg for arg in cleaned if arg != "--advanced"]
        elif first is not None:
            raise SystemExit('error: Unknown option: "--advanced".')

    cli.validate_top_level_command(cleaned, global_harness=options.harness)
    cli.validate_workspace_subcommand(cleaned)
    command = None
    arguments: dict[str, object] = {}
    if mars:
        kind = "mars"
        path = ("mars",)
    elif is_root_help_request(cleaned):
        kind = "help"
        path = ()
    else:
        cli.register_commands_for_invocation(cleaned)
        names, _, _ = app.parse_commands(cleaned)
        path = tuple(names)
        kind = "command"
        from meridian.cli.startup.catalog import COMMAND_CATALOG
        from meridian.cli.startup.errors import emit_startup_error, prints_startup_error
        from meridian.cli.startup.policy import StartupErrorShape

        descriptor = COMMAND_CATALOG.get(path)
        shape = descriptor.startup_error if descriptor else StartupErrorShape.LEGACY
        json_mode = options.output.format == "json"
        parser_errors = print_error and not prints_startup_error(shape, json_mode=json_mode)
        try:
            command, arguments = parse_command(
                app, cleaned, print_error=parser_errors, exit_on_error=parser_errors
            )
            if isinstance(getattr(command, "__self__", None), App):
                kind = "version" if command.__name__ == "version_print" else "help"
                # Cyclopts otherwise accepts unknown help targets. Required values may
                # be absent, but misspelled commands/options must still be rejected.
                target = [
                    arg for arg in cleaned if arg not in {*app.help_flags, *app.version_flags}
                ]
                with suppress(MissingArgumentError):
                    parse_command(app, target, print_error=False, exit_on_error=False)
        except CycloptsError as exc:
            if print_error:
                if not emit_startup_error(shape, str(exc).strip(), json_mode=json_mode):
                    raise SystemExit(str(exc).strip()) from None
                raise SystemExit(1) from None
            raise
    return ResolvedInvocation(
        cleaned, options, machine_name, project_id, kind, path, command, arguments, advanced
    )
