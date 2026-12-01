"""Where the shipped user docs are, and the pointers `-h` prints to them.

The wheel carries `docs/` (minus `atlas/` and `releasing.md`) as `meridian/docs/`; a source
checkout reads the repo's own `docs/`. Help text builds its footers here and nowhere else.
"""

from __future__ import annotations

from collections.abc import Sequence
from functools import lru_cache
from pathlib import Path

DEFAULT_PAGE = "commands.md"

# Command-path prefix -> the one page (with anchor) that teaches it; the longest prefix wins.
COMMAND_PAGES: dict[tuple[str, ...], str] = {
    ("spawn",): "commands.md#spawning--monitoring",
    (
        "spawn",
        "subagents",
    ): "configuration/mars.md#choosing-the-models-an-agent-runs-on",
    ("session",): "commands.md#reports--sessions",
    ("work",): "commands.md#work-items",
    ("task-dir",): "commands.md#work-items",
    ("config",): "configuration.md",
    ("context",): "commands.md#context",
    ("sync",): "commands.md#context-sync",
    ("doctor",): "troubleshooting.md",
    ("ext",): "extensions.md",
    ("hooks",): "hooks.md",
    ("models",): "configuration/model-catalog.md",
    ("workspace",): "configuration/workspace.md",
    ("notify",): "commands.md#notifications--idle-sessions",
    ("idle",): "commands.md#notifications--idle-sessions",
    ("message",): "commands.md#the-machine-inbox",
    ("inbox",): "commands.md#the-machine-inbox",
    ("machine",): "commands.md#machines",
    ("telemetry",): "commands.md#telemetry",
    ("skills",): "commands.md#bundled-meridian-skills",
    ("init",): "getting-started.md",
    ("bootstrap",): "getting-started.md",
}

# (topic, file) rows for the root `-h`.
TOPICS: tuple[tuple[str, str], ...] = (
    ("getting started", "getting-started.md"),
    ("commands and flags", "commands.md"),
    ("configuration", "configuration.md"),
    (
        "choosing an agent's models",
        "configuration/mars.md#choosing-the-models-an-agent-runs-on",
    ),
    ("agent profiles", "agent-profiles.md"),
    ("hooks", "hooks.md"),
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


def command_footer(command_path: Sequence[str]) -> str:
    """One line naming the page that teaches ``command_path``; empty without docs."""

    root = docs_dir()
    if root is None:
        return ""
    return f"Docs: {root}/{page_for(command_path)}"


def root_footer() -> str:
    """The docs folder and the topic -> file map for the root `-h`."""

    root = docs_dir()
    if root is None:
        return ""
    width = max(len(topic) for topic, _file in TOPICS)
    rows = "\n".join(f"  {topic.ljust(width)}  {file}" for topic, file in TOPICS)
    return f"Docs: {root}/ (read a file when you need it)\n{rows}"
