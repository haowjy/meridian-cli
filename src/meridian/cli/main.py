"""Cyclopts CLI entry point for meridian."""

import os
import sys
from collections.abc import Generator, Sequence
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path
from typing import Literal, cast

from meridian.cli.app_tree import (
    app,
)
from meridian.cli.argv_normalization import canonicalize_argv
from meridian.cli.bootstrap import (
    maybe_bootstrap_runtime_state,
    meridian_managed_env_default,
    temporary_config_env,
)
from meridian.cli.dispatch import (
    registered_command_groups as _registered_command_groups,
)
from meridian.cli.hooks_authority import (
    manual_hook_authority_scope,
    should_suppress_manual_hook_authority,
)
from meridian.cli.invocation import (
    Caller,
    GlobalOptions,
    invocation_scope,
)
from meridian.cli.invocation import (
    emit_error as _emit_error,
)
from meridian.cli.machine_forward import ParsedCommand, forward_or_parse, refuse
from meridian.cli.mode import RenderMode, is_agent_render_mode
from meridian.cli.output import (
    OutputConfig,
    OutputFormat,
    create_sink,
    flush_sink,
)
from meridian.cli.root_commands import run_mars_passthrough
from meridian.cli.startup.catalog import COMMAND_CATALOG, CommandDescriptor, Unless
from meridian.cli.startup.classify import classify_invocation
from meridian.cli.startup.errors import emit_startup_error
from meridian.cli.startup.help import render_root_help
from meridian.cli.startup.policy import (
    BootstrapPlan,
    StartupClass,
    StateRequirement,
)
from meridian.cli.startup.policy import TelemetryMode as StartupTelemetryMode
from meridian.command_resolution import InvocationResolutionError, resolve_invocation
from meridian.env_registry import has_session_env, project_scoped_env_names
from meridian.lib.core.caller_boundary import (
    launcher_boundary,
    sandboxed_state_write_text,
    spawn_refusal_text,
)
from meridian.lib.core.depth import is_managed_meridian_session, is_root_side_effect_process
from meridian.lib.core.logging import warning_cache_scope
from meridian.lib.core.refs import RefNotFound, project_is_named, project_named_scope
from meridian.lib.launch.permissions import needs_spawn_capability
from meridian.lib.machines.caller import (
    is_machine_call,
    machine_label,
    project_needed_text,
)
from meridian.lib.state.caller import caller_spawn_id
from meridian.lib.state.project_identity import is_same_project, resolve_project_identity
from meridian.lib.state.user_paths import get_user_home
from meridian.lib.telemetry import emit_telemetry


def _resolve_output_format_for_command(
    *,
    argv: Sequence[str],
    explicit_format: OutputFormat | None,
    render_mode: RenderMode,
) -> OutputFormat:
    from typing import Literal

    from meridian.cli.output import resolve_effective_format

    agent_default_format: Literal["text", "json"] | None = None
    descriptor = classify_invocation(argv, COMMAND_CATALOG)
    if descriptor is not None and descriptor.default_output_mode in {"text", "json"}:
        agent_default_format = cast("Literal['text', 'json']", descriptor.default_output_mode)

    return resolve_effective_format(
        explicit_format=explicit_format,
        agent_mode=is_agent_render_mode(render_mode),
        agent_default_format=agent_default_format,
    )


def _operation_error_message(exc: Exception) -> str:
    # Every command's write to Meridian's state ends here when the session's sandbox refuses it.
    if isinstance(exc, OSError) and (
        explained := sandboxed_state_write_text(exc, state_root=get_user_home())
    ):
        return explained
    if isinstance(exc, KeyError) and exc.args:
        return str(exc.args[0])
    message = str(exc).strip()
    if message:
        return message
    return exc.__class__.__name__


def _bootstrap_setup_requested(argv: Sequence[str]) -> bool:
    if not argv or argv[0] != "bootstrap":
        return False

    for token in argv[1:]:
        if token == "--":
            break
        if token in {"--add", "--link"}:
            return True
        if token.startswith("--add=") or token.startswith("--link="):
            return True
    return False


def _is_launch_continue(argv: Sequence[str], *, command_path: tuple[str, ...] | None) -> bool:

    if command_path != ():
        return False
    for token in argv:
        if token == "--":
            break
        if token == "--continue" or token.startswith("--continue="):
            return True
    return False


def _run_in_named_project(
    args: Sequence[str],
    cleaned_args: Sequence[str],
    parsed: ParsedCommand,
    options: GlobalOptions,
) -> None:
    """Before anything is prepared, re-run the command in the project its references belong
    to (``project_reentry``).

    In a command another machine sent with no ``-C`` or ``--project``, the current directory
    is that machine's home, which is no project the caller named. A form whose descriptor needs a
    project (``needs_project``) runs in the project its ``Target`` references name by their
    claims, else in the one checkout of the caller's project held here. Without either it
    is refused: a read would otherwise answer for home as if it were the caller's project,
    and a write would make a project of it.
    """

    from meridian.cli.project_reentry import continue_ref, reenter_owner_project
    from meridian.cli.utils import resolve_cli_project_root
    from meridian.lib.machines.caller import machine_call_caller

    caller = machine_call_caller()
    if (
        caller is not None
        and caller.task_outside_main
        and parsed.descriptor is not None
        and parsed.descriptor.joins_work
        and not parsed.arguments.get("task_dir")
    ):
        refuse(
            parsed.descriptor,
            "usage",
            "The caller's task folder is not its project's main checkout. "
            "Pass --task-dir with a folder on the machine you called; "
            "--task-dir . picks its main checkout on purpose.",
        )
    descriptor = parsed.descriptor
    command_path = descriptor.command_path if descriptor is not None else None
    needs_project = (
        is_machine_call()
        and not project_is_named()
        and (descriptor is None or descriptor.needs_project(parsed.arguments))
    )
    if needs_project:
        refs: Sequence[str] = parsed.targets
    elif command_path in {(), ("spawn",)}:
        ref = continue_ref(args)
        refs = (ref,) if ref is not None else ()
    else:
        return
    try:
        reenter_owner_project(
            args,
            refs,
            project_root=resolve_cli_project_root(),
            project_named=options.project_named,
            unnamed=needs_project,
        )
    except RefNotFound as exc:
        refuse(descriptor, "not_found", str(exc))
    except ValueError as exc:
        refuse(descriptor, "usage", str(exc))
    if needs_project and caller is not None and caller.here_project is not None:
        from meridian.lib.platform.python_module import module_argv
        from meridian.lib.state.project_identity import ProjectLookupError, find_project_root

        try:
            root = find_project_root(
                caller.here_project,
                current_root=resolve_cli_project_root(),
                machine=machine_label(),
            )
        except ProjectLookupError as exc:
            refuse(descriptor, exc.kind, str(exc))
        relaunch = module_argv("meridian", "-C", str(root or resolve_cli_project_root()), *args)
        os.execv(relaunch[0], relaunch)
    if needs_project:
        what = " ".join(["meridian", *(cleaned_args[:1] if command_path is None else command_path)])
        need = descriptor.needs_project if descriptor is not None else None
        instead = need.instead if isinstance(need, Unless) else None
        refuse(descriptor, "usage", project_needed_text(f"`{what}`", instead=instead))


def _resolve_named_project(
    options: GlobalOptions, project_id: str, descriptor: CommandDescriptor | None
) -> GlobalOptions:
    """*options* with ``--project`` resolved: named, and with the folder it found as the root
    to install, or none when it is the current project's ID (``find_project_root``)."""

    from meridian.lib.config.project_root import resolve_project_root_resolution
    from meridian.lib.state.project_identity import ProjectLookupError, find_project_root

    try:
        root = find_project_root(
            project_id,
            current_root=resolve_project_root_resolution().project_root,
            machine=machine_label(),
        )
    except ProjectLookupError as exc:
        refuse(descriptor, exc.kind, str(exc))
    return options.model_copy(update={"project_named": True, "project_root": root})


def _record_typed_path(render_mode: RenderMode) -> None:
    """Record ``PATH`` for commands other machines send here (``machines.typed_path``), when a
    person typed this one: an agent's call, a hook's or a test's is not what a shell on this
    machine gives, and neither is a ``uv run`` from a checkout, whose environment's scripts
    come first."""

    if (
        render_mode != "human"
        or not (sys.stdin.isatty() and sys.stdout.isatty())
        or has_session_env(os.environ)
        or _runs_from_project_environment()
    ):
        return
    from meridian.lib.machines.typed_path import record_path

    record_path(os.environ.get("PATH", ""))


def _runs_from_project_environment() -> bool:
    """This process is the active virtual environment's (``uv run``, an activated venv), not
    an installed tool's."""

    active = os.environ.get("VIRTUAL_ENV")
    return active is not None and Path(active).resolve() == Path(sys.prefix).resolve()


def _is_plugin_primary_launch(
    argv: Sequence[str], *, harness: str | None, command_path: tuple[str, ...] | None
) -> bool:
    """Startup's read-only hint for a plugin-held primary, before routing.

    Called inside the invocation scope: ``--continue`` resolves its chat read-only against
    the project root.
    """

    if command_path not in {None, ()}:
        return False
    from meridian.cli.project_reentry import continue_ref as find_continue_ref

    continue_ref = find_continue_ref(argv) if harness is None else None
    if harness is None and continue_ref is None:
        return False
    from meridian.cli.utils import resolve_cli_project_root
    from meridian.lib.launch.plugin_primary import is_plugin_primary_launch

    return is_plugin_primary_launch(
        harness=harness,
        continue_ref=continue_ref,
        project_root=resolve_cli_project_root() if continue_ref is not None else Path.cwd(),
    )


def _is_launch_dry_run(argv: Sequence[str], *, command_path: tuple[str, ...] | None) -> bool:

    if command_path not in {(), ("spawn",)}:
        return False
    enabled = False
    for token in argv:
        if token == "--":
            break
        if token == "--dry-run":
            enabled = True
        elif token == "--no-dry-run":
            enabled = False
    return enabled


def _normalized_usage_command(argv: Sequence[str]) -> str:
    descriptor = classify_invocation(argv, COMMAND_CATALOG)
    if descriptor is None:
        return "root"
    return ".".join(descriptor.command_path) if descriptor.command_path else "root"


def _emit_usage_command_invoked(argv: Sequence[str]) -> None:
    emit_telemetry(
        "usage",
        "usage.command.invoked",
        scope="cli.dispatch",
        data={"command": _normalized_usage_command(argv)},
    )


def _install_cli_telemetry(
    *,
    telemetry_mode: StartupTelemetryMode | None,
    startup_class: StartupClass | None,
    project_root: Path | None,
) -> None:

    if telemetry_mode in {None, StartupTelemetryMode.NONE}:
        return
    try:
        from meridian.lib.telemetry.bootstrap import (
            TelemetryMode,
            TelemetryPlan,
            install,
        )

        if telemetry_mode == StartupTelemetryMode.STDERR:
            mode = TelemetryMode.STDERR
            runtime_root = None
        elif telemetry_mode == StartupTelemetryMode.SEGMENT:
            mode = TelemetryMode.SEGMENT
            if project_root is None:
                runtime_root = None
            else:
                from meridian.lib.state.paths import resolve_project_runtime_root_for_write

                runtime_root = resolve_project_runtime_root_for_write(project_root)
        else:
            # SEGMENT_OPTIONAL preserves the old behavior for project-write commands:
            # do not create user-runtime state solely to record optional telemetry.
            mode = TelemetryMode.SEGMENT
            runtime_root = None

        schedule_maintenance = (
            mode == TelemetryMode.SEGMENT
            and startup_class
            in {
                StartupClass.WRITE_RUNTIME,
                StartupClass.PRIMARY_LAUNCH,
            }
            and runtime_root is not None
        )
        install(
            TelemetryPlan(
                mode=mode,
                logical_owner=caller_spawn_id() or "cli",
                runtime_root=runtime_root,
                schedule_maintenance=schedule_maintenance,
            )
        )
    except Exception:
        return


def _maybe_schedule_background_repairs(
    *,
    startup_class: StartupClass,
    project_root: Path | None,
    bootstrap_skipped: bool,
    continues_spawn: bool,
) -> None:
    """Schedule cheap per-project repairs on PRIMARY_LAUNCH in a daemon thread."""

    if bootstrap_skipped or startup_class != StartupClass.PRIMARY_LAUNCH or project_root is None:
        return

    from meridian.lib.ops.diag import schedule_background_repairs

    schedule_background_repairs(project_root, repair_orphans=not continues_spawn)


def _autosync_at_startup(
    *,
    startup_class: StartupClass,
    project_root: Path | None,
    skipped: bool,
) -> None:
    """Tell the sync daemon what this project's git contexts are: the one record write.

    Every primary launch rewrites the record, which asks the daemon for a pass; other
    commands rewrite it only when the contexts changed. A human's primary launch then makes
    sure the service runs and prints what is wrong with syncing before the harness starts.
    A config that fails to load or a home that can't be written leaves the command
    unaffected.
    """

    if skipped or project_root is None or not is_root_side_effect_process():
        return

    from meridian.lib.autosync.state import register_project

    primary = startup_class == StartupClass.PRIMARY_LAUNCH
    with suppress(ValueError, OSError):
        registration = register_project(project_root, force=primary)
        if registration is None or not primary or is_managed_meridian_session():
            return
        from meridian.lib.ops.sync_daemon import startup_notices

        for notice in startup_notices(project_root, registration):
            print(notice, file=sys.stderr)


def _print_agent_root_help() -> None:
    print(render_root_help(agent_mode=True), end="")


def _inherited_project_is(project_root: Path) -> bool:
    """Whether the inherited ``MERIDIAN_PROJECT_DIR`` names *project_root*'s project.

    The variable comes from another process: an identity that cannot be read
    (bad ``meridian.toml``) counts as a different project. The target's own bad
    config still raises from ``is_same_project``.
    """

    inherited_root = os.environ.get("MERIDIAN_PROJECT_DIR", "").strip()
    if not inherited_root:
        return False
    try:
        resolve_project_identity(Path(inherited_root))
    except ValueError:
        return False
    return is_same_project(Path(inherited_root), project_root)


@contextmanager
def _directory_env_scope(
    project_root: Path | None,
    project_named: bool,
) -> Generator[Caller | None, None, None]:
    """Set ``MERIDIAN_PROJECT_DIR`` and restore on exit.

    If ``-C`` targets a different project than the inherited one, unset every
    project-scoped variable (``env_registry``): a runtime override survives ``-C`` only
    when the inherited ``MERIDIAN_PROJECT_DIR`` is that same project. The caller's
    spawn, chat, work and task-dir name things in its own project, and no command,
    ops layer or child launched from here may read them as the target's. The dropped
    caller is yielded as a :class:`Caller` so a message frame can still name its sender.
    """

    other_project = (
        project_named and project_root is not None and not _inherited_project_is(project_root)
    )
    dropped = project_scoped_env_names(os.environ) if other_project else []
    caller_spawn = caller_spawn_id()
    caller_root = os.environ.get("MERIDIAN_PROJECT_DIR", "").strip()
    caller = (
        Caller(
            spawn_id=str(caller_spawn),
            project_root=Path(caller_root) if other_project else None,
        )
        if caller_spawn
        else None
    )
    keys = ["MERIDIAN_PROJECT_DIR", *dict.fromkeys(dropped)]
    saved = {key: os.environ.get(key) for key in keys}
    for key in keys[1:]:
        os.environ.pop(key, None)
    if project_root is not None:
        os.environ["MERIDIAN_PROJECT_DIR"] = project_root.as_posix()
    try:
        yield caller
    finally:
        for key in keys:
            prior = saved[key]
            if prior is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = prior


def main(argv: Sequence[str] | None = None) -> None:
    """CLI entry point used by `meridian` and `python -m meridian`."""

    # Bootstrap and dispatch enter separate invocation scopes; one warning cache
    # spans both so a command warns once per key.
    with meridian_managed_env_default(), warning_cache_scope():
        _main_impl(argv=argv)


def _main_impl(argv: Sequence[str] | None = None) -> None:
    from meridian.lib.core.logging import configure_logging

    raw_args = list(sys.argv[1:] if argv is None else argv)
    args = canonicalize_argv(raw_args)

    json_mode = "--json" in args
    if not json_mode and "--format" in args:
        try:
            fmt_idx = args.index("--format")
            fmt_val = args[fmt_idx + 1] if fmt_idx + 1 < len(args) else ""
            json_mode = fmt_val.lower() == "json"
        except (IndexError, ValueError):
            pass
    verbose_count = args.count("--verbose")
    configure_logging(json_mode=json_mode, verbosity=verbose_count)

    try:
        resolution = resolve_invocation(args)
    except InvocationResolutionError as exc:
        from cyclopts.exceptions import CycloptsError
        from cyclopts.panel import CycloptsPanel

        if exc.descriptor is not None and emit_startup_error(
            exc.descriptor.startup_error, str(exc), json_mode=exc.json_mode
        ):
            pass
        elif isinstance(exc.__cause__, CycloptsError):
            error = exc.__cause__
            assert error.console is not None
            error.console.print(CycloptsPanel(error))
        else:
            print(str(exc), file=sys.stderr)
        raise SystemExit(1) from None
    cleaned_args = resolution.args
    options = resolution.options
    project_id = resolution.project_id
    help_advanced = resolution.help_advanced
    effective_agent_mode = is_agent_render_mode(options.render_mode)

    resolved_format = _resolve_output_format_for_command(
        argv=cleaned_args,
        explicit_format=options.explicit_format,
        render_mode=options.render_mode,
    )
    suppress_events = effective_agent_mode and options.explicit_format is None
    options = options.model_copy(
        update={
            "output": OutputConfig(
                format=resolved_format,
                suppress_events=suppress_events,
            )
        }
    )

    descriptor = COMMAND_CATALOG.get(resolution.command_path) or classify_invocation(
        cleaned_args, COMMAND_CATALOG
    )
    with invocation_scope(options):
        if descriptor is not None and resolution.kind != "help":
            invoked = " ".join(("meridian", *descriptor.command_path))
            boundary = launcher_boundary()
            if (
                boundary is not None
                and boundary.refuses_spawning
                and needs_spawn_capability(invoked, primary=boundary.primary is not False)
            ):
                refuse(descriptor, "refused", spawn_refusal_text(invoked))

    if effective_agent_mode and not cleaned_args:
        _print_agent_root_help()
        return
    if resolution.kind == "help" and resolution.command is None:
        print(render_root_help(agent_mode=effective_agent_mode), end="")
        return

    # An SSH receiver can have a terminal without a person's shell PATH.
    if resolution.command_path != ("machine", "run"):
        _record_typed_path(options.render_mode)
    # Decide the machine before anything is prepared here: a command that runs on another
    # machine changes no directory, state or environment of this one.
    with invocation_scope(options), project_named_scope(options.project_named):
        parsed = forward_or_parse(raw_args, resolution, descriptor)
        # Like `git -C`, a directory that isn't there fails: ignored, a typo would act in the
        # directory the command started in, which on a call from another machine is its home.
        if options.project_root is not None and not options.project_root.is_dir():
            refuse(
                descriptor,
                "not_found",
                f"-C {options.project_root}: no such directory",
            )
        # Here, not before the parse: a command sent to another machine resolves its
        # `--project` there. Help resolves nothing.
        if parsed is not None and project_id is not None:
            options = _resolve_named_project(options, project_id, descriptor)
    if parsed is not None:
        with invocation_scope(options), project_named_scope(options.project_named):
            _run_in_named_project(args, cleaned_args, parsed, options)

    # Like ``git -C``: the -C directory is the process's cwd from here until exit,
    # so no cwd-derived tier (task cwd, relative paths) lands in the shell's directory.
    # Nothing restores the old cwd: the process exits after the command, and the
    # command may have removed that directory (``work done`` run from inside the item).
    if options.project_root is not None:
        os.chdir(options.project_root)

    if resolution.kind == "mars":
        _emit_usage_command_invoked(cleaned_args)
        with _directory_env_scope(options.project_root, options.project_named):
            run_mars_passthrough(cleaned_args[1:], output_format=options.output.format)

    startup_class = (
        descriptor.startup_class if descriptor is not None else StartupClass.PRIMARY_LAUNCH
    )
    help_request = resolution.kind == "help"
    bootstrap_skipped = help_request
    bootstrap_plan = descriptor.bootstrap_plan if descriptor is not None else None
    launch_dry_run = _is_launch_dry_run(
        cleaned_args,
        command_path=descriptor.command_path if descriptor is not None else None,
    )
    if launch_dry_run:
        bootstrap_plan = BootstrapPlan(StateRequirement.PROJECT_READ)
    # bootstrap --add/--link must resolve root with init semantics in the handler
    # and reject invalid --dry-run combinations before any startup writes.
    if _bootstrap_setup_requested(cleaned_args):
        bootstrap_plan = None
    # Install options early so resolve_cli_project_root() sees project_root
    # from -C / --directory during bootstrap resolution.
    bootstrap_project_root = None
    plugin_primary = False
    with (
        invocation_scope(options),
        project_named_scope(options.project_named),
        manual_hook_authority_scope(
            suppress=should_suppress_manual_hook_authority(argv=cleaned_args)
        ),
    ):
        if not bootstrap_skipped:
            # A plugin-held primary needs no runner state; prepare startup read-only.
            plugin_primary = _is_plugin_primary_launch(
                cleaned_args,
                harness=options.harness,
                command_path=descriptor.command_path if descriptor is not None else None,
            )
            if plugin_primary:
                launch_dry_run = True
                bootstrap_plan = BootstrapPlan(StateRequirement.PROJECT_READ)
            bootstrap_project_root = maybe_bootstrap_runtime_state(
                render_mode=options.render_mode,
                plan=bootstrap_plan,
            )
    project_root = (
        bootstrap_project_root if bootstrap_project_root is not None else options.project_root
    )
    with _directory_env_scope(project_root, options.project_named) as caller:
        _install_cli_telemetry(
            telemetry_mode=(
                StartupTelemetryMode.NONE
                if launch_dry_run
                else descriptor.telemetry_mode
                if descriptor is not None
                else None
            ),
            startup_class=startup_class,
            project_root=project_root,
        )
        _maybe_schedule_background_repairs(
            startup_class=startup_class,
            project_root=project_root,
            bootstrap_skipped=bootstrap_skipped or launch_dry_run,
            continues_spawn=_is_launch_continue(
                cleaned_args,
                command_path=descriptor.command_path if descriptor is not None else None,
            ),
        )
        _autosync_at_startup(
            startup_class=startup_class,
            project_root=project_root,
            skipped=bootstrap_skipped or launch_dry_run,
        )
        _emit_usage_command_invoked(cleaned_args)

        active_sink = create_sink(options.output)
        options = options.model_copy(
            update={
                "project_root": project_root,
                "sink": active_sink,
                "caller": caller,
                "plugin_primary": plugin_primary,
            }
        )
        with ExitStack() as invocation_stack:
            invocation_stack.enter_context(invocation_scope(options))
            invocation_stack.enter_context(project_named_scope(options.project_named))
            invocation_stack.callback(flush_sink, active_sink)
            from meridian.cli.agent_help import (
                leaf_help_rendering_scope,
                try_render_curated_group_help,
            )

            if help_request and try_render_curated_group_help(
                app,
                cleaned_args,
                registered_groups=_registered_command_groups,
                agent_mode=effective_agent_mode,
                advanced=help_advanced,
            ):
                raise SystemExit(0)
            with (
                leaf_help_rendering_scope(
                    cleaned_args,
                    root_app=app,
                    registered_groups=_registered_command_groups,
                ),
                temporary_config_env(options.config_file),
            ):
                try:
                    # Cyclopts parses again to render help/version, not to select a handler.
                    app(cleaned_args)
                except SystemExit:
                    raise
                except TimeoutError as exc:
                    _emit_error(_operation_error_message(exc), exit_code=124)
                except RefNotFound as exc:
                    _emit_error(str(exc), kind="not_found")
                except (KeyError, ValueError, FileNotFoundError, OSError, RuntimeError) as exc:
                    _emit_error(_operation_error_message(exc))
