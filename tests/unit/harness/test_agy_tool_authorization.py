"""Actions outside the shared escape grants never pass the Meridian tool as actions."""

import pytest
from mcp.server.fastmcp.exceptions import ToolError

from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.command_resolution import resolve_invocation
from meridian.lib.harness.projections.permissions_claude import CLAUDE_USER_ALLOWS
from meridian.lib.mcp.server import prepare_command


def test_tool_refuses_ungranted_catalog_actions() -> None:
    for descriptor in COMMAND_CATALOG.all_descriptors():
        if descriptor.tool_allowed:
            continue
        args = list(descriptor.command_path) or ["--json"]
        try:
            prepare_command(args, tool_timeout_seconds=180)
        except ToolError:
            continue
        # A group with no default handler may implicitly show help.
        assert resolve_invocation(args).kind == "help", args


@pytest.mark.parametrize(
    ("args", "kind"),
    [
        (["--json", "session", "repair"], None),
        (["session", "repair", "--json"], None),
        (["--format", "json", "session", "repair"], None),
        (["session", "repair", "--machine", "test-machine"], None),
        (["--project", "test-project", "--", "session", "repair"], None),
        (["session", "repair", "--config", "/tmp/no-meridian-config.toml"], None),
        (["--harness", "claude", "session", "repair"], None),
        (["--yes", "--json", "--json", "session", "repair"], None),
        (["-C", "/tmp", "session", "repair"], None),
        (["-h", "session", "repair"], "help"),
        (["spawn", "cancel", "--help", "--advanced"], "help"),
        (["session", "--help", "--advanced"], "help"),
        (["work", "--help", "--advanced"], "help"),
        (["session", "repair", "--", "--help"], None),
        (["--version", "session", "repair"], "version"),
        (["session", "repair", "-v"], None),
        (["workspace", "--help"], "help"),
        (["doctor", "--help", "--advanced"], None),
        (["--help", "--advanced"], "help"),
        (["mars", "--help"], None),
        (["--help", "mars"], "help"),
        (["mars", "--", "--version"], None),
    ],
)
def test_tool_authorizes_parser_shapes(args: list[str], kind: str | None) -> None:
    if kind is None:
        with pytest.raises(ToolError):
            prepare_command(args, tool_timeout_seconds=180)
    else:
        assert prepare_command(args, tool_timeout_seconds=180) == ["--mode", "agent", *args]
        assert resolve_invocation(args).kind == kind


@pytest.mark.parametrize(
    ("args", "path_length", "bash_allowed"),
    [
        (["session", "log", "p1"], 2, True),
        (["spawn", "context", "p1"], 2, True),
        (["spawn", "show", "p1"], 2, True),
        (["inbox", "list"], 2, True),
        (["models", "list"], 2, True),
        (["machine", "status"], 2, True),
        (["sync", "status"], 2, True),
        (["spawn", "-p", "task"], 1, False),
        (["spawn", "cancel", "p1"], 2, False),
        (["spawn", "log", "p1"], 2, False),
        (["work", "task-dir", "/tmp"], 2, False),
    ],
)
def test_claude_bash_and_tool_share_reads_but_not_escaping_actions(
    args: list[str], path_length: int, bash_allowed: bool
) -> None:
    assert prepare_command(args, tool_timeout_seconds=180) == ["--mode", "agent", *args]
    path = " ".join(args[:path_length])
    assert (f"Bash(meridian {path} *)" in CLAUDE_USER_ALLOWS) is bash_allowed


@pytest.mark.parametrize("tail", [[], ["--", "opaque"]])
def test_tool_wait_budget_precedes_harness_passthrough(tail: list[str]) -> None:
    args = ["spawn", "wait", "p1", "--timeout", "10", "--machine", "test-machine"]
    assert prepare_command([*args, *tail], tool_timeout_seconds=180) == [
        "--mode",
        "agent",
        *args,
        "--tool-wait-budget-secs=165.0",
        *tail,
    ]


@pytest.mark.parametrize(
    ("args", "allowed"),
    [
        (["doctor", "--prune"], False),
        (["doctor", "--global"], False),
        (["doctor", "--kill-orphans"], False),
        (["mars", "sync"], False),
        (["mars", "--root", "list", "sync"], False),
        ([], True),
        (["doctor"], True),
        (["task-dir", "set", "."], True),
        (["task-dir", "clear"], True),
        (["mars", "list"], True),
        (["mars", "--user", "list"], True),
        (["mars", "--root", "/tmp", "models", "list"], True),
        (["mars", "check"], True),
        (["mars", "models", "prompting"], True),
    ],
)
def test_tool_allows_only_limited_command_forms(args: list[str], allowed: bool) -> None:
    if allowed:
        assert prepare_command(args, tool_timeout_seconds=180) == [
            "--mode",
            "agent",
            *(args or ["-h"]),
        ]
    else:
        with pytest.raises(ToolError):
            prepare_command(args, tool_timeout_seconds=180)
