"""Mars CLI passthrough helpers for the meridian CLI."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TextIO

from meridian.lib.catalog.mars_cli import (
    MARS_SYNCING_COMMANDS,
    MarsRoot,
    is_project_not_found,
    mars_content_args,
    mars_location,
    mars_version_error,
    parse_mars_root,
    provided_sync_args,
)
from meridian.lib.config.loader import load_config, load_user_config
from meridian.lib.config.models import MeridianConfig
from meridian.lib.config.project_root import resolve_project_root_resolution
from meridian.lib.core.refs import project_is_named
from meridian.lib.harness.plugin_hosted import delivered_agents
from meridian.lib.machines.caller import command_for_reader
from meridian.lib.mars_launch import MARS_NOT_FOUND, mars_env, resolve_mars_executable
from meridian.lib.platform import get_home_path

# Mars creates a project for these when none encloses the directory; Meridian refuses instead.
# Every other write with no project fails in Mars, with its own message, and so do these where
# Mars would create the project in home.
_AUTO_INIT_COMMANDS = frozenset({"add", "link"})


@dataclass(frozen=True)
class MarsPassthroughRequest:
    command: tuple[str, ...]
    mars_args: tuple[str, ...]
    wants_json: bool
    # The caller's working directory, where a relative path they typed resolves.
    cwd: Path
    # ``mars_env(delivers_agents=...)``: from config only for a command that syncs, so a
    # malformed Meridian config cannot break the read-only ones used to repair it.
    delivers_agents: tuple[str, ...] | None = None
    # Where Mars's walk-up starts (``--root X``, typed or Meridian's project), for the probe.
    root_args: tuple[str, ...] = ()
    needs_project: bool = False
    # Lines printed on stderr before Mars runs, e.g. that it uses the session's project.
    notices: tuple[str, ...] = ()


@dataclass(frozen=True)
class MarsPassthroughResult:
    request: MarsPassthroughRequest
    returncode: int
    stdout_text: str = ""
    stderr_text: str = ""


def mars_requested_json(args: Sequence[str]) -> bool:
    return any(token == "--json" for token in args)


def _root_args(args: Sequence[str]) -> tuple[str, ...]:
    for index, token in enumerate(args):
        if token == "--root":
            if index + 1 >= len(args) or not args[index + 1].strip():
                raise ValueError("--root requires a value")
            return (token, args[index + 1])
        if token.startswith("--root="):
            if not token.partition("=")[2].strip():
                raise ValueError("--root requires a value")
            return (token,)
    return ()


def _mars_subcommand(args: Sequence[str]) -> str | None:
    root_value = _root_args(args)[1:]
    return next(
        (token for token in args if not token.startswith("-") and (token,) != root_value), None
    )


def parse_mars_passthrough(
    args: Sequence[str],
    *,
    output_format: str | None = None,
    executable: str,
) -> MarsPassthroughRequest:
    """Build an executable Mars passthrough request; it asks Mars for a root but writes nothing.

    ``--user`` and ``--root`` are Mars's own flags and are forwarded as typed. Otherwise Mars
    runs in the working directory and acts on the project that encloses it. When none does, or
    the user named the session's own project (``--project``), its walk-up starts at the
    session's project (``mars_location``).
    """

    mars_args = list(args)
    user_scope = "--user" in mars_args
    root_args = _root_args(mars_args)
    location = mars_location()
    subcommand = _mars_subcommand(mars_args)
    wants_help = any(argument in {"-h", "--help"} for argument in mars_args)
    wants_meta = wants_help or any(argument in {"-V", "--version"} for argument in mars_args)
    notices: list[str] = []
    # Project Mars already found for ``(location.cwd, root_args)``, reused so we probe once.
    resolved_project: Path | None = None
    # `location` has a root only when the working directory is outside the session's project.
    if location.root_args and not user_scope and not root_args and not wants_meta:
        named = project_is_named()
        if not named:
            resolved_project = _project_root(executable, cwd=location.cwd)
        if named or resolved_project is None:
            root_args = location.root_args
            mars_args = [*root_args, *mars_args]
            if not named and subcommand is not None:
                notices.append(
                    f"note: using the session's project, {root_args[-1]} (MERIDIAN_PROJECT_DIR): "
                    f"no project's mars.toml is in or above {location.cwd}. "
                    "To use another: meridian -C DIR mars ..."
                )

    wants_json = mars_requested_json(mars_args) or output_format == "json"
    if wants_json and not mars_requested_json(mars_args):
        mars_args = ["--json", *mars_args]
    has_provided_root = any(
        token == "--provided-root" or token.startswith("--provided-root=") for token in mars_args
    )
    delivers_agents: tuple[str, ...] | None = None
    if not wants_help and subcommand in MARS_SYNCING_COMMANDS:
        # A sync writes what this config says, so a malformed one fails it.
        if not user_scope and resolved_project is None:
            resolved_project = _project_root(executable, cwd=location.cwd, root_args=root_args)
        config = _target_config(
            cwd=location.cwd,
            root_args=root_args,
            user_scope=user_scope,
            project=resolved_project,
        )
        delivers_agents = delivered_agents(config)
        if not has_provided_root:
            mars_args.extend(provided_sync_args(builtin_agents=config.builtin_agents))
    elif not (wants_help or user_scope or has_provided_root) and subcommand in {"agents", "skills"}:
        builtin_agents = True
        # spawn.builtin_agents never removes a skill, so a skills lookup reads no config.
        if subcommand == "agents":
            if resolved_project is None:
                resolved_project = _project_root(executable, cwd=location.cwd, root_args=root_args)
            # A lookup is how a user repairs a malformed config, so it must not need one.
            try:
                builtin_agents = _target_config(
                    cwd=location.cwd,
                    root_args=root_args,
                    user_scope=False,
                    project=resolved_project,
                ).builtin_agents
            except ValueError as exc:
                notices.append(
                    f"warning: Meridian's config did not load, so this lists its built-in agents "
                    f"as if spawn.builtin_agents were on: {exc}"
                )
        mars_args.extend(mars_content_args(builtin_agents=builtin_agents))
    return MarsPassthroughRequest(
        command=(executable, *mars_args),
        mars_args=tuple(mars_args),
        wants_json=wants_json,
        cwd=location.cwd,
        root_args=root_args,
        needs_project=(
            not user_scope
            and not wants_help
            and subcommand in _AUTO_INIT_COMMANDS
            and resolved_project is None
        ),
        delivers_agents=delivers_agents,
        notices=tuple(notices),
    )


def _project_root(executable: str, *, cwd: Path, root_args: tuple[str, ...] = ()) -> Path | None:
    """The project Mars finds from *cwd* or ``--root``, or None when it finds none. ``list`` is
    a cheap lookup that reports its root for a project with a broken manifest or lock too."""

    try:
        probe = subprocess.run(
            [executable, *root_args, "--json", "list"],
            cwd=cwd,
            env=mars_env(),
            check=False,
            capture_output=True,
            text=True,
        )
    except OSError:
        return None
    try:
        root: MarsRoot | None = parse_mars_root(json.loads(probe.stdout))
    except ValueError:
        root = None
    return root.path if root is not None and root.kind == "project" else None


def _target_config(
    *,
    cwd: Path,
    root_args: tuple[str, ...],
    user_scope: bool,
    project: Path | None,
) -> MeridianConfig:
    """The config of the level Mars will act on: the user's, or the project's it finds. With no
    Mars project, it is that of ``--root``'s directory or the current project."""

    if user_scope:
        return load_user_config()
    if project is not None:
        return load_config(project)
    if root_args:
        return load_config(_root_dir(cwd, root_args))
    return load_config(resolve_project_root_resolution().project_root)


def _root_dir(cwd: Path, root_args: tuple[str, ...]) -> Path:
    root = root_args[-1].removeprefix("--root=") if root_args else "."
    return (cwd / Path(root).expanduser()).resolve()


def _refusal(
    request: MarsPassthroughRequest,
    *,
    run: Callable[..., subprocess.CompletedProcess[str]],
) -> str | None:
    """Why Meridian will not forward the request, or None to forward it."""

    wants_meta = any(arg in {"-h", "--help", "-V", "--version"} for arg in request.mars_args)
    if not wants_meta and (version_err := mars_version_error(request.command[0])) is not None:
        return version_err
    if request.needs_project:
        # `doctor` writes nothing and, like every command that is not a lookup, fails with
        # `project_not_found` when no project encloses where Mars looks.
        probe = run(
            [request.command[0], *request.root_args, "--json", "doctor"],
            cwd=request.cwd,
            env=mars_env(),
            check=False,
            capture_output=True,
            text=True,
        )
        try:
            payload: object = json.loads(probe.stdout)
        except ValueError:
            payload = None
        project = _new_project_dir(request)
        if is_project_not_found(payload) and project != _home():
            init = command_for_reader("meridian init --link <harnesses...>", project=project)
            user = command_for_reader("meridian mars --user …", project=project)
            return f"no project Mars root here; run '{init}', or use '{user}'"
    return None


def _new_project_dir(request: MarsPassthroughRequest) -> Path:
    """Where Mars would create the project for an add or link that finds none: --root, or cwd."""

    return _root_dir(request.cwd, request.root_args)


def _home() -> Path:
    return get_home_path().expanduser().resolve()


def execute_mars_passthrough(
    request: MarsPassthroughRequest,
    *,
    run: Callable[..., subprocess.CompletedProcess[str]] = subprocess.run,
    stdout: TextIO | None = None,
    stderr: TextIO | None = None,
) -> MarsPassthroughResult:
    """Execute a prepared Mars passthrough request.

    *stdout*: where Mars's text output goes instead of this process's stdout.
    """

    stderr_stream = sys.stderr if stderr is None else stderr
    run_kwargs: dict[str, object] = {
        "cwd": request.cwd,
        "env": mars_env(delivers_agents=request.delivers_agents),
    }
    for notice in request.notices:
        print(notice, file=stderr_stream)
    try:
        refusal = _refusal(request, run=run)
        if refusal is not None:
            print(f"error: {refusal}", file=stderr_stream)
            raise SystemExit(1)
        if request.wants_json:
            result = run(
                list(request.command),
                check=False,
                capture_output=True,
                text=True,
                **run_kwargs,
            )
            outcome = MarsPassthroughResult(
                request=request,
                returncode=result.returncode,
                stdout_text=result.stdout or "",
                stderr_text=result.stderr or "",
            )
        else:
            if stdout is not None:
                run_kwargs["stdout"] = stdout
            result = run(list(request.command), check=False, **run_kwargs)
            outcome = MarsPassthroughResult(request=request, returncode=result.returncode)
    except FileNotFoundError:
        print(f"error: {MARS_NOT_FOUND}", file=stderr_stream)
        raise SystemExit(1) from None
    return outcome


def run_mars_passthrough(
    args: Sequence[str],
    *,
    output_format: str | None = None,
    resolve_executable: Callable[[], str | None] = resolve_mars_executable,
    parse_request: Callable[..., MarsPassthroughRequest] = parse_mars_passthrough,
    execute_request: Callable[[MarsPassthroughRequest], MarsPassthroughResult] = (
        execute_mars_passthrough
    ),
    stdout: TextIO | None = None,
    stderr: TextIO | None = None,
) -> None:
    stdout_stream = sys.stdout if stdout is None else stdout
    stderr_stream = sys.stderr if stderr is None else stderr
    executable = resolve_executable()
    if executable is None:
        print(f"error: {MARS_NOT_FOUND}", file=stderr_stream)
        raise SystemExit(1)

    try:
        request = parse_request(
            args,
            output_format=output_format,
            executable=executable,
        )
    except ValueError as exc:
        print(f"error: {exc}", file=stderr_stream)
        raise SystemExit(1) from None
    result = execute_request(request)
    if request.wants_json:
        if result.stdout_text:
            stdout_stream.write(result.stdout_text)
        if result.stderr_text:
            stderr_stream.write(result.stderr_text)
    raise SystemExit(result.returncode)


def resolve_init_project_root(path: str | None) -> Path:
    if path:
        return Path(path).expanduser().resolve()
    env_root = os.getenv("MERIDIAN_PROJECT_DIR", "").strip()
    return Path(env_root).expanduser().resolve() if env_root else Path.cwd().resolve()
