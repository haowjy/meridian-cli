"""The page map and footers `-h` prints, pointing at the shipped user docs.

`meridian.docs_location` finds the docs; `meridian.dev.lints` checks this map against them.
"""

from __future__ import annotations

from collections.abc import Sequence

from meridian.docs_location import doc_ref, docs_dir

DEFAULT_PAGE = ("reference/commands.md", None)

# Command-path prefix -> (page, section heading) that teaches it; the longest prefix wins.
COMMAND_PAGES: dict[tuple[str, ...], tuple[str, str | None]] = {
    ("spawn",): ("spawning.md", None),
    ("spawn", "subagents"): ("agents.md", "See your agents and pick a model for one run"),
    ("session",): ("reference/commands.md", "Sessions and history"),
    ("live",): ("spawning.md", "See which sessions are live"),
    ("dashboard",): ("dashboard.md", None),
    ("work",): ("work.md", None),
    ("task-dir",): ("work.md", None),
    ("scratch",): ("work.md", "Throwaway files go in the scratch folder"),
    ("statusline",): ("statusline.md", "Preview and customize"),
    ("statusline", "status"): ("statusline.md", "Install, check, or uninstall"),
    ("statusline", "install"): ("statusline.md", "Install, check, or uninstall"),
    ("statusline", "uninstall"): ("statusline.md", "Install, check, or uninstall"),
    ("config",): ("reference/configuration.md", None),
    ("context",): ("work.md", "Share context through git"),
    ("sync",): ("work.md", "Share context through git"),
    ("standing",): ("work.md", "Standing orders"),
    ("doctor",): ("reference/commands.md", "Configuration and diagnostics"),
    ("artifact",): ("work.md", "Show someone a page or a folder in a browser"),
    ("kg",): ("work.md", "Check the documents agents read and write"),
    ("qi",): ("work.md", "Check the documents agents read and write"),
    ("mermaid",): ("work.md", "Check the documents agents read and write"),
    ("completion",): ("getting-started.md", "Complete commands with Tab"),
    ("ext",): ("reference/extensions-and-mcp.md", "`meridian ext`"),
    ("hooks",): ("hooks.md", None),
    ("models",): ("reference/configuration.md", "Model catalog"),
    ("workspace",): ("work.md", "Workspace roots for sibling repos"),
    ("notify",): ("notifications.md", None),
    ("idle",): ("notifications.md", None),
    ("message",): ("messaging.md", None),
    ("inbox",): ("messaging.md", "The machine inbox"),
    ("machine",): ("messaging.md", "Reach another machine"),
    ("telemetry",): ("reference/commands.md", "Telemetry"),
    ("skills",): ("agents.md", "The bundled skills"),
    ("init",): ("getting-started.md", None),
    ("bootstrap",): ("getting-started.md", None),
}

# (topic, file) rows for the root `-h`.
TOPICS: tuple[tuple[str, str], ...] = (
    ("getting started", "getting-started.md"),
    ("delegating work", "spawning.md"),
    ("choosing agents and models", "agents.md"),
    ("work items and shared context", "work.md"),
    ("messages and machines", "messaging.md"),
    ("notifications", "notifications.md"),
    ("statuslines", "statusline.md"),
    ("dashboard", "dashboard.md"),
    ("harness notes", "harnesses.md"),
    ("hooks", "hooks.md"),
    ("commands and flags", "reference/commands.md"),
    ("configuration", "reference/configuration.md"),
    ("agent profile fields", "reference/agent-profile.md"),
    ("extensions and MCP", "reference/extensions-and-mcp.md"),
    ("troubleshooting", "troubleshooting.md"),
    ("upgrading", "upgrading.md"),
    ("uninstalling", "uninstalling.md"),
)


def page_for(command_path: Sequence[str]) -> tuple[str, str | None]:
    """The docs page for the longest registered prefix of ``command_path``."""

    for length in range(len(command_path), 0, -1):
        page = COMMAND_PAGES.get(tuple(command_path[:length]))
        if page is not None:
            return page
    return DEFAULT_PAGE


def command_footer(command_path: Sequence[str]) -> str:
    """One line naming the page that teaches ``command_path``; empty without docs."""

    if docs_dir() is None:
        return ""
    return f"Docs: {doc_ref(*page_for(command_path))}"


def root_footer() -> str:
    """The docs folder and the topic -> file map for the root `-h`."""

    root = docs_dir()
    if root is None:
        return ""
    width = max(len(topic) for topic, _file in TOPICS)
    rows = "\n".join(f"  {topic.ljust(width)}  {file}" for topic, file in TOPICS)
    return f"Docs: {root}/ (read a file when you need it)\n{rows}"
