"""Cyclopts CLI entry point for meridian."""

import os
import subprocess
import sys
from collections.abc import Callable, Generator, Sequence
from contextlib import ExitStack, contextmanager, suppress
from pathlib import Path
from typing import TYPE_CHECKING, Annotated, Literal, cast

from cyclopts import App, Parameter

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
from meridian.cli.argv_normalization import canonicalize_argv
from meridian.cli.bootstrap import (
    extract_global_options as _bootstrap_extract_global_options,
)
from meridian.cli.bootstrap import (
    first_positional_token as _bootstrap_first_positional_token,
)
from meridian.cli.bootstrap import (
    is_root_help_request as _bootstrap_is_root_help_request,
)
from meridian.cli.bootstrap import (
    maybe_bootstrap_runtime_state,
    meridian_managed_env_default,
    temporary_config_env,
)
from meridian.cli.bootstrap import (
    split_passthrough_args as _bootstrap_split_passthrough_args,
)
from meridian.cli.bootstrap import (
    validate_top_level_command as _bootstrap_validate_top_level_command,
)
from meridian.cli.command_groups import COMMAND_REGISTRATION, supports_advanced_help
from meridian.cli.hooks_authority import (
    manual_hook_authority_scope,
    should_suppress_manual_hook_authority,
)
from meridian.cli.invocation import (
    Caller,
    GlobalOptions,
    current_output_sink,
    emit,
    get_global_options,
    invocation_scope,
)
from meridian.cli.invocation import (
    emit_error as _emit_error,
)
from meridian.cli.machine_forward import ParsedCommand, forward_or_parse, refuse
from meridian.cli.mode import RenderMode, is_agent_render_mode, resolve_render_mode
from meridian.cli.output import (
    OutputConfig,
    OutputFormat,
    create_sink,
    flush_sink,
    normalize_output_format,
)
from meridian.cli.params import Stdin, Target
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
from meridian.cli.utils import parse_csv_list
from meridian.env_registry import has_session_env, project_scoped_env_names
from meridian.lib.core.caller_boundary import (
    launcher_boundary,
    sandboxed_state_write_text,
    spawn_refusal_text,
)
from meridian.lib.core.depth import is_managed_meridian_session, is_root_side_effect_process
from meridian.lib.core.logging import warning_cache_scope
from meridian.lib.core.refs import RefNotFound, project_is_named, project_named_scope
from meridian.lib.core.types import harness_choices_text
from meridian.lib.harness.printed import PrintedLaunch, eval_hint
from meridian.lib.launch.permissions import needs_spawn_capability
from meridian.lib.machines.caller import (
    is_machine_call,
    machine_label,
    on_this_machine,
    project_needed_text,
)
from meridian.lib.state.caller import caller_spawn_id
from meridian.lib.state.project_identity import is_same_project, resolve_project_identity
from meridian.lib.state.user_paths import get_user_home
from meridian.lib.telemetry import emit_telemetry

if TYPE_CHECKING:
    from meridian.cli.mars_passthrough import MarsPassthroughRequest, MarsPassthroughResult


_registered_command_groups: set[str] = set()
_group_commands_registered = False


def _extract_global_options(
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


def _split_passthrough_args(argv: Sequence[str]) -> tuple[list[str], tuple[str, ...]]:
    """Split args at ``--`` so cyclopts never sees passthrough tokens.

    Workaround for a cyclopts bug: tokens after ``--`` are supposed to be
    positional-only, but cyclopts still assigns them to unfilled named
    parameters (e.g. ``--prompt`` absorbs ``--add-dir``).  We strip ``--``
    and everything after it before cyclopts parses, stash the passthrough
    tokens on ``GlobalOptions.passthrough_args``, and have handlers read
    them from there instead of from a ``*passthrough`` function parameter.
    """

    return _bootstrap_split_passthrough_args(argv)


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


def _read_primary_prompt_from_stdin(*, explicit_prompt_file_stdin: bool) -> str:
    if sys.stdin.isatty():
        if explicit_prompt_file_stdin:
            raise ValueError("--prompt-file - requires stdin to be piped or redirected")
        raise ValueError("prompt stdin requires stdin to be piped or redirected")
    try:
        prompt_text = sys.stdin.read()
    except UnicodeDecodeError as exc:
        raise ValueError("prompt stdin is not valid UTF-8") from exc
    if not prompt_text:
        raise ValueError("prompt stdin is empty")
    return prompt_text


def _read_primary_prompt_from_file(prompt_file: str) -> str:
    if not prompt_file.strip():
        raise ValueError("prompt file path is empty")
    prompt_path = Path(prompt_file)
    try:
        prompt_text = prompt_path.read_text(encoding="utf-8")
    except FileNotFoundError as exc:
        raise ValueError(f"prompt file not found{on_this_machine()}: {prompt_file}") from exc
    except UnicodeDecodeError as exc:
        raise ValueError(f"prompt file is not valid UTF-8: {prompt_file}") from exc
    if not prompt_text:
        raise ValueError(f"prompt file is empty: {prompt_file}")
    return prompt_text


def _resolve_primary_prompt(prompt: str | None, prompt_file: str | None) -> str | None:
    if prompt is not None and prompt_file is not None:
        raise ValueError("cannot specify both -p and --prompt-file")
    if prompt is not None:
        return prompt
    if prompt_file is not None:
        if prompt_file == "-":
            return _read_primary_prompt_from_stdin(explicit_prompt_file_stdin=True)
        return _read_primary_prompt_from_file(prompt_file)
    return None


@app.default
def root(
    json_mode: Annotated[
        bool,
        Parameter(name="--json", help="Emit command output as JSON.", show=False),
    ] = False,
    output_format: Annotated[
        str | None,
        Parameter(name="--format", help="Set output format: text or json."),
    ] = None,
    config_file: Annotated[
        str | None,
        Parameter(name="--config", help="Path to a user config TOML overlay."),
    ] = None,
    directory: Annotated[
        str | None,
        Parameter(
            name=["-C", "--directory"],
            help=(
                "Run in the project at this path instead of the working directory, as "
                "`git -C` does. To name a project by its ID, use --project."
            ),
        ),
    ] = None,
    project: Annotated[
        str | None,
        Parameter(
            name="--project",
            help=(
                "Run in the project with this ID, as -C <the folder this machine holds it "
                "in> would. The folder is one a command has run in; git worktrees are never "
                "picked, and two clones are refused (use -C). Not `message inbox "
                "--project-id`, which labels a message with the project it is for."
            ),
        ),
    ] = None,
    machine: Annotated[
        str | None,
        Parameter(
            name="--machine",
            help=(
                "Run the command on a saved machine (`meridian machine list`) as if typed "
                "there. Put it after the command words, but before `mars` (`meridian --machine "
                "M mars ...`): after `mars` it is mars's own argument. Paths (-C, "
                "--prompt-file, -f, --config) are paths on that machine."
            ),
        ),
    ] = None,
    yes: Annotated[
        bool,
        Parameter(name="--yes", help="Auto-approve prompts when supported.", show=False),
    ] = False,
    no_input: Annotated[
        bool,
        Parameter(
            name="--no-input",
            help="Disable interactive prompts and fail if input is needed.",
            show=False,
        ),
    ] = False,
    mode: Annotated[
        str | None,
        Parameter(name="--mode", help="Force render mode: agent or human.", show=False),
    ] = None,
    continue_ref: Annotated[
        str | None,
        Target,
        Parameter(
            name="--continue",
            help=(
                "Continue from a session ref: chat id (c123), spawn id (p123), "
                "or raw harness session id. A spawn keeps its ID."
            ),
        ),
    ] = None,
    fork_ref: Annotated[
        str | None,
        Target,
        Parameter(
            name="--fork",
            help=(
                "Fork from a session ref while preserving launch identity "
                "(agent/model/skills): chat id (c123), spawn id (p123), "
                "or raw harness session id."
            ),
        ),
    ] = None,
    fork_fresh_ref: Annotated[
        str | None,
        Target,
        Parameter(
            name="--fork-fresh",
            help=(
                "Fork from a session ref and allow launch identity changes "
                "(agent/model/skills). This may reduce prompt-cache locality."
            ),
        ),
    ] = None,
    from_ref: Annotated[
        str | None,
        Parameter(
            name="--from",
            help=(
                "Start a fresh primary session with context from a prior spawn or "
                "session ref. Does not fork transcript lineage."
            ),
        ),
    ] = None,
    references: Annotated[
        tuple[str, ...],
        Parameter(
            name=["--file", "-f"],
            help="Reference files to include in primary prompt context (repeatable).",
            negative_iterable=(),
        ),
    ] = (),
    prompt_file: Annotated[
        str | None,
        Stdin,
        Parameter(
            name="--prompt-file",
            help="Read primary prompt text from a file. Use '-' to read stdin.",
            allow_leading_hyphen=True,
        ),
    ] = None,
    prompt: Annotated[
        str | None,
        Parameter(
            name=["-p", "--prompt"],
            help="Inline literal primary prompt text.",
        ),
    ] = None,
    skills: Annotated[
        tuple[str, ...],
        Parameter(
            name="--skills",
            help="Comma-separated skill overrides for the primary agent. Repeatable.",
            negative_iterable=(),
        ),
    ] = (),
    goal: Annotated[
        str | None,
        Parameter(
            name="--goal",
            help="Completion goal injected as a bounded completion contract.",
        ),
    ] = None,
    model: Annotated[
        str | None,
        Parameter(name=["--model", "-m"], help="Model id or alias for primary harness."),
    ] = None,
    harness: Annotated[
        str | None,
        Parameter(
            name="--harness",
            help=f"Force harness id ({harness_choices_text()}).",
        ),
    ] = None,
    agent: Annotated[
        str | None,
        Parameter(
            name=["--agent", "-a"],
            help='Agent profile name for the primary agent. Use -a "" for no profile.',
        ),
    ] = None,
    work: Annotated[
        str,
        Parameter(name="--work", help="Attach the primary session to a work item id."),
    ] = "",
    task_dir: Annotated[
        str | None,
        Parameter(
            name="--task-dir",
            help=(
                "Override the source-code edit directory for this primary launch only. "
                "Does not modify the work item's task_dir setting. "
                "Relative -f paths resolve against this directory."
            ),
        ),
    ] = None,
    yolo: Annotated[
        bool,
        Parameter(
            name="--yolo",
            help=(
                "Shorthand for --approval never: no tool-call approval prompts. "
                "The sandbox is unchanged."
            ),
        ),
    ] = False,
    autocompact: Annotated[
        int | None,
        Parameter(
            name="--autocompact",
            help="Autocompact token threshold (minimum 1000). Overrides agent profile.",
        ),
    ] = None,
    autocompact_pct: Annotated[
        int | None,
        Parameter(
            name="--autocompact-pct",
            help="Percentage of context window for autocompact (1-100). Overrides agent profile.",
        ),
    ] = None,
    effort: Annotated[
        str | None,
        Parameter(
            name="--effort",
            help=(
                "Effort level: auto, none, minimal, low, medium, high, xhigh, max. Mars moves "
                "it to a level the model and harness take."
            ),
        ),
    ] = None,
    sandbox: Annotated[
        str | None,
        Parameter(
            name="--sandbox",
            help=("Sandbox mode: default, read-only, workspace-write, danger-full-access."),
        ),
    ] = None,
    network: Annotated[
        Literal["allow", "deny", "allowlist"] | None,
        Parameter(
            name="--network",
            help="Shell network mode: allow, deny, or allowlist.",
        ),
    ] = None,
    network_allow: Annotated[
        tuple[str, ...],
        Parameter(
            name="--network-allow",
            help=(
                "Add a host to the shell network allow set (repeatable); dropped unless "
                "the network mode is allowlist."
            ),
            negative_iterable=(),
        ),
    ] = (),
    network_deny: Annotated[
        tuple[str, ...],
        Parameter(
            name="--network-deny",
            help="Add a host to the shell network deny set (repeatable).",
            negative_iterable=(),
        ),
    ] = (),
    approval: Annotated[
        str | None,
        Parameter(
            name="--approval",
            help=(
                "Approval mode: default, confirm, auto (approves without prompting; scope "
                "varies by harness), never (no prompts). Overrides agent profile."
            ),
        ),
    ] = None,
    timeout: Annotated[
        float | None,
        Parameter(name="--timeout", help="Maximum runtime in minutes."),
    ] = None,
    dry_run: Annotated[
        bool,
        Parameter(name="--dry-run", help="Preview launch command without starting harness."),
    ] = False,
    ignore_direnv: Annotated[
        bool | None,
        Parameter(help="Undo inherited direnv changes before launching the harness."),
    ] = None,
) -> None:
    """Launch or resume the primary harness."""

    if yolo and approval is not None:
        raise ValueError("Cannot combine --yolo with --approval.")

    resolved_prompt = _resolve_primary_prompt(prompt, prompt_file)
    parsed_skills: list[str] = []
    for token in skills:
        parsed_skills.extend(parse_csv_list(token, field_name="skills"))

    try:
        options = get_global_options()
    except RuntimeError:
        from meridian.cli.mode import parse_render_mode

        resolved = normalize_output_format(requested=output_format, json_mode=json_mode)
        forced_mode = parse_render_mode(mode) if mode is not None else None
        options = GlobalOptions(
            output=OutputConfig(format=resolved),
            config_file=config_file,
            harness=harness,
            yes=yes,
            no_input=no_input,
            render_mode=resolve_render_mode(
                forced=forced_mode,
                stdin_isatty=sys.stdin.isatty(),
                stdout_isatty=sys.stdout.isatty(),
            ),
        )

    with invocation_scope(options):
        global_harness = options.harness
        explicit_harness = harness.strip() if harness is not None and harness.strip() else None
        if global_harness and explicit_harness and global_harness != explicit_harness:
            raise ValueError(
                f"Conflicting harness selections: '{global_harness}' and '{explicit_harness}'."
            )

        normalized_task_dir = (task_dir or "").strip() or None

        from meridian.cli import primary_launch
        from meridian.cli.relocate_prompt import launch_or_offer_relocate

        def launch(launch_anyway: bool) -> primary_launch.PrimaryLaunchOutput:
            return primary_launch.run_primary_launch(
                project_root=options.project_root,
                continue_ref=continue_ref,
                fork_ref=fork_ref,
                fork_fresh_ref=fork_fresh_ref,
                from_ref=from_ref,
                model=model,
                harness=global_harness or explicit_harness,
                agent=agent,
                work=work,
                task_dir=normalized_task_dir,
                yolo=yolo,
                approval=approval,
                autocompact=autocompact,
                autocompact_pct=autocompact_pct,
                effort=effort,
                sandbox=sandbox,
                network=network,
                network_allow=network_allow,
                network_deny=network_deny,
                timeout=timeout,
                dry_run=dry_run,
                ignore_direnv=ignore_direnv,
                passthrough=options.passthrough_args,
                reference_files=tuple(references),
                prompt=resolved_prompt,
                skills=tuple(parsed_skills),
                goal=goal,
                launch_anyway=launch_anyway,
                print_only=options.prints_launch,
            )

        output = launch_or_offer_relocate(
            launch,
            interactive=(
                not dry_run
                and not options.prints_launch
                and not options.no_input
                and sys.stdin.isatty()
                and sys.stderr.isatty()
            ),
        )
        if output.printed is not None:
            _emit_printed(output.printed)
        else:
            emit(output)
        if output.shell_status != 0:
            # The invocation's ExitStack still flushes the sink on the way out.
            raise SystemExit(output.shell_status)


def _emit_printed(printed: PrintedLaunch) -> None:
    """The command on stdout; the hint and warnings on stderr, whatever stdout is."""

    sink = current_output_sink()
    emit(printed)
    sink.status(f"hint: {eval_hint(printed.argv[0])}")
    for warning in printed.warnings:
        sink.warning(warning)


@app.command(name="serve")
def serve() -> None:
    """Start FastMCP server on stdio."""
    from meridian.server.main import run_server

    run_server()


def _execute_mars_passthrough(
    request: "MarsPassthroughRequest",
) -> "MarsPassthroughResult":
    from meridian.cli import mars_passthrough

    return mars_passthrough.execute_mars_passthrough(request, run=subprocess.run, stderr=sys.stderr)


def _run_mars_passthrough(
    args: Sequence[str],
    *,
    output_format: str | None = None,
) -> None:
    from meridian.cli import mars_passthrough

    return mars_passthrough.run_mars_passthrough(
        args,
        output_format=output_format,
        parse_request=mars_passthrough.parse_mars_passthrough,
        execute_request=_execute_mars_passthrough,
        stdout=sys.stdout,
        stderr=sys.stderr,
    )


@app.command(name="mars")
def mars(
    *args: Annotated[
        str,
        Parameter(
            help="Arguments forwarded to mars.",
            show=False,
        ),
    ],
) -> None:
    """Forward all arguments to the bundled mars CLI."""

    _run_mars_passthrough(args, output_format=get_global_options().output.format)


@app.command(name="init")
def init_alias(
    path: Annotated[
        str | None,
        Parameter(name="path", help="Optional project path to initialize."),
    ] = None,
    link: Annotated[
        list[str] | None,
        Parameter(
            name="--link",
            help="Link .mars/ into tool directory after config bootstrap (for example .claude).",
        ),
    ] = None,
    add: Annotated[
        list[str] | None,
        Parameter(
            name="--add",
            help="Package specifier(s) to install (e.g. owner/repo). Repeatable.",
        ),
    ] = None,
) -> None:
    """Initialize meridian in the current project or provided path."""

    from meridian.cli import mars_passthrough
    from meridian.lib.ops.config import ConfigInitInput, config_init_sync

    project_root = mars_passthrough.resolve_init_project_root(path)

    if add or link:
        from meridian.lib.ops.init_ops import run_init_flow

        result = run_init_flow(
            project_root=project_root,
            add_sources=add or [],
            link_targets=link,
            output_format=get_global_options().output.format,
        )
        emit(result)
        return

    emit(config_init_sync(ConfigInitInput(project_root=project_root.as_posix())))


def _first_command_token(argv: Sequence[str]) -> str | None:
    for arg in argv:
        if not arg.startswith("-"):
            return arg
    return None


def _is_help_request(argv: Sequence[str]) -> bool:
    return any(token in {"--help", "-h"} for token in argv)


def _register_commands_for_invocation(argv: Sequence[str]) -> None:

    global _group_commands_registered

    if not _group_commands_registered:
        first_token = _first_command_token(argv)

        def _register_once(name: str, register: Callable[[], None]) -> None:
            if name in _registered_command_groups:
                return
            register()
            _registered_command_groups.add(name)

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
            if _is_help_request(argv):
                for group_name, register_fn in set(registrations.values()):
                    _register_once(group_name, register_fn)
                # A registration bucket (e.g. "misc") can back several command
                # groups; mark each command-group name so curated help resolves
                # for all of them, not just the bucket.
                _registered_command_groups.update(registrations.keys())
            # Root/default commands and decorator-registered commands (mars, serve, init)
            # do not need group registration. Unknown commands are rejected earlier.
        else:
            group_name, register_fn = registration
            _register_once(group_name, register_fn)
            if first_token:
                _registered_command_groups.add(first_token)
            if first_token == "spawn":
                _register_once("report", _register_report)

        if {group for group, _ in registrations.values()}.issubset(_registered_command_groups):
            _group_commands_registered = True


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


def _top_level_command_names() -> set[str]:
    return COMMAND_CATALOG.top_level_names()


def _validate_top_level_command(argv: Sequence[str], *, global_harness: str | None = None) -> None:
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
    claims, or is refused: run there, a read would answer for the home directory as if it were
    the caller's project, and a write would make a project of it.
    """

    from meridian.cli.project_reentry import continue_ref, reenter_owner_project
    from meridian.cli.utils import resolve_cli_project_root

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
        refuse(descriptor, "not_found", exc.text_on(on_this_machine()))
    except ValueError as exc:
        refuse(descriptor, "usage", str(exc))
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


def _launch_prints(
    argv: Sequence[str], *, harness: str | None, command_path: tuple[str, ...] | None
) -> bool:
    """Startup's one decision that a primary launch prints its command (``launch_prints``).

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
    from meridian.lib.launch.print_only import launch_prints

    return launch_prints(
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


def _known_child_commands(parent: str) -> set[str]:
    return {
        descriptor.command_path[1]
        for descriptor in COMMAND_CATALOG.all_descriptors()
        if len(descriptor.command_path) >= 2 and descriptor.command_path[0] == parent
    }


def _validate_workspace_subcommand(argv: Sequence[str]) -> None:
    subcommand = _workspace_subcommand(argv)
    if subcommand is None:
        return
    if subcommand in _known_child_commands("workspace"):
        return
    print(f"error: Unknown command: workspace {subcommand}", file=sys.stderr)
    raise SystemExit(1)


def _is_root_help_request(argv: Sequence[str]) -> bool:
    return _bootstrap_is_root_help_request(argv)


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


def resolve_tool_command(argv: Sequence[str]) -> CommandDescriptor:
    """Resolve a tool call with the dispatch grammar, without running its handler.

    Help is read-only, but validate its command too: Cyclopts otherwise accepts unknown
    commands when a help flag is present. Required arguments may be omitted for help.
    """
    from cyclopts.exceptions import CycloptsError, MissingArgumentError

    from meridian.cli.cyclopts_internals import parse_command
    from meridian.cli.startup.catalog import VERSION_DESCRIPTOR

    try:
        args = canonicalize_argv(argv)
        cleaned, _ = _bootstrap_extract_global_options(
            args,
            normalize_output_format=lambda requested, json: normalize_output_format(
                requested=requested, json_mode=json
            ),
        )
        cleaned, _ = _split_passthrough_args(cleaned)
        _register_commands_for_invocation(cleaned)
        command, _ = parse_command(app, cleaned, print_error=False, exit_on_error=False)
        informational = isinstance(getattr(command, "__self__", None), App)
        if informational:
            first_token = _first_command_token(cleaned)
            if first_token is None or supports_advanced_help(first_token):
                cleaned = [arg for arg in cleaned if arg != "--advanced"]
            cleaned = [arg for arg in cleaned if arg not in {*app.help_flags, *app.version_flags}]
            with suppress(MissingArgumentError):
                parse_command(app, cleaned, print_error=False, exit_on_error=False)
            return VERSION_DESCRIPTOR
        path, _, _ = app.parse_commands(cleaned)
        descriptor = COMMAND_CATALOG.get(tuple(path))
        if descriptor is None:
            raise ValueError("command has no startup-catalog descriptor")
        return descriptor
    except (CycloptsError, SystemExit) as exc:
        raise ValueError(str(exc).strip() or "command did not resolve") from None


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

    early_descriptor = classify_invocation(args, COMMAND_CATALOG)
    try:
        cleaned_args, options, machine_name, project_id = _extract_global_options(args)
    except SystemExit as exc:
        if (
            early_descriptor is not None
            and isinstance(exc.code, str)
            and emit_startup_error(early_descriptor.startup_error, exc.code, json_mode=json_mode)
        ):
            raise SystemExit(1) from None
        raise
    if not (cleaned_args and cleaned_args[0] == "mars"):
        cleaned_args, passthrough_args = _split_passthrough_args(cleaned_args)
        options = options.model_copy(update={"passthrough_args": passthrough_args})
    help_advanced = False
    if _is_help_request(cleaned_args) and "--advanced" in cleaned_args:
        first_token = _first_command_token(cleaned_args)
        help_advanced = supports_advanced_help(first_token or "")
        if help_advanced:
            cleaned_args = [arg for arg in cleaned_args if arg != "--advanced"]
        elif first_token is not None:
            print('error: Unknown option: "--advanced".', file=sys.stderr)
            raise SystemExit(1)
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

    descriptor = classify_invocation(cleaned_args, COMMAND_CATALOG)
    with invocation_scope(options):
        if descriptor is not None and not _is_help_request(cleaned_args):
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
    if _is_root_help_request(cleaned_args):
        print(render_root_help(agent_mode=effective_agent_mode), end="")
        return

    _validate_top_level_command(cleaned_args, global_harness=options.harness)
    _validate_workspace_subcommand(cleaned_args)

    _record_typed_path(options.render_mode)
    # Decide the machine before anything is prepared here: a command that runs on another
    # machine changes no directory, state or environment of this one.
    _register_commands_for_invocation(cleaned_args)
    with invocation_scope(options), project_named_scope(options.project_named):
        parsed = forward_or_parse(raw_args, cleaned_args, descriptor, machine_name)
        # Like `git -C`, a directory that isn't there fails: ignored, a typo would act in the
        # directory the command started in, which on a call from another machine is its home.
        if options.project_root is not None and not options.project_root.is_dir():
            refuse(
                descriptor,
                "not_found",
                f"-C {options.project_root}: no such directory{on_this_machine()}",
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

    if cleaned_args and cleaned_args[0] == "mars":
        _emit_usage_command_invoked(cleaned_args)
        with _directory_env_scope(options.project_root, options.project_named):
            _run_mars_passthrough(cleaned_args[1:], output_format=options.output.format)

    startup_class = (
        descriptor.startup_class if descriptor is not None else StartupClass.PRIMARY_LAUNCH
    )
    help_request = _is_help_request(cleaned_args)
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
    prints_launch = False
    with (
        invocation_scope(options),
        project_named_scope(options.project_named),
        manual_hook_authority_scope(
            suppress=should_suppress_manual_hook_authority(argv=cleaned_args)
        ),
    ):
        if not bootstrap_skipped:
            # A printed launch writes nothing, so startup treats it like a dry run.
            prints_launch = _launch_prints(
                cleaned_args,
                harness=options.harness,
                command_path=descriptor.command_path if descriptor is not None else None,
            )
            if prints_launch:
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
                "prints_launch": prints_launch,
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
                    # `forward_or_parse` has parsed it already: a parse error exited there.
                    app(cleaned_args)
                except SystemExit:
                    raise
                except TimeoutError as exc:
                    _emit_error(_operation_error_message(exc), exit_code=124)
                except RefNotFound as exc:
                    _emit_error(exc.text_on(on_this_machine()), kind="not_found")
                except (KeyError, ValueError, FileNotFoundError, OSError, RuntimeError) as exc:
                    _emit_error(_operation_error_message(exc))
