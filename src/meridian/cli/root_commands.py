"""Root launch and directly registered CLI handlers."""

import subprocess
import sys
from collections.abc import Sequence
from typing import TYPE_CHECKING, Annotated, Literal

from cyclopts import Parameter

from meridian.cli.app_tree import (
    app,
)
from meridian.cli.init_link import LinkValues, split_init_link_and_path
from meridian.cli.invocation import (
    GlobalOptions,
    emit,
    get_global_options,
    invocation_scope,
)
from meridian.cli.mode import resolve_render_mode
from meridian.cli.output import (
    OutputConfig,
    normalize_output_format,
)
from meridian.cli.params import Carried, Stdin, Target
from meridian.cli.utils import parse_csv_list
from meridian.lib.core.types import harness_names_text
from meridian.lib.machines.caller import carried_reference_files, read_parameter_text

if TYPE_CHECKING:
    from meridian.cli.mars_passthrough import MarsPassthroughRequest, MarsPassthroughResult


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


def _resolve_primary_prompt(prompt: str | None, prompt_file: str | None) -> str | None:
    if prompt is not None and prompt_file is not None:
        raise ValueError("cannot specify both -p and --prompt-file")
    if prompt is not None:
        return prompt
    if prompt_file is not None:
        if prompt_file == "-":
            return _read_primary_prompt_from_stdin(explicit_prompt_file_stdin=True)
        return read_parameter_text(Carried.PROMPT, prompt_file, label="prompt")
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
                "M mars ...`): after `mars` it is mars's own argument. Prompt/reason files "
                "are read here; -f prefers its file there, then an absolute-path copy "
                "from here. Other paths (including -C and --config) name places there."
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
                "Fork from a chat ID, spawn ID, or native session ID, pinning its harness, "
                "checkout, agent, model and skills. With -a, -m or --skills, acts as --fork-fresh."
            ),
        ),
    ] = None,
    fork_fresh_ref: Annotated[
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
    from_refs: Annotated[
        tuple[str, ...],
        Parameter(
            name="--from",
            help=(
                "Start a fresh primary session with context from a prior spawn or "
                "session ref (repeatable). When the first source is in the same project "
                "(local or <machine>/<id>), inherits its explicit "
                "agent/model/harness/effort/approval/sandbox (not --skills), and for a local "
                "source its task dir (unless --task-dir or --work is passed); typed flags "
                "win and a different -a puts its profile above inherited choices. Does not "
                "fork lineage."
            ),
            negative_iterable=(),
        ),
    ] = (),
    references: Annotated[
        tuple[str, ...],
        Carried.REFERENCES,
        Parameter(
            name=["--file", "-f"],
            help="Reference files to include in primary prompt context (repeatable).",
            negative_iterable=(),
        ),
    ] = (),
    prompt_file: Annotated[
        str | None,
        Carried.PROMPT,
        Stdin,
        Parameter(
            name="--prompt-file",
            help="Read primary prompt text here, also with --machine. Use '-' to read stdin.",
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
            help=f"Force harness id ({harness_names_text()}).",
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
                from_refs=from_refs,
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
                reference_copies={
                    path: entry
                    for path, entry in carried_reference_files().items()
                    if path in references
                },
                prompt=resolved_prompt,
                skills=tuple(parsed_skills) if skills else None,
                goal=goal,
                launch_anyway=launch_anyway,
            )

        started_with_terminal = sys.stdout.isatty()
        output = launch_or_offer_relocate(
            launch,
            interactive=(
                not dry_run and not options.no_input and sys.stdin.isatty() and sys.stderr.isatty()
            ),
        )
        primary_launch.finish_primary_launch(output, started_with_terminal=started_with_terminal)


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


def run_mars_passthrough(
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

    run_mars_passthrough(args, output_format=get_global_options().output.format)


@app.command(name="init")
def init_alias(
    path: Annotated[
        str | None,
        Parameter(name="path", help="Optional project path to initialize."),
    ] = None,
    link: Annotated[
        LinkValues | None,
        Parameter(
            name="--link",
            converter=LinkValues.from_tokens,
            n_tokens=-1,
            accepts_keys=False,
            consume_multiple=1,
            negative_iterable=(),
            help=(
                "Harnesses to link, separated by commas: claude,codex,opencode,pi. Also takes "
                "agy, grok, agents, and a custom directory with its dot: .mytool. An unknown "
                "name changes nothing. Spaces and repeating the flag work too."
            ),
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
    from meridian.lib.ops.init_ops import run_init_flow

    path, link_targets = split_init_link_and_path(path, link)
    project_root = mars_passthrough.resolve_init_project_root(path)

    if add or link_targets:
        result = run_init_flow(
            project_root=project_root,
            add_sources=add or [],
            link_targets=link_targets,
            output_format=get_global_options().output.format,
        )
        emit(result)
        return

    emit(config_init_sync(ConfigInitInput(project_root=project_root.as_posix())))
