"""Startup-cheap root help rendering for Meridian CLI."""

from __future__ import annotations

from dataclasses import dataclass

from meridian import __version__
from meridian.cli.command_groups import (
    AGENT_DESCRIPTION_OVERRIDES,
    AGENT_ROOT_COMMANDS,
    GROUP_DESCRIPTIONS,
    HIDDEN_ROOT_COMMANDS,
    HUMAN_ROOT_ORDER,
)
from meridian.cli.help_docs import root_footer
from meridian.cli.startup.catalog import COMMAND_CATALOG
from meridian.lib.core.types import HarnessId, harness_choices_text


@dataclass(frozen=True)
class Option:
    """Root help option row."""

    flags: str
    help: str
    agent: bool


OPTIONS: tuple[Option, ...] = (
    Option("-m, --model TEXT", "Model id or alias for primary harness.", False),
    Option(
        "--harness TEXT",
        f"Force harness id ({harness_choices_text()}).",
        False,
    ),
    Option("--format TEXT", "Set output format: text or json.", False),
    Option("--json", "Emit command output as JSON.", False),
    Option(
        "-C, --directory PATH",
        "Run in the project at this path instead of the working directory, as `git -C` does.",
        True,
    ),
    Option(
        "--project ID",
        (
            "Run in the project with this ID, as -C <the folder the local "
            "machine holds it in> would (not `message inbox --project-id`)."
        ),
        True,
    ),
    Option(
        "--machine NAME",
        "Run the command on a saved machine as if typed there (`meridian machine -h`); goes "
        "after the command words, but before `mars`. Paths are paths on that machine, except "
        "`--prompt-file` and `--reason-file`, read here; absolute `-f` prefers its file there, "
        "else a labelled copy from here; relative `-f` is there only, from its checkout root.",
        True,
    ),
    Option("--config TEXT", "Path to a user config TOML overlay.", False),
    Option("-h, --help", "Show this message and exit.", False),
    Option("-v, --version", "Show the application version.", False),
)

LAUNCH_EXAMPLES: tuple[tuple[str, str], ...] = (
    ("meridian -m MODEL", "Launch the primary harness"),
    ("meridian --continue c123", "Resume from ref"),
    ("meridian --fork p123", "Fork from ref"),
    ("meridian --fork-fresh p123 -m MODEL", "Fork and switch identity"),
    ("meridian --from c123", "Fresh session with prior context"),
    ("meridian --task-dir PATH", "Launch against a different edit directory"),
)

LAUNCH_REF_NOTES = (
    "  continue/fork refs: chat id (c123), spawn id (p123), "
    "or raw harness session id\n"
    "  --from refs: chat id (c123), spawn id (p123), or raw harness session id\n"
    "  --fork preserves agent/model/skills identity. --fork-fresh allows\n"
    "  identity changes and may reduce prompt-cache locality. --from starts\n"
    "  fresh with prior context as reference material only."
)

AGENT_ORIENTATION: tuple[str, ...] = (
    "Meridian lets you hand work to other agents instead of doing everything\n"
    "yourself. Launch a subagent on a slice of the task — a bulk read, a parallel\n"
    "fix, a stronger or cheaper model — and keep your own context for the parts\n"
    "that need your judgment. What each subagent does is recorded, so you can\n"
    "check a running spawn, read its result when it finishes, or pick up what an\n"
    "earlier agent already worked out.",
)

HUMAN_TAGLINE = "Multi-agent orchestration across Claude, Codex, and OpenCode."

QUICK_START_EXAMPLES: tuple[tuple[str, str], ...] = (
    ("meridian work path prompts/task.md", "resolve and write the prompt"),
    (
        "meridian spawn -a coder --prompt-file /absolute/work/path/prompts/task.md --bg",
        "paste the printed path literally",
    ),
    ("meridian spawn wait", ""),
    ("meridian mars models list", ""),
)


def _render_table(rows: tuple[tuple[str, str], ...] | list[tuple[str, str]]) -> str:
    width = max((len(left) for left, _right in rows), default=0)
    continuation_indent = " " * (2 + width + 2)
    rendered: list[str] = []
    for left, right in rows:
        if right:
            right_lines = right.split("\n")
            first = f"  {left.ljust(width)}  {right_lines[0]}"
            rest = [f"{continuation_indent}{line}" for line in right_lines[1:]]
            rendered.append("\n".join([first, *rest]))
        else:
            rendered.append(f"  {left}")
    return "\n".join(rendered)


def _human_command_names() -> list[str]:
    names = COMMAND_CATALOG.top_level_names() - HIDDEN_ROOT_COMMANDS
    ordered = [name for name in HUMAN_ROOT_ORDER if name in names]
    ordered.extend(sorted(names - set(ordered)))
    return ordered


def _command_rows(*, agent_mode: bool) -> list[tuple[str, str]]:
    names = list(AGENT_ROOT_COMMANDS) if agent_mode else _human_command_names()
    rows: list[tuple[str, str]] = []
    for name in names:
        description = GROUP_DESCRIPTIONS[name]
        if agent_mode:
            description = AGENT_DESCRIPTION_OVERRIDES.get(name, description)
        rows.append((name, description))
    return rows


def _option_rows(*, agent_mode: bool) -> list[tuple[str, str]]:
    return [(option.flags, option.help) for option in OPTIONS if not agent_mode or option.agent]


def render_root_help(*, agent_mode: bool) -> str:
    """Render root help text for the given mode."""

    sections = ["Usage: meridian [OPTIONS] [COMMAND]"]
    if agent_mode:
        sections.append("\n\n".join(AGENT_ORIENTATION))
    else:
        sections.append(HUMAN_TAGLINE)

    sections.append(f"Options:\n{_render_table(_option_rows(agent_mode=agent_mode))}")

    if not agent_mode:
        sections.append(
            f"Primary launch/resume:\n{_render_table(list(LAUNCH_EXAMPLES))}\n{LAUNCH_REF_NOTES}"
        )

    sections.append(f"Commands:\n{_render_table(_command_rows(agent_mode=agent_mode))}")

    if agent_mode:
        sections.append(f"Quick start:\n{_render_table(list(QUICK_START_EXAMPLES))}")
        sections.append(
            "For details on any command:\n"
            "  `meridian spawn -h`\n"
            "  `meridian work -h`\n"
            "  `meridian session -h`\n"
            "  `meridian context -h`"
        )
    else:
        harness_prefixes = "/".join(harness.value for harness in HarnessId)
        sections.append(
            f"Global harness selection: --harness (or prefix with {harness_prefixes})\n\n"
            "Bundled package manager: meridian mars ARGS...\n\n"
            'Run "meridian spawn -h" for subagent usage.\n\n'
            f"Version: {__version__}"
        )

    if footer := root_footer():
        sections.append(footer)

    return "\n\n".join(sections) + "\n"


__all__ = [
    "AGENT_DESCRIPTION_OVERRIDES",
    "AGENT_ROOT_COMMANDS",
    "GROUP_DESCRIPTIONS",
    "LAUNCH_EXAMPLES",
    "OPTIONS",
    "Option",
    "render_root_help",
]
