"""CLI global options, validation and selective command registration."""

import sys
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import cast

from meridian.cli.app_tree import (
    app,
    completion_app,
    config_app,
    context_app,
    hooks_app,
    models_app,
    report_app,
    session_app,
    spawn_app,
    streaming_app,
    task_dir_app,
    telemetry_app,
    test_app,
    work_app,
    workspace_app,
)
from meridian.cli.bootstrap import (
    extract_global_options as _bootstrap_extract_global_options,
)
from meridian.cli.bootstrap import (
    first_positional_token as _bootstrap_first_positional_token,
)
from meridian.cli.bootstrap import (
    split_passthrough_args as _bootstrap_split_passthrough_args,
)
from meridian.cli.bootstrap import (
    validate_top_level_command as _bootstrap_validate_top_level_command,
)
from meridian.cli.command_groups import COMMAND_REGISTRATION
from meridian.cli.invocation import (
    GlobalOptions,
)
from meridian.cli.mode import resolve_render_mode
from meridian.cli.output import (
    OutputConfig,
    OutputFormat,
    normalize_output_format,
)
from meridian.cli.startup.catalog import COMMAND_CATALOG

registered_command_groups: set[str] = set()
_group_commands_registered = False


def extract_global_options(
    argv: Sequence[str],
) -> tuple[list[str], GlobalOptions, str | None, str | None]:
    """The argv without global options, the options, the machine ``--machine`` named and the
    ID ``--project`` named, which ``main`` resolves once the command runs here."""

    cleaned, parsed = _bootstrap_extract_global_options(
        argv,
        normalize_output_format=lambda requested, json_mode: normalize_output_format(
            requested=requested,
            json_mode=json_mode,
        ),
    )
    explicit_format: OutputFormat | None = None
    if parsed.output_explicit:
        explicit_format = cast("OutputFormat", parsed.output_format)

    project_root: Path | None = None
    if parsed.directory is not None:
        project_root = Path(parsed.directory).expanduser().resolve()

    render_mode = resolve_render_mode(
        forced=parsed.forced_render_mode,
        stdin_isatty=sys.stdin.isatty(),
        stdout_isatty=sys.stdout.isatty(),
    )

    options = GlobalOptions(
        output=OutputConfig(format=cast("OutputFormat", parsed.output_format)),
        config_file=parsed.config_file,
        harness=parsed.harness,
        yes=parsed.yes,
        no_input=parsed.no_input,
        render_mode=render_mode,
        explicit_format=explicit_format,
        project_root=project_root,
        project_named=project_root is not None,
    )
    return cleaned, options, parsed.machine, parsed.project_id


def split_passthrough_args(argv: Sequence[str]) -> tuple[list[str], tuple[str, ...]]:
    """Split args at ``--`` so cyclopts never sees passthrough tokens.

    Workaround for a cyclopts bug: tokens after ``--`` are supposed to be
    positional-only, but cyclopts still assigns them to unfilled named
    parameters (e.g. ``--prompt`` absorbs ``--add-dir``).  We strip ``--``
    and everything after it before cyclopts parses, stash the passthrough
    tokens on ``GlobalOptions.passthrough_args``, and have handlers read
    them from there instead of from a ``*passthrough`` function parameter.
    """

    return _bootstrap_split_passthrough_args(argv)


def first_command_token(argv: Sequence[str]) -> str | None:
    for arg in argv:
        if not arg.startswith("-"):
            return arg
    return None


def is_help_request(argv: Sequence[str]) -> bool:
    return any(token in {"--help", "-h"} for token in argv)


def register_commands_for_invocation(argv: Sequence[str]) -> None:

    global _group_commands_registered

    if not _group_commands_registered:
        first_token = first_command_token(argv)

        def _register_once(name: str, register: Callable[[], None]) -> None:
            if name in registered_command_groups:
                return
            register()
            registered_command_groups.add(name)

        def _register_spawn() -> None:
            from meridian.cli.spawn import register_spawn_commands

            register_spawn_commands(spawn_app)

        def _register_session() -> None:
            from meridian.cli.session_cmd import register_session_commands

            register_session_commands(session_app)

        def _register_work() -> None:
            from meridian.cli.work_cmd import register_work_commands

            register_work_commands(work_app)

        def _register_config() -> None:
            from meridian.cli.config_cmd import register_config_commands

            register_config_commands(config_app)

        def _register_hooks() -> None:
            from meridian.cli.hooks_commands import register_hooks_commands

            register_hooks_commands(hooks_app)

        def _register_task_dir() -> None:
            from meridian.cli.task_dir_cmd import register_task_dir_commands

            register_task_dir_commands(task_dir_app)

        def _register_models() -> None:
            from meridian.cli.models_cmd import register_models_commands

            register_models_commands(models_app)

        def _register_ext() -> None:
            from meridian.cli.ext_cmd import register_ext_commands

            register_ext_commands(app)

        def _register_skills() -> None:
            from meridian.cli.skills_cmd import register_skills_commands

            register_skills_commands(app)

        def _register_telemetry() -> None:
            from meridian.cli.telemetry_cmd import register_telemetry_commands

            register_telemetry_commands(telemetry_app)

        def _register_workspace() -> None:
            from meridian.cli.workspace_cmd import register_workspace_commands

            register_workspace_commands(workspace_app)

        def _register_doctor() -> None:
            from meridian.cli.doctor_cmd import register_doctor_command

            register_doctor_command(app)

        def _register_bootstrap() -> None:
            from meridian.cli.bootstrap_cmd import register_bootstrap_command

            register_bootstrap_command(app)

        def _register_misc() -> None:
            from meridian.cli.misc_commands import register_misc_commands

            register_misc_commands(
                app=app,
                completion_app=completion_app,
                context_app=context_app,
                streaming_app=streaming_app,
                test_app=test_app,
            )

        def _register_sync() -> None:
            from meridian.cli.sync_cmd import register_sync_commands

            register_sync_commands(app)

        def _register_kg() -> None:
            import meridian.cli.kg_cmd as _kg_cmd

            _ = _kg_cmd

        def _register_mermaid() -> None:
            import meridian.cli.mermaid_cmd as _mermaid_cmd

            _ = _mermaid_cmd

        def _register_artifact() -> None:
            import meridian.cli.artifact_cmd as _artifact_cmd

            _ = _artifact_cmd

        def _register_notify() -> None:
            import meridian.cli.notify_cmd as _notify_cmd

            _ = _notify_cmd

        def _register_message() -> None:
            import meridian.cli.message as _message_cmd

            _ = _message_cmd

        def _register_inbox() -> None:
            import meridian.cli.inbox_cmd as _inbox_cmd

            _ = _inbox_cmd

        def _register_machine() -> None:
            import meridian.cli.machine_cmd as _machine_cmd

            _ = _machine_cmd

        def _register_idle() -> None:
            import meridian.cli.idle_cmd as _idle_cmd

            _ = _idle_cmd

        def _register_qi() -> None:
            import meridian.cli.qi_cmd as _qi_cmd

            _ = _qi_cmd

        def _register_report() -> None:
            from meridian.cli.report_cmd import register_report_commands

            register_report_commands(report_app)

        bucket_handlers: dict[str, Callable[[], None]] = {
            "spawn": _register_spawn,
            "session": _register_session,
            "work": _register_work,
            "config": _register_config,
            "hooks": _register_hooks,
            "task-dir": _register_task_dir,
            "models": _register_models,
            "ext": _register_ext,
            "skills": _register_skills,
            "telemetry": _register_telemetry,
            "workspace": _register_workspace,
            "doctor": _register_doctor,
            "bootstrap": _register_bootstrap,
            "misc": _register_misc,
            "sync": _register_sync,
            "kg": _register_kg,
            "mermaid": _register_mermaid,
            "artifact": _register_artifact,
            "notify": _register_notify,
            "message": _register_message,
            "inbox": _register_inbox,
            "machine": _register_machine,
            "idle": _register_idle,
            "qi": _register_qi,
            "report": _register_report,
        }

        registrations: dict[str, tuple[str, Callable[[], None]]] = {
            command_name: (bucket, bucket_handlers[bucket])
            for command_name, bucket in COMMAND_REGISTRATION.items()
        }

        registration = registrations.get(first_token or "")
        if registration is None:
            if is_help_request(argv):
                for group_name, register_fn in set(registrations.values()):
                    _register_once(group_name, register_fn)
                # A registration bucket (e.g. "misc") can back several command
                # groups; mark each command-group name so curated help resolves
                # for all of them, not just the bucket.
                registered_command_groups.update(registrations.keys())
            # Root/default commands and decorator-registered commands (mars, serve, init)
            # do not need group registration. Unknown commands are rejected earlier.
        else:
            group_name, register_fn = registration
            _register_once(group_name, register_fn)
            if first_token:
                registered_command_groups.add(first_token)
            if first_token == "spawn":
                _register_once("report", _register_report)

        if {group for group, _ in registrations.values()}.issubset(registered_command_groups):
            _group_commands_registered = True


def _top_level_command_names() -> set[str]:
    return COMMAND_CATALOG.top_level_names()


def validate_top_level_command(argv: Sequence[str], *, global_harness: str | None = None) -> None:
    if _bootstrap_first_positional_token(argv) is None:
        return
    _bootstrap_validate_top_level_command(
        argv,
        known_commands=_top_level_command_names(),
        global_harness=global_harness,
    )


def _workspace_subcommand(argv: Sequence[str]) -> str | None:
    if not argv or argv[0] != "workspace":
        return None
    for token in argv[1:]:
        if token.startswith("-"):
            continue
        return token
    return None


def _known_child_commands(parent: str) -> set[str]:
    return {
        descriptor.command_path[1]
        for descriptor in COMMAND_CATALOG.all_descriptors()
        if len(descriptor.command_path) >= 2 and descriptor.command_path[0] == parent
    }


def validate_workspace_subcommand(argv: Sequence[str]) -> None:
    subcommand = _workspace_subcommand(argv)
    if subcommand is None:
        return
    if subcommand in _known_child_commands("workspace"):
        return
    raise ValueError(f"error: Unknown command: workspace {subcommand}")


def register_all_commands() -> None:
    """Build the whole tree, including spawn's nested report group, without running it."""
    from meridian.cli import root_commands

    _ = root_commands
    register_commands_for_invocation(["spawn"])
    register_commands_for_invocation(["--help"])
