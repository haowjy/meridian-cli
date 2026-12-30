"""CLI command handlers for spawn.* operations."""

import os
import re
import sys
from collections.abc import Callable
from functools import partial
from pathlib import Path
from typing import TYPE_CHECKING, Annotated, Any, Literal

import structlog
from cyclopts import App, Parameter

from meridian.cli.argv_normalization import validate_fork_mode
from meridian.cli.ext_registration import register_extension_cli_group
from meridian.cli.help_tiers import ADVANCED_PARAMS
from meridian.cli.invocation import Emitter, current_output_sink, emit, get_global_options
from meridian.cli.params import (
    CHAT_REF_FORMS,
    INSPECT_REF_FORMS,
    RUNNING_REF_FORMS,
    SELECTORS_NOTE,
    Carried,
    Stdin,
    Target,
)
from meridian.cli.utils import (
    parse_csv_list,
    resolve_cli_observer_context,
    resolve_cli_project_root,
)
from meridian.lib.context.runtime import RuntimeContext
from meridian.lib.core.domain import ACTIVE_SPAWN_STATUSES, ALL_SPAWN_STATUSES, SpawnStatus
from meridian.lib.core.types import harness_names_text
from meridian.lib.core.util import FormatContext
from meridian.lib.extensions.registry import get_command_registry
from meridian.lib.machines.caller import (
    command_for_reader,
    read_parameter_text,
    require_own_session,
)
from meridian.lib.state.caller import caller_spawn_id

if TYPE_CHECKING:
    from meridian.lib.bootstrap.services import RuntimeReadContext, RuntimeWriteContext
    from meridian.lib.ops.spawn.models import (
        SpawnActionOutput,
        SpawnLaunchOptionUpdates,
        SpawnShowInput,
        SpawnStatusInput,
    )

logger = structlog.get_logger(__name__)
_LISTABLE_SPAWN_STATUS_VALUES = tuple(
    status
    for status in ALL_SPAWN_STATUSES
    if status not in {SpawnStatus.QUEUED, SpawnStatus.FINALIZING}
)
_ACTIVE_VIEW_STATUSES: tuple[SpawnStatus, ...] = tuple(
    status for status in ALL_SPAWN_STATUSES if status in ACTIVE_SPAWN_STATUSES
)
_SPAWN_USAGE_EPILOGUE = (
    "Spawns detach by default. Launch, then track:\n\n"
    "  meridian spawn --prompt-file PATH    Launch; returns a spawn ID\n"
    "  meridian spawn wait ID              Collect the result\n\n"
    "Pass --no-bg to wait in the foreground and return the child's exit code.\n"
    "A detached launch survives its terminal closing. If the launch command was killed,\n"
    "reconcile with `meridian spawn wait` or `meridian spawn status`.\n"
)

_SPAWN_WAIT_HELP_EPILOGUE = (
    "Without spawn ids, discovers running descendants and finished background\n"
    "children whose results you have not consumed. Returns at most 32 already-\n"
    "finished children as lookup headers; children waited to completion keep\n"
    "their report bodies. On return it also lists children that appeared while\n"
    "the wait ran, without waiting on or consuming them.\n"
    "Exits cleanly at a safe checkpoint;\n"
    "re-invoke to keep waiting.\n\n"
    "Examples:\n\n"
    "  meridian spawn wait\n\n"
    "  meridian spawn wait p123\n"
)


def _prepare_spawn_runtime_read() -> "RuntimeReadContext":
    from meridian.lib.bootstrap.services import prepare_for_runtime_read

    return prepare_for_runtime_read(resolve_cli_project_root())


def _prepare_spawn_runtime_write() -> "RuntimeWriteContext":
    from meridian.lib.bootstrap.services import prepare_for_runtime_write

    logger.debug("spawn_launcher_phase", phase="bootstrap", launcher_pid=os.getpid())
    prepared = prepare_for_runtime_write(resolve_cli_project_root())
    logger.debug(
        "spawn_launcher_phase",
        phase="bootstrap_complete",
        launcher_pid=os.getpid(),
    )
    return prepared


def _foreground_spawn_id_notifier(*, quiet: bool) -> Callable[[str], None] | None:
    if quiet or get_global_options().output.format == "json":
        return None
    sink = current_output_sink()

    def _notify(spawn_id: str) -> None:
        sink.status(f"Spawn id: {spawn_id}")
        from meridian.cli.output import flush_sink

        flush_sink(sink)

    return _notify


def _spawn_create_exit_code(result: "SpawnActionOutput") -> int:
    if result.exit_code is not None:
        return result.exit_code
    if result.status in {"succeeded", "running", "finalizing", "dry-run"}:
        return 0
    return 1


def _emit_spawn_warnings(*results: "SpawnActionOutput") -> None:
    """Emit action warnings on stderr; JSON also keeps them in the result."""

    sink = current_output_sink()
    for result in results:
        if result.warning:
            sink.warning(result.warning)


def _read_text_from_stdin(*, label: str) -> str:
    if sys.stdin.isatty():
        raise ValueError(f"--{label}-file - requires stdin to be piped or redirected")
    try:
        text = sys.stdin.read()
    except UnicodeDecodeError as exc:
        raise ValueError(f"{label} stdin is not valid UTF-8") from exc
    if not text:
        raise ValueError(f"{label} stdin is empty")
    return text


def _resolve_rearm_reason(reason: str | None, reason_file: str | None) -> str:
    if reason is not None and reason_file is not None:
        raise ValueError("cannot specify both --reason and --reason-file")
    if reason_file is None:
        text = reason
    elif reason_file == "-":
        text = _read_text_from_stdin(label="reason")
    else:
        text = read_parameter_text(Carried.REASON, reason_file, label="reason")
    if text is None:
        raise ValueError('reason required: pass --reason "..." or --reason-file PATH')
    if not text.strip():
        raise ValueError("reason is empty")
    return text.strip()


def _resolve_spawn_prompt(
    prompt: str | None,
    prompt_file: str | None,
    *,
    has_files: bool,
) -> str:
    if prompt is not None and prompt_file is not None:
        raise ValueError("cannot specify both -p and --prompt-file")
    if prompt is not None:
        return prompt
    if prompt_file is not None:
        if prompt_file == "-":
            return _read_text_from_stdin(label="prompt")
        return read_parameter_text(Carried.PROMPT, prompt_file, label="prompt")
    if has_files:
        return ""
    raise ValueError("prompt required: pass -p/--prompt or --prompt-file")


def _edit_distance(left: str, right: str) -> int:
    distances = [[0] * (len(right) + 1) for _ in range(len(left) + 1)]
    for left_index in range(len(left) + 1):
        distances[left_index][0] = left_index
    for right_index in range(len(right) + 1):
        distances[0][right_index] = right_index

    for left_index, left_char in enumerate(left, start=1):
        for right_index, right_char in enumerate(right, start=1):
            distances[left_index][right_index] = min(
                distances[left_index - 1][right_index] + 1,
                distances[left_index][right_index - 1] + 1,
                distances[left_index - 1][right_index - 1] + (left_char != right_char),
            )
            if (
                left_index > 1
                and right_index > 1
                and left_char == right[right_index - 2]
                and left[left_index - 2] == right_char
            ):
                distances[left_index][right_index] = min(
                    distances[left_index][right_index],
                    distances[left_index - 2][right_index - 2] + 1,
                )
    return distances[-1][-1]


def _validate_positional_spawn_prompt(
    prompt: str | None,
    *,
    subcommands: frozenset[str],
) -> None:
    if prompt is None or prompt in subcommands or re.fullmatch(r"[a-z][a-z-]*", prompt) is None:
        return
    closest = min(subcommands, key=lambda command: (_edit_distance(prompt, command), command))
    suggestion = (
        f"; did you mean 'meridian spawn {closest}'?"
        if _edit_distance(prompt, closest) <= 2
        else ""
    )
    raise ValueError(
        f"unknown spawn subcommand '{prompt}'{suggestion}\n"
        f"Valid spawn subcommands: {', '.join(sorted(subcommands))}.\n"
        "To force a literal one-word prompt, use --prompt."
    )


def _shared_launch_input_kwargs(
    *,
    dry_run: bool,
    verbose: bool,
    quiet: bool,
    stream: bool,
    background: bool,
    project_root: str | None,
    timeout: float | None,
    resident_rearm_budget: int | None,
    approval: str | None,
    autocompact: int | None,
    autocompact_pct: int | None,
    effort: str | None,
    sandbox: str | None,
    network: Literal["allow", "deny", "allowlist"] | None,
    network_allow: tuple[str, ...],
    network_deny: tuple[str, ...],
    harness: str | None,
    passthrough_args: tuple[str, ...],
    debug: bool,
    task_ping_interval: str | None,
    task_ping_reset_on_activity: bool | None,
    env: tuple[str, ...],
    ignore_direnv: bool | None = None,
) -> "SpawnLaunchOptionUpdates":
    from meridian.lib.launch.request import NetworkOverrides

    return {
        "dry_run": dry_run,
        "verbose": verbose,
        "quiet": quiet,
        "stream": stream,
        "background": background,
        "project_root": project_root,
        "timeout": timeout,
        "resident_rearm_budget": resident_rearm_budget,
        "approval": approval,
        "autocompact": autocompact,
        "autocompact_pct": autocompact_pct,
        "effort": effort,
        "sandbox": sandbox,
        "network": NetworkOverrides(
            mode=network,
            allow=network_allow,
            deny=network_deny,
        ),
        "harness": harness,
        "passthrough_args": passthrough_args,
        "debug": debug,
        "task_ping_interval": task_ping_interval,
        "task_ping_reset_on_activity": task_ping_reset_on_activity,
        "env": env,
        "ignore_direnv": ignore_direnv,
    }


def _spawn_create(
    subcommands: frozenset[str],
    emit: Emitter,
    positional_prompt: Annotated[
        str | None,
        Parameter(
            name="prompt",
            help="Inline literal prompt.",
        ),
    ] = None,
    *extra_positional: Annotated[str, Parameter(show=False)],
    ignore_direnv: Annotated[
        bool | None,
        Parameter(
            group=ADVANCED_PARAMS,
            help="Undo inherited direnv changes before launching the harness.",
        ),
    ] = None,
    prompt: Annotated[
        str | None,
        Parameter(
            name=["--prompt", "-p"],
            help="Inline literal prompt. Prefer --prompt-file for delegation.",
        ),
    ] = None,
    prompt_file: Annotated[
        str | None,
        Carried.PROMPT,
        Stdin,
        Parameter(
            name="--prompt-file",
            help=("Read prompt text here, also with --machine. Use '-' to read stdin."),
            allow_leading_hyphen=True,
        ),
    ] = None,
    template_vars: Annotated[
        tuple[str, ...],
        Parameter(
            name="--prompt-var",
            group=ADVANCED_PARAMS,
            help=(
                "Prompt template variables in KEY=VALUE form (repeatable). "
                "Replaces double-curly {{KEY}} placeholders in the prompt file "
                "at launch."
            ),
            negative_iterable=(),
        ),
    ] = (),
    model: Annotated[
        str | None,
        Parameter(
            name=["--model", "-m"],
            help="Model id or alias. Overrides agent profile and config defaults.",
        ),
    ] = None,
    references: Annotated[
        tuple[str, ...],
        Carried.REFERENCES,
        Parameter(
            name=["--file", "-f"],
            help=("Attach reference files to the spawn (repeatable). Does not supply prompt text."),
            negative_iterable=(),
        ),
    ] = (),
    context_from: Annotated[
        tuple[str, ...],
        Parameter(
            name=["--from"],
            help=(
                "Start a fresh spawn with context from a prior spawn or chat/session "
                "(repeatable). When the first source is in the same project (local or "
                "<machine>/<id>), inherits its explicit "
                "agent/model/harness/effort/approval/sandbox (not --skills; typed flags win "
                "and a different -a puts its profile above inherited choices), "
                "and inherits the source's work item when neither --work nor the ambient "
                "session provides one."
            ),
            negative_iterable=(),
        ),
    ] = (),
    agent: Annotated[
        str | None,
        Parameter(
            name=["--agent", "-a"],
            help='Agent profile name to execute. Use -a "" for no profile.',
        ),
    ] = None,
    skills: Annotated[
        str | None,
        Parameter(
            name=["--skills", "-s"],
            help="Comma-separated ad-hoc skills to load. Merged with agent profile skills.",
        ),
    ] = None,
    desc: Annotated[
        str,
        Parameter(
            name=["--desc", "--description"],
            group=ADVANCED_PARAMS,
            help="Short description for the spawn.",
        ),
    ] = "",
    goal: Annotated[
        str | None,
        Parameter(
            name="--goal",
            help=("Completion goal for this spawn. Injected as a bounded completion contract."),
        ),
    ] = None,
    work: Annotated[
        str,
        Parameter(
            name="--work",
            help=(
                "Associate the spawn with a work item id. Takes precedence\n"
                "over ambient session work and --from inheritance."
            ),
        ),
    ] = "",
    task_dir: Annotated[
        str | None,
        Parameter(
            name="--task-dir",
            help=(
                "Override the source-code edit directory for this spawn only. "
                "Does not modify the work item's task_dir setting "
                "(check with `meridian task-dir`; rebind with "
                "`meridian work task-dir <path>`). "
                "Relative -f paths resolve against this directory."
            ),
        ),
    ] = None,
    dry_run: Annotated[
        bool,
        Parameter(name="--dry-run", help="Preview without executing harness."),
    ] = False,
    verbose: Annotated[
        bool,
        Parameter(
            name="--verbose",
            group=ADVANCED_PARAMS,
            help="Enable verbose spawn logging.",
        ),
    ] = False,
    metadata: Annotated[
        bool,
        Parameter(
            name="--metadata",
            group=ADVANCED_PARAMS,
            help=(
                "Include detailed spawn metadata in text output "
                "(report-first view remains primary)."
            ),
        ),
    ] = False,
    quiet: Annotated[
        bool,
        Parameter(
            name="--quiet",
            group=ADVANCED_PARAMS,
            help="Reduce non-essential command output.",
        ),
    ] = False,
    stream: Annotated[
        bool,
        Parameter(
            name="--stream",
            help="Stream raw foreground harness output (debug only; use --no-bg).",
            show=False,
        ),
    ] = False,
    background: Annotated[
        bool | None,
        Parameter(
            name=["--background", "--bg"],
            help="Detach by default. Pass --no-bg for the foreground. Overrides spawn.auto_bg.",
        ),
    ] = None,
    timeout: Annotated[
        float | None,
        Parameter(
            name="--timeout",
            group=ADVANCED_PARAMS,
            help="Maximum runtime in minutes before spawn timeout.",
        ),
    ] = None,
    resident_rearm_budget: Annotated[
        int | None,
        Parameter(
            name="--resident-rearm-budget",
            group=ADVANCED_PARAMS,
            help="Maximum resident deadline extensions; unlimited when omitted.",
        ),
    ] = None,
    approval: Annotated[
        str | None,
        Parameter(
            name="--approval",
            group=ADVANCED_PARAMS,
            help=(
                "Approval mode: default, confirm, auto (approves without prompting; scope "
                "varies by harness), never (no prompts). Overrides agent profile."
            ),
        ),
    ] = None,
    autocompact: Annotated[
        int | None,
        Parameter(
            name="--autocompact",
            group=ADVANCED_PARAMS,
            help="Autocompact token threshold (minimum 1000). Overrides agent profile.",
        ),
    ] = None,
    autocompact_pct: Annotated[
        int | None,
        Parameter(
            name="--autocompact-pct",
            group=ADVANCED_PARAMS,
            help="Percentage of context window for autocompact (1-100). Overrides agent profile.",
        ),
    ] = None,
    effort: Annotated[
        str | None,
        Parameter(
            name="--effort",
            group=ADVANCED_PARAMS,
            help=(
                "Effort level: auto, none, minimal, low, medium, high, xhigh, max. Overrides "
                "agent profile. Mars moves it to a level the model and harness take."
            ),
        ),
    ] = None,
    sandbox: Annotated[
        str | None,
        Parameter(
            name="--sandbox",
            group=ADVANCED_PARAMS,
            help=(
                "Sandbox mode passed to harness "
                "(e.g., read-only, workspace-write). Overrides agent profile. If unset, "
                "inherits the caller's floor when present."
            ),
        ),
    ] = None,
    harness: Annotated[
        str | None,
        Parameter(
            name="--harness",
            group=ADVANCED_PARAMS,
            help=f"Force harness id ({harness_names_text()}). Overrides agent profile.",
        ),
    ] = None,
    network: Annotated[
        Literal["allow", "deny", "allowlist"] | None,
        Parameter(
            name="--network",
            group=ADVANCED_PARAMS,
            help=(
                "Shell network mode. Overrides the profile mode for this launch. If unset, "
                "the sandbox's network default is capped by the caller's policy."
            ),
        ),
    ] = None,
    network_allow: Annotated[
        tuple[str, ...],
        Parameter(
            name="--network-allow",
            group=ADVANCED_PARAMS,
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
            group=ADVANCED_PARAMS,
            help="Add a host to the shell network deny set (repeatable).",
            negative_iterable=(),
        ),
    ] = (),
    yolo: Annotated[
        bool,
        Parameter(
            name="--yolo",
            group=ADVANCED_PARAMS,
            help=(
                "Shorthand for --approval never: no tool-call approval prompts. "
                "The sandbox is unchanged."
            ),
        ),
    ] = False,
    continue_from: Annotated[
        str | None,
        Target,
        Parameter(
            name="--continue",
            help=(
                "Continue a session ref: chat ID, spawn ID, or raw harness session ID. "
                "The spawn keeps its ID. Needs a follow-up prompt (-p or --prompt-file)."
            ),
        ),
    ] = None,
    fork_from: Annotated[
        str | None,
        Target,
        Parameter(
            name="--fork",
            help=(
                "Fork from a chat ID, spawn ID, or native session ID, pinning its harness, "
                "checkout, agent, model and skills. With -a, -m or --skills, acts as --fork-fresh."
            ),
        ),
    ] = None,
    fork_fresh_from: Annotated[
        str | None,
        Target,
        Parameter(
            name="--fork-fresh",
            help=(
                "Fork from a session ref, pinning its harness and checkout while applying "
                "--from inheritance (allowing -a, -m or --skills changes)."
            ),
        ),
    ] = None,
    task_ping_interval: Annotated[
        str | None,
        Parameter(
            name="--task-ping-interval",
            group=ADVANCED_PARAMS,
            help=(
                "Default background-task ping interval for spawned Pi "
                "(e.g. 90m, 1h, 3300). Overrides the 55m extension default."
            ),
        ),
    ] = None,
    task_ping_reset_on_activity: Annotated[
        bool | None,
        Parameter(
            name="--task-ping-reset-on-activity",
            group=ADVANCED_PARAMS,
            help=(
                "When true, reset each task's ping deadline on log output or "
                "task tool touch (default true when unset)."
            ),
        ),
    ] = None,
    debug: Annotated[
        bool,
        Parameter(
            name="--debug",
            help="Enable wire-level debug tracing to debug.jsonl.",
            show=False,
        ),
    ] = False,
    env: Annotated[
        tuple[str, ...],
        Parameter(
            name="--env",
            group=ADVANCED_PARAMS,
            help=(
                "Environment variables for the spawned harness "
                "in KEY=VALUE form (repeatable). "
                "Overrides config-level [env] defaults."
            ),
            negative_iterable=(),
        ),
    ] = (),
) -> None:
    if extra_positional:
        _validate_positional_spawn_prompt(positional_prompt, subcommands=subcommands)
        raise ValueError(f"unexpected positional arguments: {', '.join(extra_positional)}")

    from meridian.lib.config.loader import load_config
    from meridian.lib.harness.command_ports import hold_blocking_command
    from meridian.lib.launch.continue_replay import MODEL_OVERRIDE_WARNING
    from meridian.lib.launch.resolve import resolve_agent_launch_input
    from meridian.lib.ops.spawn.create import spawn_create_sync
    from meridian.lib.ops.spawn.follow_up import spawn_continue_sync, spawn_fork_sync
    from meridian.lib.ops.spawn.models import (
        SpawnContinueInput,
        SpawnCreateInput,
        SpawnForkInput,
        normalize_goal,
    )

    # Passthrough lives on GlobalOptions, not a function parameter — see
    # _split_passthrough_args() for why cyclopts can't handle ``--`` correctly.
    passthrough = get_global_options().passthrough_args
    caller_cwd = Path.cwd().as_posix()
    resolved_continue_from = (continue_from or "").strip() or None
    if resolved_continue_from is not None and model is not None:
        current_output_sink().warning(MODEL_OVERRIDE_WARNING)
    raw_fork_from = (fork_from or "").strip() or None
    raw_fork_fresh_from = (fork_fresh_from or "").strip() or None

    if yolo and approval is not None:
        raise ValueError(
            "Cannot use --yolo with --approval (--yolo is shorthand for --approval never)."
        )
    resolved_approval = approval if approval is not None else ("never" if yolo else None)
    parsed_skills = parse_csv_list(skills, field_name="skills")
    resolved_goal = normalize_goal(goal)
    agent_launch = resolve_agent_launch_input(agent)

    fork_resolution = validate_fork_mode(
        fork_from=raw_fork_from,
        fork_fresh_from=raw_fork_fresh_from,
        continue_from=resolved_continue_from,
        context_from=context_from,
    )
    auto_bg = background is None and not dry_run and load_config(resolve_cli_project_root()).auto_bg
    shared_launch_kwargs = _shared_launch_input_kwargs(
        dry_run=dry_run,
        verbose=verbose,
        quiet=quiet,
        stream=stream,
        background=auto_bg or background is True,
        project_root=None,
        timeout=timeout,
        resident_rearm_budget=resident_rearm_budget,
        approval=resolved_approval,
        autocompact=autocompact,
        autocompact_pct=autocompact_pct,
        effort=effort,
        sandbox=sandbox,
        network=network,
        network_allow=network_allow,
        network_deny=network_deny,
        harness=harness or get_global_options().harness,
        passthrough_args=passthrough,
        task_ping_interval=task_ping_interval,
        task_ping_reset_on_activity=task_ping_reset_on_activity,
        debug=debug,
        env=env,
        ignore_direnv=ignore_direnv,
    )
    logger.debug(
        "spawn_launcher_phase",
        phase="prompt_resolution",
        launcher_pid=os.getpid(),
    )
    _validate_positional_spawn_prompt(positional_prompt, subcommands=subcommands)
    if positional_prompt is not None and prompt is not None:
        raise ValueError("cannot specify both a positional prompt and -p/--prompt")
    resolved_prompt = _resolve_spawn_prompt(
        prompt if prompt is not None else positional_prompt,
        prompt_file,
        has_files=bool(references),
    )
    logger.debug(
        "spawn_launcher_phase",
        phase="prompt_resolution_complete",
        launcher_pid=os.getpid(),
    )
    normalized_task_dir = (task_dir or "").strip() or None
    if resolved_continue_from is not None and normalized_task_dir is not None:
        raise ValueError("--continue does not accept --task-dir. Use --fork --task-dir to diverge.")

    fork_source_ref = fork_resolution.fork_ref or fork_resolution.fork_fresh_ref
    with hold_blocking_command():
        if fork_source_ref is not None:
            result = spawn_fork_sync(
                SpawnForkInput(
                    source_ref=fork_source_ref,
                    prompt=resolved_prompt,
                    model=model or "",
                    files=references,
                    template_vars=template_vars,
                    agent=agent_launch.agent,
                    agent_opt_out=agent_launch.agent_opt_out,
                    skills=parsed_skills,
                    goal=resolved_goal,
                    fork_fresh=fork_resolution.is_fresh,
                    desc=desc,
                    work=work,
                    task_dir=normalized_task_dir,
                    caller_cwd=caller_cwd,
                    **shared_launch_kwargs,
                ),
                sink=current_output_sink(),
            )
        elif resolved_continue_from is not None:
            result = spawn_continue_sync(
                SpawnContinueInput(
                    spawn_id=resolved_continue_from,
                    prompt=resolved_prompt,
                    model=model,
                    files=references,
                    template_vars=template_vars,
                    agent=agent_launch.agent,
                    agent_opt_out=agent_launch.agent_opt_out,
                    skills=parsed_skills,
                    goal=resolved_goal,
                    desc=desc,
                    work=work,
                    task_dir=normalized_task_dir,
                    caller_cwd=caller_cwd,
                    **shared_launch_kwargs,
                ),
                sink=current_output_sink(),
            )
        else:
            result = spawn_create_sync(
                SpawnCreateInput(
                    prompt=resolved_prompt,
                    model=model,
                    files=references,
                    context_from=fork_resolution.resolved_context_from,
                    template_vars=template_vars,
                    agent=agent_launch.agent,
                    agent_opt_out=agent_launch.agent_opt_out,
                    skills=parsed_skills,
                    desc=desc,
                    goal=resolved_goal,
                    work=work,
                    task_dir=normalized_task_dir,
                    caller_cwd=caller_cwd,
                    **shared_launch_kwargs,
                ),
                sink=current_output_sink(),
                on_spawn_id=_foreground_spawn_id_notifier(quiet=quiet),
            )
    output_format = get_global_options().output.format
    _emit_spawn_warnings(result)
    if output_format != "json" and metadata:
        detailed_output = _spawn_create_metadata_output(result)
        if detailed_output is not None:
            emit(detailed_output.format_text(FormatContext(verbosity=1)))
        else:
            emit(result.format_text(FormatContext(verbosity=1)))
    elif output_format != "json" and verbose:
        emit(result.format_text(FormatContext(verbosity=1)))
    else:
        emit(result)
    exit_code = _spawn_create_exit_code(result)
    if exit_code != 0:
        raise SystemExit(exit_code)


def _spawn_list(
    emit: Emitter,
    status: Annotated[
        str | None,
        Parameter(
            name="--status",
            help=("Filter by status: running, succeeded, failed, cancelled, timed_out."),
        ),
    ] = None,
    view: Annotated[
        str | None,
        Parameter(
            name="--view",
            help=(
                "Preset list view: recent (every status, running ones first; default), active, "
                "all (same as recent), running, completed, failed, cancelled, timed_out."
            ),
        ),
    ] = None,
    all_spawns: Annotated[
        bool,
        Parameter(name="--all", help="Shortcut for --view all."),
    ] = False,
    model: Annotated[
        str | None,
        Parameter(name="--model", help="Filter by model id."),
    ] = None,
    profile: Annotated[
        str | None,
        Parameter(name="--profile", help="Filter by agent profile name."),
    ] = None,
    primary: Annotated[
        bool,
        Parameter(name="--primary", help="Only show primary spawns."),
    ] = False,
    work: Annotated[
        str | None,
        Parameter(
            name="--work",
            help="Only spawns of this work item ('current' = this session's).",
        ),
    ] = None,
    limit: Annotated[
        int | None,
        Parameter(
            name="--limit",
            help="Maximum number of spawns to return (20; `--global` has no limit unless set).",
        ),
    ] = None,
    failed: Annotated[
        bool,
        Parameter(name="--failed", help="Shortcut for status=failed."),
    ] = False,
    all_projects: Annotated[
        bool,
        Parameter(
            name="--global",
            help=(
                "List running spawns in every project on this machine, with each row's "
                "project. Takes no --all, --status, --view or --work."
            ),
        ),
    ] = False,
) -> None:
    if limit is not None and limit < 1:
        raise ValueError("--limit must be at least 1")
    normalized_status: SpawnStatus | None = None
    normalized_statuses: tuple[SpawnStatus, ...] | None = None
    normalized_view = (view or "").strip().lower() or None
    if all_spawns:
        normalized_view = "all"
    # ``None`` lets ``--global`` pick its own default, the running ones; ``()`` asks for history.
    view_map: dict[str, tuple[SpawnStatus, ...]] = {
        "recent": (),
        "active": _ACTIVE_VIEW_STATUSES,
        "all": (),
        "running": (SpawnStatus.RUNNING,),
        "completed": (SpawnStatus.SUCCEEDED,),
        "failed": (SpawnStatus.FAILED,),
        "cancelled": (SpawnStatus.CANCELLED,),
        "timed_out": (SpawnStatus.TIMED_OUT,),
    }
    if normalized_view is not None and normalized_view not in view_map:
        supported = ", ".join(view_map)
        raise ValueError(f"Unsupported spawn view '{view}'. Supported views: {supported}")

    if status is not None and status.strip():
        candidate = status.strip()
        if candidate not in _LISTABLE_SPAWN_STATUS_VALUES:
            raise ValueError(f"Unsupported spawn status '{status}'")
        normalized_status = SpawnStatus(candidate)
    elif failed:
        normalized_statuses = (SpawnStatus.FAILED,)
    elif normalized_view is not None:
        normalized_statuses = view_map[normalized_view]

    from meridian.lib.ops.spawn.models import SpawnListInput
    from meridian.lib.ops.spawn.read import spawn_list_sync

    result = spawn_list_sync(
        SpawnListInput(
            status=normalized_status,
            statuses=normalized_statuses,
            model=model,
            profile=profile,
            primary=primary,
            work=work,
            # No limit for `--global`: its list is bounded by what is running, and a silent
            # cut would hide sessions from a caller that lists them all.
            limit=limit if limit is not None or all_projects else 20,
            failed=False,
            all_projects=all_projects,
        ),
        sink=current_output_sink(),
        prepared=_prepare_spawn_runtime_read(),
    )
    emit(result)


def _spawn_children(
    emit: Emitter,
    spawn_id: Annotated[
        str | None,
        Target,
        Parameter(
            name="spawn_id",
            help=f"Parent: {INSPECT_REF_FORMS} (defaults to MERIDIAN_SPAWN_ID).",
        ),
    ] = None,
) -> None:
    from meridian.lib.ops.spawn.models import SpawnChildrenInput
    from meridian.lib.ops.spawn.read import spawn_children_sync

    if spawn_id is None:
        require_own_session("`spawn children`")
    emit(
        spawn_children_sync(
            SpawnChildrenInput(spawn_id=spawn_id),
            ctx=RuntimeContext.from_environment(),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    )


def _spawn_tree(
    emit: Emitter,
    ref: Annotated[
        str | None,
        Target,
        Parameter(
            name="ref",
            help=(
                f"Root of the tree: {INSPECT_REF_FORMS}. Defaults to the caller's primary, "
                "or with --work to every primary the work item's spawns ran under."
            ),
        ),
    ] = None,
    work: Annotated[
        str | None,
        Parameter(
            name="--work",
            help="Only spawns of this work item ('current' = this session's).",
        ),
    ] = None,
    depth: Annotated[
        str,
        Parameter(
            name="--depth",
            help=(
                "Levels of spawns shown under the root (default 1: its direct children; "
                "deeper ones are counted as (+N nested)). `all` shows every level."
            ),
        ),
    ] = "1",
    all_skills: Annotated[
        bool,
        Parameter(
            name="--all-skills",
            help="Show every skill each spawn loaded, not only the ones its spawner named.",
        ),
    ] = False,
) -> None:
    normalized_depth = depth.strip().lower()
    if normalized_depth == "all":
        levels = None
    elif normalized_depth.isdigit() and int(normalized_depth) >= 1:
        levels = int(normalized_depth)
    else:
        raise ValueError("--depth takes a number of levels (1 or more) or `all`.")
    if ref is None and work is None:
        require_own_session("`spawn tree`")
    from meridian.lib.ops.spawn.tree import SpawnTreeInput, spawn_tree_sync

    emit(
        spawn_tree_sync(
            SpawnTreeInput(ref=ref, work=work, depth=levels, all_skills=all_skills),
            ctx=RuntimeContext.from_environment(),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    )


def _spawn_trace(
    emit: Emitter,
    spawn_ids: Annotated[
        tuple[str, ...],
        Target,
        Parameter(
            name="spawn_ids",
            help=(
                f"Trace exactly these spawns and what they spawned: {INSPECT_REF_FORMS}. "
                "Replaces the work item's spawns; not with --work."
            ),
        ),
    ] = (),
    work: Annotated[
        str | None,
        Parameter(
            name="--work",
            help="Work item to trace (default: this session's current one).",
        ),
    ] = None,
    checkout: Annotated[
        str | None,
        Parameter(
            name="--checkout",
            help=(
                "Keep only spawns that worked inside this path, for a work item that produced "
                "several pull requests."
            ),
        ),
    ] = None,
) -> None:
    from meridian.lib.ops.spawn.trace import SpawnTraceInput, spawn_trace_sync

    emit(
        spawn_trace_sync(
            SpawnTraceInput(spawn_ids=spawn_ids, work=work, checkout=checkout),
            ctx=RuntimeContext.from_environment(),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    )


def _spawn_show(
    emit: Emitter,
    spawn_ids: Annotated[
        tuple[str, ...],
        Target,
        Parameter(name="spawn_id", help=f"One or more refs to show: {INSPECT_REF_FORMS}."),
    ],
    verbose: Annotated[
        bool,
        Parameter(name="--verbose", help="Include internal spawn diagnostics.", show=True),
    ] = False,
    full: Annotated[
        bool | None,
        Parameter(
            name="--full",
            help="Include the full report body (default: summary in JSON, full in text).",
        ),
    ] = None,
    observe: Annotated[
        bool,
        Parameter(
            name="--observe",
            help="Consume terminal results shown with a report. Use --no-observe for a pure read.",
        ),
    ] = True,
) -> None:
    from meridian.lib.ops.spawn.models import SpawnShowInput
    from meridian.lib.ops.spawn.read import spawn_show_sync

    output_format = get_global_options().output.format
    include_report_body = full if full is not None else output_format != "json"
    _spawn_show_like(
        emit,
        spawn_ids=spawn_ids,
        verbose=verbose,
        build_input=lambda spawn_id: SpawnShowInput(
            spawn_id=spawn_id,
            include_report_body=include_report_body,
            observe=observe,
        ),
        handler=spawn_show_sync,
        observe=observe,
    )


def _spawn_status(
    emit: Emitter,
    spawn_ids: Annotated[
        tuple[str, ...],
        Target,
        Parameter(name="spawn_id", help=f"One or more refs to show: {INSPECT_REF_FORMS}."),
    ],
    verbose: Annotated[
        bool,
        Parameter(name="--verbose", help="Include internal spawn diagnostics.", show=True),
    ] = False,
    full: Annotated[
        bool,
        Parameter(
            name="--full",
            help="Include the full report body (default: disabled).",
        ),
    ] = False,
    observe: Annotated[
        bool,
        Parameter(
            name="--observe",
            help=(
                "Consume terminal results when --full shows a report. "
                "Use --no-observe for a pure read."
            ),
        ),
    ] = True,
) -> None:
    from meridian.lib.ops.spawn.models import SpawnStatusInput
    from meridian.lib.ops.spawn.read import spawn_status_sync

    _spawn_show_like(
        emit,
        spawn_ids=spawn_ids,
        verbose=verbose,
        build_input=lambda spawn_id: SpawnStatusInput(
            spawn_id=spawn_id,
            include_report_body=full,
            observe=observe,
        ),
        handler=spawn_status_sync,
        observe=observe,
    )


def _spawn_show_like(
    emit: Emitter,
    *,
    spawn_ids: tuple[str, ...],
    verbose: bool,
    build_input: Callable[[str], "SpawnShowInput | SpawnStatusInput"],
    handler: Callable[..., Any],
    observe: bool,
) -> None:
    sink = current_output_sink()
    prepared = _prepare_spawn_runtime_read()
    observer = resolve_cli_observer_context(observe=observe)
    results = tuple(
        handler(
            build_input(spawn_id),
            ctx=observer,
            sink=sink,
            prepared=prepared,
        )
        for spawn_id in spawn_ids
    )

    output_format = get_global_options().output.format
    if len(results) == 1:
        if output_format != "json" and verbose:
            emit(results[0].format_text(FormatContext(verbosity=1)))
        else:
            emit(results[0])
    elif output_format == "json":
        emit([result.to_cli_wire() for result in results])
    else:
        fmt_ctx = FormatContext(verbosity=1) if verbose else None
        emit("\n\n".join(result.format_text(fmt_ctx) for result in results))


def _spawn_stats(
    emit: Emitter,
    spawn_id: Annotated[
        str | None,
        Target,
        Parameter(
            name="spawn_id",
            help=(
                f"Spawn to count from, with its descendants: {INSPECT_REF_FORMS}. "
                "Omit for every spawn in the project."
            ),
        ),
    ] = None,
    session: Annotated[
        str | None,
        Target,
        Parameter(
            name="--session",
            help=f"Only count spawns run in this chat: {CHAT_REF_FORMS}.",
        ),
    ] = None,
    flat: Annotated[
        bool,
        Parameter(name="--flat", help="Only show the specified spawn, exclude descendants."),
    ] = False,
) -> None:
    from meridian.lib.ops.spawn.models import SpawnStatsInput
    from meridian.lib.ops.spawn.read import spawn_stats_sync

    emit(
        spawn_stats_sync(
            SpawnStatsInput(
                spawn_id=spawn_id,
                session=session,
                flat=flat,
            ),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    )


def _spawn_cancel(
    emit: Emitter,
    spawn_id: Annotated[
        str,
        Target,
        Parameter(
            help=(
                f"Spawn to cancel: {RUNNING_REF_FORMS}; {SELECTORS_NOTE}. "
                "A session may cancel only itself or its descendants."
            )
        ),
    ],
    force: Annotated[
        bool,
        Parameter(
            name="--force",
            help="Cancel even when the target is a live managed primary session.",
        ),
    ] = False,
    observe: Annotated[
        bool,
        Parameter(
            name="--observe",
            help=(
                "Consume a cancellation reported as cancelled. "
                "Use --no-observe when cancelling on another caller's behalf."
            ),
        ),
    ] = True,
) -> None:
    from meridian.lib.ops.spawn.control import spawn_cancel_sync
    from meridian.lib.ops.spawn.models import SpawnCancelInput

    displaced_caller = get_global_options().caller
    result = spawn_cancel_sync(
        SpawnCancelInput(
            spawn_id=spawn_id,
            force=force,
            observe=observe and displaced_caller is None,
        ),
        ctx=displaced_caller or RuntimeContext.from_environment(),
        sink=current_output_sink(),
        prepared=_prepare_spawn_runtime_write(),
    )
    _emit_spawn_warnings(result)
    emit(result)
    if result.status == "failed":
        raise SystemExit(1)


def _spawn_wait(
    emit: Emitter,
    spawn_ids: Annotated[
        tuple[str, ...],
        Target,
        Parameter(
            name="spawn_id",
            help=(
                f"Refs to wait for ({INSPECT_REF_FORMS}). Omit to discover running "
                "descendants and unconsumed finished background children, then list children that "
                "appeared while waiting."
            ),
        ),
    ] = (),
    timeout: Annotated[
        float | None,
        Parameter(
            name="--timeout",
            help="Hard timeout in minutes. Overrides the wait yield; MCP waits can return early.",
        ),
    ] = None,
    yield_after_secs: Annotated[
        float | None,
        Parameter(
            name="--yield-after-secs",
            help=(
                "Seconds before `wait` yields cleanly so you keep the turn. Overrides the "
                "harness-aware default. Exits cleanly when reached."
            ),
        ),
    ] = None,
    fail_fast: Annotated[
        bool,
        Parameter(
            name="--fail-fast",
            help="Return as soon as any spawn fails, listing spawns still pending.",
        ),
    ] = False,
    verbose: Annotated[
        bool,
        Parameter(name="--verbose", help="Enable verbose wait status output.", show=True),
    ] = False,
    metadata: Annotated[
        bool,
        Parameter(
            name="--metadata",
            help=(
                "Include detailed spawn metadata in text output "
                "(report-first view remains primary)."
            ),
        ),
    ] = False,
    quiet: Annotated[
        bool,
        Parameter(name="--quiet", help="Suppress wait progress output.", show=True),
    ] = False,
    full: Annotated[
        bool | None,
        Parameter(
            name="--full",
            help="Include the full report body (default: summary in JSON, full in text).",
        ),
    ] = None,
    observe: Annotated[
        bool,
        Parameter(
            name="--observe",
            help=(
                "Consume completion notifications for waited spawns. "
                "Use --no-observe to fetch results without consuming them."
            ),
        ),
    ] = True,
    tool_wait_budget_secs: Annotated[float | None, Parameter(show=False)] = None,
) -> None:
    from meridian.lib.harness.command_ports import hold_blocking_command
    from meridian.lib.ops.spawn.models import SpawnWaitInput
    from meridian.lib.ops.spawn.wait import spawn_wait_sync

    output_format = get_global_options().output.format
    include_report_body = full if full is not None else output_format != "json"
    with hold_blocking_command():
        result = spawn_wait_sync(
            SpawnWaitInput(
                spawn_ids=spawn_ids,
                timeout=timeout,
                yield_after_secs=yield_after_secs,
                timeout_explicit=timeout is not None,
                tool_wait_budget_secs=tool_wait_budget_secs,
                fail_fast=fail_fast,
                verbose=verbose,
                quiet=quiet,
                include_report_body=include_report_body,
                observe=observe,
            ),
            # No-arg discovery needs the caller anchor even for --no-observe; the
            # payload flag independently controls leases and consumption.
            ctx=resolve_cli_observer_context(observe=True),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    if output_format != "json" and (metadata or verbose):
        emit(result.format_text(FormatContext(verbosity=1)))
    else:
        emit(result)
    if result.checkpoint:
        return
    if result.any_failed:
        raise SystemExit(1)


def _spawn_collect(
    emit: Emitter,
    exclude: Annotated[
        str,
        Parameter(name="--exclude", show=False),
    ] = "",
) -> None:
    from meridian.lib.ops.spawn.owed import SpawnCollectInput, collect_owed_sync

    result = collect_owed_sync(
        SpawnCollectInput(
            exclude=parse_csv_list(exclude, field_name="exclude"),
        ),
        prepared=_prepare_spawn_runtime_read(),
    )
    emit(result.to_wire())


def _spawn_ack(
    emit: Emitter,
    spawn_ids: Annotated[
        tuple[str, ...],
        Parameter(name="spawn_id", show=False),
    ],
) -> None:
    from meridian.lib.ops.spawn.owed import SpawnAckInput, ack_owed_sync

    if get_global_options().project_named and caller_spawn_id() is None:
        raise ValueError("Spawn acknowledgement must run in the caller's project")
    result = ack_owed_sync(
        SpawnAckInput(spawn_ids=spawn_ids),
        ctx=resolve_cli_observer_context(observe=True),
        prepared=_prepare_spawn_runtime_read(),
    )
    emit(result.to_wire())


def _spawn_create_metadata_output(result: "SpawnActionOutput") -> Any | None:
    if result.spawn_id is None or result.background or result.status == "dry-run":
        return None
    from meridian.lib.ops.spawn.models import SpawnShowInput
    from meridian.lib.ops.spawn.read import spawn_show_sync

    try:
        return spawn_show_sync(
            SpawnShowInput(
                spawn_id=result.spawn_id,
                include_report_body=True,
            ),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    except (KeyError, RuntimeError, ValueError, FileNotFoundError, OSError):
        return None


def _spawn_subagents(
    emit: Emitter,
    name: Annotated[
        str | None,
        Target,
        Parameter(
            name="name",
            help=(
                "Show what this agent runs on, the other models it can run on and when to "
                "change, and how to brief the model."
            ),
        ),
    ] = None,
    *,
    all_agents: Annotated[
        bool,
        Parameter(
            name="--all",
            help=(
                "List every installed agent, including model-invocable: false ones and "
                "agents outside your subagents list."
            ),
        ),
    ] = False,
) -> None:
    from meridian.lib.ops.spawn.models import SpawnSubagentsInput
    from meridian.lib.ops.spawn.read import spawn_subagents_sync

    emit(
        spawn_subagents_sync(
            SpawnSubagentsInput(all=all_agents, name=name),
            ctx=resolve_cli_observer_context(observe=True),
            sink=current_output_sink(),
            prepared=_prepare_spawn_runtime_read(),
        )
    )


def _spawn_cancel_all(
    emit: Emitter,
    work: Annotated[
        str | None,
        Parameter(name="--work", help="Only cancel running spawns for this work item."),
    ] = None,
    include_primaries: Annotated[
        bool,
        Parameter(name="--include-primaries", help="Also cancel primary sessions."),
    ] = False,
    include_others: Annotated[
        bool,
        Parameter(
            name="--include-others",
            help="Terminal only: cancel across sessions.",
        ),
    ] = False,
) -> None:
    """Cancel running descendants without cancelling the calling spawn."""
    from meridian.lib.ops.spawn.control import spawn_cancel_all_sync
    from meridian.lib.ops.spawn.models import SpawnCancelAllInput

    displaced_caller = get_global_options().caller
    result = spawn_cancel_all_sync(
        SpawnCancelAllInput(
            work=work,
            include_primaries=include_primaries,
            include_others=include_others,
            observe=displaced_caller is None,
        ),
        ctx=displaced_caller or RuntimeContext.from_environment(),
        sink=current_output_sink(),
        prepared=_prepare_spawn_runtime_write(),
    )
    _emit_spawn_warnings(*result.results)
    emit(result)
    if result.failed_count:
        raise SystemExit(1)


def _spawn_done(
    emit: Emitter,
    spawn_id: Annotated[
        str | None,
        Target,
        Parameter(
            help=(
                f"Spawn to close when its turn ends: {RUNNING_REF_FORMS}; "
                f"{SELECTORS_NOTE} (defaults to MERIDIAN_SPAWN_ID)."
            )
        ),
    ] = None,
) -> None:
    from meridian.lib.ops.spawn.control import spawn_done_sync
    from meridian.lib.ops.spawn.models import SpawnSignalInput

    result = spawn_done_sync(
        SpawnSignalInput(spawn_id=spawn_id),
        ctx=RuntimeContext.from_environment(),
        sink=current_output_sink(),
        prepared=_prepare_spawn_runtime_write(),
    )
    _emit_spawn_warnings(result)
    emit(result)
    if result.status == "failed":
        raise SystemExit(1)


def _spawn_rearm(
    emit: Emitter,
    spawn_id: Annotated[
        str | None,
        Target,
        Parameter(
            help=(
                f"Spawn to keep open: {RUNNING_REF_FORMS}; "
                f"{SELECTORS_NOTE} (defaults to MERIDIAN_SPAWN_ID)."
            )
        ),
    ] = None,
    reason: Annotated[
        str | None,
        Parameter(
            name="--reason",
            help=(
                "Why this spawn stays; required, here or with --reason-file. Stored with "
                "the rearm and shown in `spawn show`."
            ),
        ),
    ] = None,
    reason_file: Annotated[
        str | None,
        Carried.REASON,
        Stdin,
        Parameter(
            name="--reason-file",
            help="Read the reason here, also with --machine; `-` reads stdin.",
            allow_leading_hyphen=True,
        ),
    ] = None,
    long: Annotated[
        bool,
        Parameter(
            name="--long",
            help=(
                "Next check at the idle limit, not 270 s after going idle: for a wait "
                "Meridian can't see, such as remote CI."
            ),
        ),
    ] = False,
) -> None:
    from meridian.lib.ops.spawn.control import spawn_rearm_sync
    from meridian.lib.ops.spawn.models import SpawnRearmInput

    result = spawn_rearm_sync(
        SpawnRearmInput(
            spawn_id=spawn_id, reason=_resolve_rearm_reason(reason, reason_file), long=long
        ),
        ctx=RuntimeContext.from_environment(),
        sink=current_output_sink(),
        prepared=_prepare_spawn_runtime_write(),
    )
    _emit_spawn_warnings(result)
    emit(result)
    if result.status == "failed":
        raise SystemExit(1)


def _spawn_context(
    emit: Emitter,
    ref: Annotated[str, Target, Parameter(help=f"The source: {INSPECT_REF_FORMS}.")],
) -> None:
    """Internal to machine calls: what `--from REF` carries, resolved on this machine, for
    another machine's `--from`: the source's report, session pointer and work item, never its
    transcript. Its output is that call's protocol, not an interface."""

    from meridian.lib.ops.spawn.context_ref import context_for_machine

    emit(context_for_machine(resolve_cli_project_root(), ref).model_dump(mode="json"))


def _spawn_last_held(
    emit: Emitter,
    address: Annotated[str, Parameter(help="The address as typed: `<project>/<role>`.")],
) -> None:
    """Internal to machine calls: the last ended primary to hold each role here that another
    machine's `message` search fits. Its output is that call's protocol, not an interface."""

    from meridian.lib.message.address import search_address
    from meridian.lib.message.search import last_held_here

    search = search_address(address)
    if search is None:
        raise ValueError(f"`{address}` is not `<project>/<role>`")
    emit(last_held_here(search))


def _spawn_log_removed(
    spawn_id: Annotated[
        str,
        Parameter(help="Spawn id."),
    ],
) -> None:
    raise ValueError(
        "`meridian spawn log` was removed. Use "
        f"`{command_for_reader(f'meridian session log {spawn_id}')}` for spawn progress or "
        "transcript output."
    )


def _append_spawn_help_epilogue(app: App) -> None:
    existing = app.help_epilogue or ""
    if existing and not existing.endswith("\n"):
        existing += "\n"
    app.help_epilogue = existing + "\n" + _SPAWN_USAGE_EPILOGUE


def register_spawn_commands(app: App) -> None:
    """Register spawn CLI commands using registry metadata as source of truth."""

    _append_spawn_help_epilogue(app)

    handlers: dict[str, Callable[[], Callable[..., None]]] = {
        "meridian.spawn.subagents": lambda: partial(_spawn_subagents, emit),
        "meridian.spawn.children": lambda: partial(_spawn_children, emit),
        "meridian.spawn.tree": lambda: partial(_spawn_tree, emit),
        "meridian.spawn.trace": lambda: partial(_spawn_trace, emit),
        "meridian.spawn.list": lambda: partial(_spawn_list, emit),
        "meridian.spawn.stats": lambda: partial(_spawn_stats, emit),
        "meridian.spawn.show": lambda: partial(_spawn_show, emit),
        "meridian.spawn.status": lambda: partial(_spawn_status, emit),
        "meridian.spawn.cancel": lambda: partial(_spawn_cancel, emit),
        "meridian.spawn.cancelAll": lambda: partial(_spawn_cancel_all, emit),
        "meridian.spawn.wait": lambda: partial(_spawn_wait, emit),
    }
    registered = register_extension_cli_group(
        app,
        registry=get_command_registry(),
        group="spawn",
        handlers=handlers,
        command_help_epilogues={
            "meridian.spawn.show": (
                "Inside a Meridian spawn, showing a terminal report body consumes its "
                "pending completion notice, including when output is piped or redirected. "
                "Use --no-observe for a pure read.\n"
            ),
            "meridian.spawn.wait": _SPAWN_WAIT_HELP_EPILOGUE,
        },
    )
    app.command(
        partial(_spawn_done, emit),
        name="done",
        help="Close a resident spawn when its turn ends, over anything still running.",
    )
    registered.add("spawn.done")
    app.command(
        partial(_spawn_rearm, emit),
        name="rearm",
        help="Keep a resident spawn open past its next check.",
    )
    registered.add("spawn.rearm")
    app.command(
        partial(_spawn_collect, emit),
        name="collect",
        help="Collect unconsumed background spawn results.",
        show=False,
    )
    registered.add("spawn.collect")
    app.command(
        partial(_spawn_ack, emit),
        name="ack",
        help="Acknowledge delivered background spawn results.",
        show=False,
    )
    registered.add("spawn.ack")
    app.command(
        partial(_spawn_context, emit),
        name="context",
        help="Internal to machine calls: what `--from REF` carries, for another machine's "
        "`--from`. Not for people or scripts; its output may change in any release.",
        show=False,
    )
    registered.add("spawn.context")
    app.command(
        partial(_spawn_last_held, emit),
        name="last-held",
        help="Internal to machine calls: who last held a role here, for another machine's "
        "`message`. Not for people or scripts; its output may change in any release.",
        show=False,
    )
    registered.add("spawn.last-held")
    app.command(
        _spawn_log_removed,
        name="log",
        help="Removed. Use `meridian session log ID`.",
        show=False,
    )
    registered.add("spawn.log")
    subcommands = frozenset(command.removeprefix("spawn.") for command in registered)
    app.default(partial(_spawn_create, subcommands, emit))
