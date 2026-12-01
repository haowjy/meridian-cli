"""Actions outside the shared escape grants never pass the Meridian tool as actions."""

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.command_resolution import resolve_invocation
from meridian.lib.harness.projections.permissions_claude import CLAUDE_USER_ALLOWS
from meridian.lib.mcp.server import prepare_command


@pytest.mark.parametrize(
    "path",
    [
        descriptor.command_path
        for descriptor in COMMAND_CATALOG.all_descriptors()
        if not descriptor.tool_allowed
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
            if not args:
                continue  # An empty tool request is help, not a root launch.
            try:
                prepare_command(args, tool_timeout_seconds=180)
            except ToolError:
                continue
            # A group with no default handler may implicitly show help.
            assert resolve_invocation(args).kind == "help", args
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


def test_claude_bash_and_tool_share_reads_but_not_escaping_actions() -> None:
    for args in (
        ["session", "log", "p1"],
        ["spawn", "context", "p1"],
        ["spawn", "show", "p1"],
        ["inbox", "list"],
        ["models", "list"],
        ["machine", "status"],
        ["sync", "status"],
    ):
        assert prepare_command(args, tool_timeout_seconds=180) == args
        assert f"Bash(meridian {' '.join(args[:2])} *)" in CLAUDE_USER_ALLOWS

    for args, path_length in (
        (["spawn", "-p", "task"], 1),
        (["spawn", "cancel", "p1"], 2),
        (["spawn", "log", "p1"], 2),
        (["work", "task-dir", "/tmp"], 2),
    ):
        assert prepare_command(args, tool_timeout_seconds=180) == args
        path = " ".join(args[:path_length])
        assert f"Bash(meridian {path} *)" not in CLAUDE_USER_ALLOWS


@pytest.mark.parametrize("tail", [[], ["--", "opaque"]])
def test_tool_wait_budget_precedes_harness_passthrough(tail: list[str]) -> None:
    args = ["spawn", "wait", "p1", "--timeout", "10", "--machine", "test-machine"]
    assert prepare_command([*args, *tail], tool_timeout_seconds=180) == [
        *args,
        "--tool-wait-budget-secs=165.0",
        *tail,
    ]


@pytest.mark.parametrize(
    "args",
    [
        ["doctor", "--prune"],
        ["doctor", "--global"],
        ["doctor", "--kill-orphans"],
        ["mars", "sync"],
        ["mars", "--root", "list", "sync"],
        ["mars", "models", "prompting"],
    ],
)
def test_tool_refuses_doctor_mutation_flags_and_other_mars_routes(args: list[str]) -> None:
    with pytest.raises(ToolError):
        prepare_command(args, tool_timeout_seconds=180)


@pytest.mark.parametrize(
    "args",
    [
        [],
        ["doctor"],
        ["task-dir", "set", "."],
        ["task-dir", "clear"],
        ["mars", "list"],
        ["mars", "--root", "/tmp", "models", "list"],
        ["mars", "check"],
    ],
)
def test_tool_allows_limited_command_forms(args: list[str]) -> None:
    assert prepare_command(args, tool_timeout_seconds=180) == (args or ["-h"])
