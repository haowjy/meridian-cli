"""Bootstrap helpers for meridian CLI startup behavior."""

from __future__ import annotations

import os
import sys
from collections.abc import Callable, Generator, Iterator, Sequence
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from meridian.cli.mode import RenderMode, parse_render_mode
from meridian.cli.startup.policy import BootstrapPlan, StateRequirement
from meridian.lib.cli_args import TOP_LEVEL_VALUE_FLAGS
from meridian.lib.core.depth import is_managed_meridian_session
from meridian.lib.core.types import HarnessId

_TOP_LEVEL_BOOL_FLAGS = frozenset(
    {
        "--help",
        "-h",
        "--version",
        "-v",
        "--verbose",
        "--json",
        "--no-json",
        "--yes",
        "--no-yes",
        "--no-input",
        "--no-no-input",
        "--yolo",
        "--no-yolo",
        "--dry-run",
        "--no-dry-run",
        "--ignore-direnv",
        "--no-ignore-direnv",
    }
)
HARNESS_SHORTCUT_NAMES = frozenset(harness.value for harness in HarnessId)


@dataclass(frozen=True)
class ParsedGlobalOptions:
    output_format: str
    config_file: str | None
    harness: str | None
    yes: bool
    no_input: bool
    output_explicit: bool
    forced_render_mode: RenderMode | None
    directory: str | None
    project_id: str | None = None
    machine: str | None = None
    taken: tuple[tuple[str, int, int], ...] = ()
    """Each global option removed from the argv: its name and the ``[start, end)`` of its
    tokens."""


def iter_positional_tokens(argv: Sequence[str]) -> Iterator[tuple[int, str]]:
    """Yield command-position tokens before the passthrough separator."""

    stop = next((index for index, token in enumerate(argv) if token == "--"), len(argv))
    index = 0
    while index < stop:
        token = argv[index]
        if not token.startswith("-"):
            yield index, token
            index += 1
            continue
        if "=" in token:
            index += 1
            continue
        if token in _TOP_LEVEL_BOOL_FLAGS:
            index += 1
            continue
        if token in TOP_LEVEL_VALUE_FLAGS:
            index += 2
            continue
        index += 1


def _first_positional_token_with_index(argv: Sequence[str]) -> tuple[int, str] | None:
    return next(iter_positional_tokens(argv), None)


def _first_positional_token(argv: Sequence[str]) -> str | None:
    resolved = _first_positional_token_with_index(argv)
    if resolved is None:
        return None
    _, token = resolved
    return token


def first_positional_token(argv: Sequence[str]) -> str | None:
    return _first_positional_token(argv)


def split_passthrough_args(argv: Sequence[str]) -> tuple[list[str], tuple[str, ...]]:
    """Split args at ``--`` so cyclopts never sees passthrough tokens."""

    if "--" not in argv:
        return list(argv), ()
    sep_idx = list(argv).index("--")
    return list(argv[:sep_idx]), tuple(argv[sep_idx + 1 :])


def _select_harness(selected: str | None, requested: str) -> str:
    if selected is not None and selected != requested:
        raise SystemExit(f"Conflicting harness selections: '{selected}' and '{requested}'.")
    return requested


def extract_global_options(
    argv: Sequence[str],
    *,
    normalize_output_format: Callable[[str | None, bool], str],
) -> tuple[list[str], ParsedGlobalOptions]:
    json_mode = False
    output_format: str | None = None
    config_file: str | None = None
    harness: str | None = None
    directory: str | None = None
    project_id: str | None = None
    machine: str | None = None
    yes = False
    no_input = False
    output_explicit = False
    forced_render_mode: RenderMode | None = None
    cleaned: list[str] = []
    taken: list[tuple[str, int, int]] = []

    # The `mars` command's arguments are its own. Found over the whole argv, which knows the
    # value flags: `mars` as a value (`-p mars`) is no command.
    command = _first_positional_token_with_index(argv)
    mars_at = command[0] if command is not None and command[1] == "mars" else None

    statusline_at = command[0] if command is not None and command[1] == "statusline" else None

    index = start = kept = 0
    while True:
        # A step that moved past tokens and kept none removed a global option.
        if index > start and len(cleaned) == kept:
            taken.append((argv[start].partition("=")[0], start, index))
        if index >= len(argv):
            break
        start, kept = index, len(cleaned)
        arg = argv[index]
        if arg == "--" or index == mars_at:
            cleaned.extend(argv[index:])
            break
        if arg == "--json":
            json_mode = True
            output_explicit = True
            index += 1
            continue
        if arg == "--no-json":
            output_explicit = True
            index += 1
            continue
        if arg == "--format":
            if index + 1 >= len(argv):
                raise SystemExit("--format requires a value")
            output_format = argv[index + 1]
            output_explicit = True
            index += 2
            continue
        if arg.startswith("--format="):
            output_format = arg.partition("=")[2]
            output_explicit = True
            index += 1
            continue
        if arg == "--config":
            if index + 1 >= len(argv):
                raise SystemExit("--config requires a value")
            config_file = argv[index + 1].strip()
            if not config_file:
                raise SystemExit("--config requires a non-empty value")
            index += 2
            continue
        if arg.startswith("--config="):
            config_file = arg.partition("=")[2].strip()
            if not config_file:
                raise SystemExit("--config requires a non-empty value")
            index += 1
            continue
        if arg in {"-C", "--directory"}:
            if index + 1 >= len(argv):
                raise SystemExit(f"{arg} requires a value")
            directory = argv[index + 1].strip()
            if not directory:
                raise SystemExit(f"{arg} requires a non-empty value")
            index += 2
            continue
        if arg.startswith("--directory="):
            directory = arg.partition("=")[2].strip()
            if not directory:
                raise SystemExit("--directory requires a non-empty value")
            index += 1
            continue
        if arg == "--project":
            if index + 1 >= len(argv):
                raise SystemExit("--project requires a value")
            project_id = argv[index + 1].strip()
            if not project_id:
                raise SystemExit("--project requires a non-empty value")
            index += 2
            continue
        if arg.startswith("--project="):
            project_id = arg.partition("=")[2].strip()
            if not project_id:
                raise SystemExit("--project requires a non-empty value")
            index += 1
            continue
        if arg == "--machine":
            if index + 1 >= len(argv):
                raise SystemExit("--machine requires a value")
            machine = argv[index + 1].strip()
            if not machine:
                raise SystemExit("--machine requires a non-empty value")
            index += 2
            continue
        if arg.startswith("--machine="):
            machine = arg.partition("=")[2].strip()
            if not machine:
                raise SystemExit("--machine requires a non-empty value")
            index += 1
            continue
        if (
            statusline_at is not None
            and index > statusline_at
            and (arg == "--harness" or arg.startswith("--harness="))
        ):
            # This flag selects a statusline target, not a harness to launch.
            end = index + (2 if arg == "--harness" else 1)
            cleaned.extend(argv[index:end])
            index = end
            continue
        if arg == "--harness":
            if index + 1 >= len(argv):
                raise SystemExit("--harness requires a value")
            requested_harness = argv[index + 1].strip()
            if not requested_harness:
                raise SystemExit("--harness requires a non-empty value")
            harness = _select_harness(harness, requested_harness)
            index += 2
            continue
        if arg.startswith("--harness="):
            requested_harness = arg.partition("=")[2].strip()
            if not requested_harness:
                raise SystemExit("--harness requires a non-empty value")
            harness = _select_harness(harness, requested_harness)
            index += 1
            continue
        if arg == "--yes":
            yes = True
            index += 1
            continue
        if arg == "--no-yes":
            index += 1
            continue
        if arg == "--no-input":
            no_input = True
            index += 1
            continue
        if arg == "--no-no-input":
            index += 1
            continue
        if arg == "--mode":
            if index + 1 >= len(argv):
                raise SystemExit("--mode requires a value")
            parsed_mode = parse_render_mode(argv[index + 1])
            if forced_render_mode is not None and parsed_mode != forced_render_mode:
                raise SystemExit("Cannot combine conflicting --mode values.")
            forced_render_mode = parsed_mode
            index += 2
            continue
        if arg.startswith("--mode="):
            parsed_mode = parse_render_mode(arg.partition("=")[2])
            if forced_render_mode is not None and parsed_mode != forced_render_mode:
                raise SystemExit("Cannot combine conflicting --mode values.")
            forced_render_mode = parsed_mode
            index += 1
            continue
        if arg == "--verbose" and _first_positional_token(cleaned) is None:
            index += 1
            continue

        cleaned.append(arg)
        index += 1

    if directory is not None and project_id is not None:
        raise SystemExit(
            "--project and -C both name the project: give one, -C <path> or --project <id>"
        )

    shortcut = _first_positional_token_with_index(cleaned)
    if shortcut is not None:
        shortcut_index, shortcut_value = shortcut
        if shortcut_value in HARNESS_SHORTCUT_NAMES:
            harness = _select_harness(harness, shortcut_value)
            del cleaned[shortcut_index]

    return cleaned, ParsedGlobalOptions(
        output_format=normalize_output_format(output_format, json_mode),
        config_file=config_file,
        harness=harness,
        directory=directory,
        project_id=project_id,
        machine=machine,
        yes=yes,
        no_input=no_input,
        output_explicit=output_explicit,
        forced_render_mode=forced_render_mode,
        taken=tuple(taken),
    )


def validate_top_level_command(
    argv: Sequence[str],
    *,
    known_commands: set[str],
    global_harness: str | None = None,
) -> None:
    candidate = _first_positional_token(argv)
    if candidate is None:
        return
    if candidate in known_commands:
        return
    if global_harness is not None:
        return
    raise ValueError(f"error: Unknown command: {candidate}")


def is_root_help_request(argv: Sequence[str]) -> bool:
    if not any(token in {"--help", "-h"} for token in argv):
        return False
    return _first_positional_token(argv) is None


def maybe_bootstrap_runtime_state(
    *,
    plan: BootstrapPlan | None,
) -> Path | None:
    """Prepare startup state according to catalog policy and return project root.

    The return value lets the CLI reuse the first project-root resolution for
    downstream startup work instead of resolving it again. A managed session's
    primary already prepared the project, so its commands skip this.
    """

    if is_managed_meridian_session():
        return None

    requirement = plan.state_requirement if plan is not None else None
    if requirement in {None, StateRequirement.NONE}:
        return None

    from meridian.cli.utils import resolve_cli_project_root

    project_root = resolve_cli_project_root()

    try:
        from meridian.lib.bootstrap.services import (
            prepare_for_project_read,
            prepare_for_project_write,
            prepare_for_runtime_read,
            prepare_for_runtime_write,
        )

        prepared = None
        if requirement == StateRequirement.PROJECT_READ:
            prepared = prepare_for_project_read(project_root)
        elif requirement == StateRequirement.RUNTIME_READ:
            prepared = prepare_for_runtime_read(project_root)
        elif requirement == StateRequirement.PROJECT_WRITE:
            prepared = prepare_for_project_write(project_root)
        elif requirement == StateRequirement.RUNTIME_WRITE:
            prepared = prepare_for_runtime_write(project_root)

        if prepared is not None and prepared.notice is not None:
            print(prepared.notice, file=sys.stderr)

        return project_root
    except Exception:
        return None


@contextmanager
def meridian_managed_env_default() -> Generator[None, None, None]:
    prior = os.environ.get("MERIDIAN_MANAGED")
    os.environ.setdefault("MERIDIAN_MANAGED", "1")
    try:
        yield
    finally:
        if prior is None:
            os.environ.pop("MERIDIAN_MANAGED", None)
        else:
            os.environ["MERIDIAN_MANAGED"] = prior


@contextmanager
def temporary_config_env(config_file: str | None) -> Generator[None, None, None]:
    if config_file is None:
        yield
        return

    prior_user_config = os.environ.get("MERIDIAN_CONFIG")
    os.environ["MERIDIAN_CONFIG"] = config_file
    try:
        yield
    finally:
        if prior_user_config is None:
            os.environ.pop("MERIDIAN_CONFIG", None)
        else:
            os.environ["MERIDIAN_CONFIG"] = prior_user_config
