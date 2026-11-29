from __future__ import annotations

import json
import shlex
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path

from meridian.lib.core.permission_policy import (
    INBOX_PLATFORM_COMMAND,
    MESSAGE_PLATFORM_COMMAND,
    SPAWN_PLATFORM_COMMAND,
)
from meridian.lib.harness.codex_rollout import resolve_codex_home
from meridian.lib.launch.launch_types import CodexRuntimeResolution
from meridian.lib.platform.atomic import AtomicReplaceDurabilityError, atomic_write_text


def _rules_content(command: str) -> str:
    return "".join(
        (
            "# This file is owned and rewritten by Meridian.\n",
            f'prefix_rule(pattern={json.dumps(shlex.split(command))}, decision="allow")\n',
        )
    )


@dataclass(frozen=True)
class RulesFile:
    name: str
    command: str

    @property
    def content(self) -> str:
        return _rules_content(self.command)


MERIDIAN_RULES_FILE_CONTENT = _rules_content(SPAWN_PLATFORM_COMMAND.command)

# One file per command in ``OUTSIDE_SANDBOX_COMMANDS``. Every Codex launch writes all of
# them, whatever its policy: Codex has no per-launch rule, so each file reaches every Codex
# session using that home anyway. ``meridian.rules`` also lets out ``spawn done`` and
# ``rearm``. Meridian never removes a rules file, including the
# ``meridian-spawn-done.rules`` and ``meridian-spawn-rearm.rules`` that 0.29.3 wrote.
#
# A file's content never changes once a release has written it: a build rewrites a file
# whose bytes differ from its own, so two builds disagreeing about one file swap it back
# and forth, and the older build never writes a file it doesn't know. A new grant is a
# new file.
RULES_FILES: tuple[RulesFile, ...] = (
    RulesFile("meridian.rules", SPAWN_PLATFORM_COMMAND.command),
    RulesFile("meridian-message.rules", MESSAGE_PLATFORM_COMMAND.command),
    RulesFile("meridian-inbox.rules", INBOX_PLATFORM_COMMAND.command),
)


def _and_join(names: list[str]) -> str:
    return names[0] if len(names) == 1 else f"{', '.join(names[:-1])} and {names[-1]}"


# How the lines that tell a user what the files do name them and their commands.
ESCAPING_COMMANDS_TEXT = _and_join([f"`{file.command}`" for file in RULES_FILES])
RULES_FILES_TEXT = _and_join([file.name for file in RULES_FILES])


def _ensure_rules_file(rules_dir: Path, file: RulesFile) -> str | None:
    """Write one file when its bytes differ; the error text when it can't be written."""

    path = rules_dir / file.name
    try:
        try:
            if path.read_bytes() == file.content.encode():
                return None
        except FileNotFoundError:
            pass
        atomic_write_text(path, file.content)
    except AtomicReplaceDurabilityError:
        # The rename committed. A directory fsync failure weakens crash durability but
        # does not leave this launch without the rule it is about to use.
        return None
    except OSError as error:
        return str(error)
    return None


def ensure_codex_meridian_rules(
    launch_env: Mapping[str, str],
    *,
    child_cwd: Path,
) -> CodexRuntimeResolution:
    """Atomically project ``RULES_FILES`` into the launch environment's Codex home.

    ``rules_file_path`` names the first of them; ``rules_file_error`` is the first failure
    among them.
    """

    codex_home = resolve_codex_home(launch_env)
    if not codex_home.is_absolute():
        codex_home = child_cwd / codex_home
    try:
        resolved_home = codex_home.resolve()
    except OSError as error:
        return CodexRuntimeResolution(
            rules_file_path=(codex_home / "rules" / RULES_FILES[0].name).as_posix(),
            rules_file_error=str(error),
        )
    rules_dir = resolved_home / "rules"
    results = [(file.name, _ensure_rules_file(rules_dir, file)) for file in RULES_FILES]
    errors = [error for _, error in results if error is not None]
    return CodexRuntimeResolution(
        rules_file_path=(rules_dir / RULES_FILES[0].name).as_posix(),
        rules_file_error=errors[0] if errors else None,
        rules_files_in_place=tuple(name for name, error in results if error is None),
    )


__all__ = [
    "ESCAPING_COMMANDS_TEXT",
    "MERIDIAN_RULES_FILE_CONTENT",
    "RULES_FILES",
    "RULES_FILES_TEXT",
    "ensure_codex_meridian_rules",
]
