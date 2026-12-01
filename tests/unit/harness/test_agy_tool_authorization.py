"""Actions outside the shared escape grants never pass the Meridian tool as actions."""

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.command_resolution import resolve_invocation
from meridian.lib.core.permission_policy import OUTSIDE_SANDBOX_COMMANDS
from meridian.lib.mcp.server import prepare_command


def _shared_grant(path: tuple[str, ...]) -> bool:
    command = ("meridian", *path)
    return any(
        command == (words := tuple(grant.command.split()))
        or (grant.match == "prefix" and command[: len(words)] == words)
        for grant in OUTSIDE_SANDBOX_COMMANDS
    )


@pytest.mark.parametrize(
    "path",
    [
        descriptor.command_path
        for descriptor in COMMAND_CATALOG.all_descriptors()
        if descriptor.effect == "acts" and not _shared_grant(descriptor.command_path)
    ],
    ids=lambda path: " ".join(path) or "root",
)
def test_tool_refuses_ungranted_actions(path: tuple[str, ...]) -> None:
    global_flags = (
        [],
        ["--json"],
        ["--format", "json"],
        ["--machine", "test-machine"],
        ["-C", "/tmp"],
        ["--project", "test-project"],
        ["--config", "/tmp/p21259-nonexistent.toml"],
        ["--harness", "claude"],
        ["--yes"],
        ["--json", "--json", "--yes"],
    )
    for flags in global_flags:
        for args in ([*flags, *path], [*path, *flags], [*flags, "--", *path]):
            with pytest.raises(ToolError):
                prepare_command(args, tool_timeout_seconds=180)
        for help_flag in ("-h", "--help", "--version", "-v"):
            for args in (
                [*flags, help_flag, *path],
                [*flags, *path, help_flag],
                [*flags, *path, help_flag, "--advanced"],
                [*flags, *path, "--", help_flag],
            ):
                if path == ("mars",) and args[len(flags)] == "mars":
                    with pytest.raises(ToolError):
                        prepare_command(args, tool_timeout_seconds=180)
                    continue
                try:
                    prepare_command(args, tool_timeout_seconds=180)
                except ToolError:
                    continue
                # Help/version may pass, never an action disguised by those flags.
                assert resolve_invocation(args).kind in {"help", "version"}, args
