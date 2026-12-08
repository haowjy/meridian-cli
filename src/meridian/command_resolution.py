"""Resolve CLI dispatch for the entry point and outside-sandbox tools.

This composition boundary loads the CLI lazily: importing a harness must not build the
CLI app. Resolution prepares no runtime state and runs no handler.
"""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal

if TYPE_CHECKING:
    from meridian.cli.invocation import GlobalOptions
    from meridian.cli.startup.catalog import CommandDescriptor


class InvocationResolutionError(Exception):
    """A resolution failure, left to the caller to render in its startup shape."""

    def __init__(
        self, message: str, descriptor: CommandDescriptor | None, *, json_mode: bool = False
    ) -> None:
        super().__init__(message)
        self.descriptor = descriptor
        self.json_mode = json_mode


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


def _mars_command_path(args: Sequence[str]) -> tuple[str, ...]:
    """Resolve known passthrough routes without treating option values as commands."""

    from meridian.cli.startup.catalog import COMMAND_CATALOG

    path = ("mars",)
    words = iter(args)
    for word in words:
        if word == "--root":
            next(words, None)
            continue
        if word in {"--user", "--json"} or word.startswith("--root="):
            continue
        candidate = (*path, word)
        if COMMAND_CATALOG.get(candidate) is None:
            break
        path = candidate
    return path


# Deprecated in 0.35.x; remove in 0.37.0 (see cli/.context/TODO).
_DEPRECATED_ADVANCED_HELP_GROUPS = frozenset({"session", "work"})


def resolve_invocation(argv: Sequence[str]) -> ResolvedInvocation:
    from cyclopts import App
    from cyclopts.exceptions import CycloptsError

    from meridian.cli import root_commands

    _ = root_commands  # Register root handlers, not the entry point.
    from meridian.cli import dispatch as cli
    from meridian.cli.app_tree import app
    from meridian.cli.argv_normalization import canonicalize_argv
    from meridian.cli.bootstrap import is_root_help_request
    from meridian.cli.command_groups import supports_advanced_help
    from meridian.cli.cyclopts_internals import parse_command
    from meridian.cli.startup.catalog import COMMAND_CATALOG
    from meridian.cli.startup.classify import classify_invocation

    args = canonicalize_argv(argv)
    try:
        cleaned, options, machine_name, project_id = cli.extract_global_options(args)
    except (ValueError, SystemExit) as exc:
        json_mode = "--json" in args
        if "--format" in args:
            index = args.index("--format")
            json_mode = json_mode or any(
                value.lower() == "json" for value in args[index + 1 : index + 2]
            )
        raise InvocationResolutionError(
            str(exc), classify_invocation(args, COMMAND_CATALOG), json_mode=json_mode
        ) from exc
    mars = bool(cleaned and cleaned[0] == "mars")
    if not mars:
        cleaned, passthrough = cli.split_passthrough_args(cleaned)
        options = options.model_copy(update={"passthrough_args": passthrough})
    advanced = False
    if cli.is_help_request(cleaned) and "--advanced" in cleaned:
        first = cli.first_command_token(cleaned)
        advanced = supports_advanced_help(first or "")
        if advanced or first in _DEPRECATED_ADVANCED_HELP_GROUPS:
            cleaned = [arg for arg in cleaned if arg != "--advanced"]
        elif first is not None:
            raise InvocationResolutionError('error: Unknown option: "--advanced".', None)

    try:
        cli.validate_top_level_command(cleaned, global_harness=options.harness)
        cli.validate_workspace_subcommand(cleaned)
    except ValueError as exc:
        raise InvocationResolutionError(str(exc), None) from exc
    command = None
    arguments: dict[str, object] = {}
    if mars:
        kind = "mars"
        path = _mars_command_path(cleaned[1:])
    elif is_root_help_request(cleaned):
        kind = "help"
        path = ()
    else:
        cli.register_commands_for_invocation(cleaned)
        names, _, _ = app.parse_commands(cleaned)
        path = tuple(names)
        kind = "command"
        descriptor = COMMAND_CATALOG.get(path)
        try:
            command, arguments = parse_command(app, cleaned, print_error=False, exit_on_error=False)
            if isinstance(getattr(command, "__self__", None), App):
                kind = "version" if command.__name__ == "version_print" else "help"
        except CycloptsError as exc:
            raise InvocationResolutionError(
                str(exc).strip(), descriptor, json_mode=options.output.format == "json"
            ) from exc
    return ResolvedInvocation(
        cleaned, options, machine_name, project_id, kind, path, command, arguments, advanced
    )
