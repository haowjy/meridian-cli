"""Where the shipped user docs are, and the pointers `-h` prints to them.

The wheel carries `docs/` (minus `atlas/` and `releasing.md`) as `meridian/docs/`; a source
checkout reads the repo's own `docs/`. Help text builds its footers here and nowhere else.
"""

from __future__ import annotations

from collections.abc import Sequence
from functools import lru_cache
from pathlib import Path

DEFAULT_PAGE = "reference/commands.md"

# Command-path prefix -> the one page (with anchor) that teaches it; the longest prefix wins.
COMMAND_PAGES: dict[tuple[str, ...], str] = {
    ("spawn",): "spawning.md",
    ("spawn", "subagents"): "agents.md#see-your-agents-and-pick-a-model-for-one-run",
    ("session",): "reference/commands.md#sessions-and-history",
    ("work",): "work.md",
    ("task-dir",): "work.md",
    ("config",): "reference/configuration.md",
    ("context",): "work.md#share-context-through-git",
    ("sync",): "work.md#share-context-through-git",
    ("doctor",): "troubleshooting.md",
    ("ext",): "reference/extensions-and-mcp.md#meridian-ext",
    ("hooks",): "hooks.md",
    ("models",): "reference/configuration.md#model-catalog",
    ("workspace",): "work.md#workspace-roots-for-sibling-repos",
    ("notify",): "notifications.md",
    ("idle",): "notifications.md",
    ("message",): "messaging.md",
    ("inbox",): "messaging.md#the-machine-inbox",
    ("machine",): "messaging.md#reach-another-machine",
    ("telemetry",): "reference/commands.md#telemetry",
    ("skills",): "agents.md#the-bundled-skills",
    ("init",): "getting-started.md",
    ("bootstrap",): "getting-started.md",
}

# (topic, file) rows for the root `-h`.
TOPICS: tuple[tuple[str, str], ...] = (
    ("getting started", "getting-started.md"),
    ("delegating work", "spawning.md"),
    ("choosing agents and models", "agents.md"),
    ("work items and shared context", "work.md"),
    ("messages and machines", "messaging.md"),
    ("notifications", "notifications.md"),
    ("harness notes", "harnesses.md"),
    ("hooks", "hooks.md"),
    ("commands and flags", "reference/commands.md"),
    ("configuration", "reference/configuration.md"),
    ("agent profile fields", "reference/agent-profile.md"),
    ("troubleshooting", "troubleshooting.md"),
    ("upgrading", "upgrading.md"),
)


@lru_cache(maxsize=1)
def docs_dir() -> Path | None:
    """The docs folder of the installed package, else of the source checkout."""

    package = Path(__file__).resolve().parents[1]
    for candidate in (package / "docs", package.parents[1] / "docs"):
        if (candidate / DEFAULT_PAGE).is_file():
            return candidate
    return None


def page_for(command_path: Sequence[str]) -> str:
    """The docs page for the longest registered prefix of ``command_path``."""

    for length in range(len(command_path), 0, -1):
        page = COMMAND_PAGES.get(tuple(command_path[:length]))
        if page is not None:
            return page
    return DEFAULT_PAGE


def doc_ref(page: str) -> str:
    """Where to read ``page`` (with anchor): the installed path, else its repo-relative path."""

    root = docs_dir()
    return f"{root}/{page}" if root is not None else f"docs/{page}"


def command_footer(command_path: Sequence[str]) -> str:
    """One line naming the page that teaches ``command_path``; empty without docs."""

    if docs_dir() is None:
        return ""
    return f"Docs: {doc_ref(page_for(command_path))}"


def root_footer() -> str:
    """The docs folder and the topic -> file map for the root `-h`."""

    root = docs_dir()
    if root is None:
        return ""
    width = max(len(topic) for topic, _file in TOPICS)
    rows = "\n".join(f"  {topic.ljust(width)}  {file}" for topic, file in TOPICS)
    return f"Docs: {root}/ (read a file when you need it)\n{rows}"
