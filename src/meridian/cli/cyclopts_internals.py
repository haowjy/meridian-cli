"""Typed boundary for the Cyclopts calls the CLI makes outside ``app(argv)``.

Verified against Cyclopts 4.10.2. Recheck these adapters when upgrading Cyclopts: its public
API does not expose help-panel assembly or group visibility, and types ``parse_args``'s
command only partly.
"""

from __future__ import annotations

from collections.abc import Callable, Sequence
from typing import TYPE_CHECKING, cast

if TYPE_CHECKING:
    from cyclopts import App, Group
    from cyclopts.help import HelpPanel


def assemble_help_panels(
    app: App,
    tokens: list[str],
    help_format: str,
) -> list[tuple[Group | None, HelpPanel]]:
    """Assemble Cyclopts help panels through its typed private method."""

    return app._assemble_help_panels(  # pyright: ignore[reportPrivateUsage, reportUnknownMemberType]  # Cyclopts has no public or fully typed panel-assembly API.
        tokens,
        help_format,
    )


def parse_command(
    app: App, tokens: Sequence[str], *, print_error: bool, exit_on_error: bool
) -> tuple[Callable[..., object], dict[str, object]]:
    """The command *tokens* name and the arguments given, by parameter name, without running
    it. Raises ``CycloptsError`` unless *exit_on_error*."""

    command, bound, _ = app.parse_args(  # pyright: ignore[reportUnknownVariableType, reportUnknownMemberType]  # The command's return type is unknown to Cyclopts.
        tokens, print_error=print_error, exit_on_error=exit_on_error
    )
    return cast("Callable[..., object]", command), dict(bound.arguments)


def replace_group_show(group: Group, show: bool | None) -> bool | None:
    """Set Cyclopts' raw group visibility and return its previous value."""

    previous: bool | None = group._show  # pyright: ignore[reportPrivateUsage]  # Group.show is read-only and loses the raw None state.
    object.__setattr__(group, "_show", show)
    return previous


__all__ = ["assemble_help_panels", "parse_command", "replace_group_show"]
