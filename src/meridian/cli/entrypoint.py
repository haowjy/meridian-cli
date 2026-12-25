"""Thin CLI entrypoint for startup-cheap fast paths."""

from __future__ import annotations

import os
import sys
from collections.abc import Sequence

# Import only what the `mars hook` fast path needs here: the rest pulls in pydantic, which
# that path, run before every shell command, must not pay for. `meridian.dev.lints` checks.
from meridian.lib.core.process_start import capture_process_start


def _is_root_help_request(argv: Sequence[str]) -> bool:
    from meridian.cli.bootstrap import first_positional_token

    if not any(token in {"--help", "-h"} for token in argv):
        return False
    return first_positional_token(argv) is None


def _is_version_request(argv: Sequence[str]) -> bool:
    """``--version`` for this machine: with ``--machine`` it goes through the full CLI, which
    sends it there."""

    from meridian.cli.bootstrap import first_positional_token

    if not any(token in {"--version", "-v"} for token in argv):
        return False
    if any(token == "--machine" or token.startswith("--machine=") for token in argv):
        return False
    return first_positional_token(argv) is None


def main() -> None:
    """Thin CLI entrypoint: handles trivial fast paths, delegates the rest."""

    capture_process_start()
    if sys.argv[1:3] == ["mars", "hook"]:
        _exec_mars_hook(sys.argv[2:])

    if sys.argv[1:3] == ["statusline", "render"] and not any(
        token in {"-h", "--help"} for token in sys.argv[3:]
    ):
        from meridian.lib.statusline.render import run_render_fast_path

        raise SystemExit(run_render_fast_path(sys.argv[3:]))

    from meridian.cli.bootstrap import meridian_managed_env_default

    with meridian_managed_env_default():
        _main_impl()


def _exec_mars_hook(mars_args: Sequence[str]) -> None:
    """Run `meridian mars hook ...`, the command Mars writes into a harness's hook file.

    The harness runs it before every tool call, and `mars hook` opens no project, so it
    skips the passthrough's root resolution and bundled-skill provide and becomes Mars.
    """

    from meridian.lib.mars_launch import MARS_NOT_FOUND, mars_env, resolve_mars_executable

    executable = resolve_mars_executable()
    if executable is None:
        print(f"error: {MARS_NOT_FOUND}", file=sys.stderr)
        raise SystemExit(1)
    os.execve(executable, [executable, *mars_args], mars_env())


def _main_impl() -> None:
    import io

    from meridian.cli.argv_normalization import canonicalize_argv
    from meridian.cli.mode import (
        extract_forced_render_mode,
        is_agent_render_mode,
        resolve_render_mode,
    )
    from meridian.cli.startup.catalog import COMMAND_CATALOG
    from meridian.cli.startup.classify import classify_invocation
    from meridian.lib.harness.plugin_hosted import run_command as run_plugin_hosted_command
    from meridian.lib.platform import IS_WINDOWS

    if IS_WINDOWS:
        for stream in (sys.stdout, sys.stderr):
            if isinstance(stream, io.TextIOWrapper):
                stream.reconfigure(encoding="utf-8", errors="replace")

    if sys.argv[1:3] == ["harness-mcp", "stdio"]:
        from meridian.lib.harness.mcp import run_stdio_command

        run_stdio_command(sys.argv[3:])
        return
    if sys.argv[1:3] == ["harness-mcp", "call"]:
        from meridian.lib.mcp.helper import admit_call

        # From here on this process is the admitted command.
        sys.argv[1:] = admit_call(sys.argv[3:])

    hosted_exit = run_plugin_hosted_command(sys.argv[1:])
    if hosted_exit is not None:
        raise SystemExit(hosted_exit)

    args = canonicalize_argv(sys.argv[1:])

    # Keep classifier import/use on this startup-cheap path so command catalog
    # regressions surface before the full CLI tree is loaded.
    classify_invocation(args, COMMAND_CATALOG)

    if _is_root_help_request(args):
        from meridian.cli.startup.help import render_root_help

        forced_mode = extract_forced_render_mode(args)
        render_mode = resolve_render_mode(
            forced=forced_mode,
        )
        print(
            render_root_help(agent_mode=is_agent_render_mode(render_mode)),
            end="",
        )
        return

    if _is_version_request(args):
        # Validate --mode on this fast path too, so an invalid/conflicting mode
        # errors consistently instead of being silently ignored before --version.
        extract_forced_render_mode(args)
        from meridian import __version__

        print(f"meridian {__version__}")
        return

    from meridian.cli.main import main as full_main

    full_main(argv=args)


__all__ = [
    "_is_root_help_request",
    "_is_version_request",
    "main",
]
