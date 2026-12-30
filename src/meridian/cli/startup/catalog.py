"""Startup-cheap command descriptors and the current CLI command catalog."""

from __future__ import annotations

from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, replace
from typing import Final, Literal

from meridian.cli.startup.policy import (
    BootstrapPlan,
    RootSource,
    StartupClass,
    StartupErrorShape,
    StateRequirement,
    TelemetryMode,
)


def _always(_arguments: Mapping[str, object]) -> bool:
    return True


def _never(_arguments: Mapping[str, object]) -> bool:
    return False


type AgentRoute = Literal["shell", "tool", "shell-only", "none"]
type AgentTier = Literal["every", "primary-or-spawner", "spawner"]


@dataclass(frozen=True)
class CommandDescriptor:
    """Import-cheap metadata needed to classify a CLI command before dispatch."""

    command_path: tuple[str, ...]
    summary: str
    startup_class: StartupClass
    bootstrap_plan: BootstrapPlan
    telemetry_mode: TelemetryMode
    default_output_mode: str
    root_source: RootSource = RootSource.CWD
    startup_error: StartupErrorShape = StartupErrorShape.LEGACY
    # A read changes nothing in any form. Consuming an observation still counts
    # as an effect for lost machine answers, even if it is safe in the tool.
    effect: Literal["none", "acts"] = "acts"
    agent_route: AgentRoute | None = None
    agent_tier: AgentTier = "every"
    # The form the tool runs: none of the excluded options given, every required one set.
    tool_excluded_options: tuple[str, ...] = ()
    tool_required_options: tuple[str, ...] = ()
    joins_work: bool = False
    authorizes_caller: bool = False
    """Session callers must prove ownership using local state; do not forward them."""
    # For an ``acts`` command, the sentence on what to do about a lost answer, when it is not
    # "Check there before running it again."
    repeat: str | None = None
    converses: bool = False
    """The command exchanges bytes over stdin after the request (stdio MCP)."""
    # True, over the parsed arguments, when this form works in a project: the one ``-C`` names,
    # else the current directory's. Set by hand, as ``effect`` is: a ``*_rootless`` class says
    # what startup prepares, not what the command reads (``config show``, ``models list``). Sent
    # from another machine with no ``-C``, the current directory is that machine's home, so
    # such a form runs in the project its ``Target`` IDs' claims name, or is refused.
    needs_project: Callable[[Mapping[str, object]], bool] = _always

    @property
    def route(self) -> AgentRoute | None:
        if self.agent_route == "none":
            return None
        return self.agent_route or ("shell" if self.effect == "none" else None)

    @property
    def tool_allowed(self) -> bool:
        return self.route in {"shell", "tool"}

    def tool_admits(self, arguments: Mapping[str, object]) -> bool:
        return (
            self.tool_allowed
            and not any(name in arguments for name in self.tool_excluded_options)
            and all(arguments.get(name) for name in self.tool_required_options)
        )

    def grant_for(self, *, primary: bool, spawner: bool) -> bool:
        return self.route is not None and (
            self.agent_tier == "every"
            or spawner
            or (primary and self.agent_tier == "primary-or-spawner")
        )

    def needs_spawn_capability(self, *, primary: bool) -> bool:
        return self.grant_for(primary=primary, spawner=True) and not self.grant_for(
            primary=primary, spawner=False
        )


class CommandCatalog:
    """In-memory catalog with longest-prefix command classification."""

    def __init__(self, descriptors: Sequence[CommandDescriptor]) -> None:
        self._descriptors = tuple(descriptors)
        self._by_path = {descriptor.command_path: descriptor for descriptor in descriptors}

    def classify(self, argv: Sequence[str]) -> CommandDescriptor | None:
        """Return the longest descriptor whose command path prefixes ``argv``."""

        tokens = tuple(argv)
        if not tokens:
            return self._by_path.get(())

        for length in range(len(tokens), 0, -1):
            descriptor = self._by_path.get(tokens[:length])
            if descriptor is not None:
                return descriptor
        return None

    def get(self, command_path: tuple[str, ...]) -> CommandDescriptor | None:
        """Return descriptor for an exact command path."""

        return self._by_path.get(command_path)

    def all_descriptors(self) -> Sequence[CommandDescriptor]:
        """Return all descriptors in declaration order."""

        return self._descriptors

    def top_level_names(self) -> set[str]:
        """Return unique first command tokens in this catalog."""

        return {
            descriptor.command_path[0]
            for descriptor in self._descriptors
            if descriptor.command_path
        }


def _descriptor(
    path: tuple[str, ...],
    startup_class: StartupClass,
    state_requirement: StateRequirement,
    telemetry_mode: TelemetryMode,
    default_output_mode: str,
    summary: str,
    *,
    root_source: RootSource = RootSource.CWD,
    startup_error: StartupErrorShape = StartupErrorShape.LEGACY,
    effect: Literal["none", "acts"] = "acts",
    agent_route: AgentRoute | None = None,
    agent_tier: AgentTier = "every",
    needs_project: Callable[[Mapping[str, object]], bool] = _always,
) -> CommandDescriptor:
    bootstrap_plan = BootstrapPlan(
        StateRequirement.NONE if root_source == RootSource.ARGV else state_requirement
    )
    return CommandDescriptor(
        command_path=path,
        summary=summary,
        startup_class=startup_class,
        bootstrap_plan=bootstrap_plan,
        telemetry_mode=telemetry_mode,
        default_output_mode=default_output_mode,
        root_source=root_source,
        startup_error=startup_error,
        effect=effect,
        agent_route=agent_route,
        agent_tier=agent_tier,
        needs_project=needs_project,
    )


def _read_project(
    path: tuple[str, ...], summary: str, *, effect: Literal["none", "acts"] = "acts"
) -> CommandDescriptor:
    return _descriptor(
        path,
        StartupClass.READ_PROJECT,
        StateRequirement.PROJECT_READ,
        TelemetryMode.NONE,
        "text",
        summary,
        effect=effect,
    )


def _read_rootless(
    path: tuple[str, ...],
    summary: str,
    *,
    startup_class: StartupClass = StartupClass.READ_ROOTLESS,
    default_output_mode: str = "text",
    startup_error: StartupErrorShape = StartupErrorShape.LEGACY,
    effect: Literal["none", "acts"] = "acts",
    agent_route: AgentRoute | None = None,
    agent_tier: AgentTier = "every",
    needs_project: Callable[[Mapping[str, object]], bool] = _always,
) -> CommandDescriptor:
    """Path- or user-level read commands that do not require a Meridian project."""

    return _descriptor(
        path,
        startup_class,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        default_output_mode,
        summary,
        startup_error=startup_error,
        effect=effect,
        agent_route=agent_route,
        agent_tier=agent_tier,
        needs_project=needs_project,
    )


def _write_rootless(
    path: tuple[str, ...],
    summary: str,
    *,
    default_output_mode: str = "text",
    startup_error: StartupErrorShape = StartupErrorShape.LEGACY,
    effect: Literal["none", "acts"] = "acts",
    agent_route: AgentRoute | None = None,
    agent_tier: AgentTier = "every",
    needs_project: Callable[[Mapping[str, object]], bool] = _always,
) -> CommandDescriptor:
    """Path- or user-level write commands that do not require a Meridian project."""

    return _descriptor(
        path,
        StartupClass.WRITE_ROOTLESS,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        default_output_mode,
        summary,
        startup_error=startup_error,
        effect=effect,
        agent_route=agent_route,
        agent_tier=agent_tier,
        needs_project=needs_project,
    )


def _write_project(
    path: tuple[str, ...],
    summary: str,
    *,
    root_source: RootSource = RootSource.CWD,
) -> CommandDescriptor:
    return _descriptor(
        path,
        StartupClass.WRITE_PROJECT,
        StateRequirement.PROJECT_WRITE,
        TelemetryMode.SEGMENT_OPTIONAL,
        "text",
        summary,
        root_source=root_source,
    )


def _author_project(path: tuple[str, ...], summary: str) -> CommandDescriptor:
    """Project authoring that must inspect a marker before it may write."""

    return _descriptor(
        path,
        StartupClass.WRITE_PROJECT,
        StateRequirement.PROJECT_READ,
        TelemetryMode.SEGMENT_OPTIONAL,
        "text",
        summary,
    )


def _read_runtime(
    path: tuple[str, ...],
    summary: str,
    *,
    default_output_mode: str = "text",
    startup_error: StartupErrorShape = StartupErrorShape.LEGACY,
    effect: Literal["none", "acts"] = "acts",
    agent_route: AgentRoute | None = None,
    agent_tier: AgentTier = "every",
    needs_project: Callable[[Mapping[str, object]], bool] = _always,
) -> CommandDescriptor:
    return _descriptor(
        path,
        StartupClass.READ_RUNTIME,
        StateRequirement.RUNTIME_READ,
        TelemetryMode.NONE,
        default_output_mode,
        summary,
        startup_error=startup_error,
        effect=effect,
        agent_route=agent_route,
        agent_tier=agent_tier,
        needs_project=needs_project,
    )


def _write_runtime(
    path: tuple[str, ...],
    summary: str,
    *,
    default_output_mode: str = "text",
    startup_error: StartupErrorShape = StartupErrorShape.LEGACY,
    effect: Literal["none", "acts"] = "acts",
    agent_route: AgentRoute | None = None,
    agent_tier: AgentTier = "every",
) -> CommandDescriptor:
    return _descriptor(
        path,
        StartupClass.WRITE_RUNTIME,
        StateRequirement.RUNTIME_WRITE,
        TelemetryMode.SEGMENT,
        default_output_mode,
        summary,
        startup_error=startup_error,
        effect=effect,
        agent_route=agent_route,
        agent_tier=agent_tier,
    )


@dataclass(frozen=True)
class Unless:
    """A ``needs_project`` for a command that needs a project unless one of *parameters* is
    given; *instead* names them for the refusal of a call with no project."""

    parameters: tuple[str, ...]
    instead: str

    def __call__(self, arguments: Mapping[str, object]) -> bool:
        return not any(arguments.get(parameter) for parameter in self.parameters)


_unless_global = Unless(("all_projects", "global_flag"), "`--global` (every project)")
# A search of all runtime roots or of one file needs none; one by ID finds its own.
_search_needs_project = Unless(
    ("global_scope", "file_path"), "`--global` (every project) or a file"
)


def _unless_named(parameter: str) -> Unless:
    """A command over a path that defaults to the current directory needs a project only when
    the path isn't given."""

    return Unless((parameter,), f"`--{parameter} <a path on that machine>`")


def _message_needs_project(arguments: Mapping[str, object]) -> bool:
    """A message to a session finds its project through the session; one to an inbox, a
    person or a search needs none."""

    from meridian.lib.message.address import search_address

    ref = arguments.get("ref")
    return not (
        isinstance(ref, str)
        and (
            ref.startswith("@")
            or ref.rpartition("/")[2] == "inbox"
            or search_address(ref) is not None
        )
    )


_REPEAT_IS_SAFE: Final = "Run it again: a repeat is safe."
_REPEAT_CONSUMES: Final = (
    "Run it again: a repeat is safe, but the result may already be marked consumed there; "
    "add --no-observe to read it without consuming."
)

_COMMAND_DESCRIPTORS: tuple[CommandDescriptor, ...] = (
    replace(
        _descriptor(
            (),
            StartupClass.PRIMARY_LAUNCH,
            StateRequirement.RUNTIME_WRITE,
            TelemetryMode.SEGMENT,
            "text",
            "Launch or resume the primary harness.",
        ),
        joins_work=True,
    ),
    replace(
        _descriptor(
            ("serve",),
            StartupClass.SERVICE_ROOTLESS,
            StateRequirement.NONE,
            TelemetryMode.STDERR,
            "text",
            "Start FastMCP server on stdio.",
        ),
        converses=True,
    ),
    _descriptor(
        ("mars",),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Forward arguments to the bundled mars CLI.",
    ),
    _read_rootless(("mars", "models"), "Show Mars model commands."),
    _read_rootless(("mars", "list"), "List Mars-managed items.", effect="none"),
    _read_rootless(("mars", "models", "list"), "List Mars models.", effect="none"),
    _read_rootless(
        ("mars", "models", "prompting"), "Show model prompting guidance.", effect="none"
    ),
    # `mars agents set` writes; it falls back to the group.
    _read_rootless(("mars", "agents"), "List, inspect or configure Mars agents."),
    _read_rootless(("mars", "agents", "list"), "List Mars agents.", effect="none"),
    _read_rootless(("mars", "agents", "show"), "Show a Mars agent.", effect="none"),
    _read_rootless(("mars", "check"), "Validate a Mars source package.", effect="none"),
    _descriptor(
        ("models",),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Inspect the curated harness-model view.",
        effect="none",
    ),
    _descriptor(
        ("models", "list"),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Inspect the curated harness-model view.",
        effect="none",
    ),
    _read_rootless(
        ("skills",),
        "Read a bundled Meridian skill or list their triggers.",
        effect="none",
        needs_project=_never,
    ),
    _descriptor(
        ("completion", "bash"),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Emit bash completion script.",
        effect="none",
        needs_project=_never,
    ),
    _descriptor(
        ("completion", "zsh"),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Emit zsh completion script.",
        effect="none",
        needs_project=_never,
    ),
    _descriptor(
        ("completion", "fish"),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Emit fish completion script.",
        effect="none",
        needs_project=_never,
    ),
    _descriptor(
        ("completion", "install"),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Install shell completion.",
        needs_project=_never,
    ),
    replace(
        _descriptor(
            ("spawn",),
            StartupClass.WRITE_RUNTIME,
            StateRequirement.PROJECT_READ,
            TelemetryMode.NONE,
            "text",
            "Create a spawn via spawn default route.",
            agent_route="tool",
        ),
        joins_work=True,
    ),
    _read_runtime(
        ("spawn", "list"),
        "List spawns.",
        default_output_mode="text",
        effect="none",
        needs_project=_unless_global,
    ),
    # `show`, `status --full`, `wait` and `report show` consume the result they show.
    replace(
        _read_runtime(("spawn", "show"), "Show spawn details.", agent_route="shell"),
        repeat=_REPEAT_CONSUMES,
    ),
    replace(
        _read_runtime(
            ("spawn", "status"),
            "Show spawn status details without report body by default.",
            agent_route="shell",
        ),
        repeat=_REPEAT_CONSUMES,
    ),
    replace(
        _read_runtime(("spawn", "wait"), "Wait for spawns.", agent_route="shell"),
        repeat=_REPEAT_CONSUMES,
    ),
    _read_runtime(
        ("spawn", "collect"),
        "Collect unconsumed background spawn results.",
        default_output_mode="json",
        agent_route="tool",
    ),
    _read_runtime(
        ("spawn", "ack"),
        "Acknowledge delivered background spawn results.",
        default_output_mode="json",
        agent_route="tool",
    ),
    replace(
        _write_runtime(
            ("spawn", "cancel"),
            "Cancel a spawn.",
            default_output_mode="text",
            agent_route="tool",
        ),
        authorizes_caller=True,
    ),
    replace(
        _write_runtime(
            ("spawn", "cancel-all"),
            "Cancel running descendants without cancelling the caller.",
            default_output_mode="text",
            agent_route="tool",
        ),
        authorizes_caller=True,
    ),
    _write_runtime(
        ("spawn", "done"), "Confirm that a held child spawn is finished.", agent_route="shell"
    ),
    _write_runtime(
        ("spawn", "rearm"), "Stay open: the next check comes after going idle.", agent_route="shell"
    ),
    _read_runtime(
        ("spawn", "children"),
        "List child spawns.",
        default_output_mode="text",
        effect="none",
    ),
    _read_runtime(("spawn", "tree"), "Show a primary and the spawns under it.", effect="none"),
    _read_runtime(
        ("spawn", "trace"), "Print a work item's spawns as Markdown for a PR.", effect="none"
    ),
    _read_runtime(
        ("spawn", "subagents"),
        "List the agents to delegate to; `--all` for every installed agent.",
        effect="none",
    ),
    _read_runtime(("spawn", "stats"), "Show spawn stats.", effect="none"),
    _read_runtime(
        ("spawn", "context"),
        "Internal: what `--from` carries, for another machine's `--from`.",
        effect="none",
        agent_tier="spawner",
    ),
    _read_rootless(
        ("spawn", "last-held"),
        "Internal: who last held a role here, for another machine's `message`.",
        effect="none",
        agent_tier="spawner",
        needs_project=_never,
    ),
    replace(
        _read_runtime(("spawn", "report", "show"), "Show a spawn report.", agent_route="shell"),
        repeat=_REPEAT_CONSUMES,
    ),
    _read_runtime(("spawn", "report", "search"), "Search spawn reports.", effect="none"),
    # The picker resumes or forks; `--plain` only prints the list.
    replace(
        _read_runtime(
            ("session", "browse"),
            "Browse recent sessions; resume stopped or fork live ones.",
            agent_route="tool",
        ),
        tool_required_options=("plain",),
    ),
    _read_runtime(("session", "log"), "Show session log.", effect="none"),
    _read_runtime(("session", "export"), "Export session log.", effect="none"),
    _read_runtime(
        ("session", "search"),
        "Search session logs.",
        effect="none",
        needs_project=_search_needs_project,
    ),
    _write_runtime(
        ("session", "repair"),
        "Repair stored session metadata from explicit harness-session detection.",
    ),
    _write_runtime(
        ("session", "relocate"),
        "Point a moved chat's recorded paths at its new directory.",
    ),
    _read_runtime(
        ("session", "index"), "Show history index and native-search coverage.", effect="none"
    ),
    _read_runtime(
        ("session", "index", "status"),
        "Show history index and native-search coverage.",
        effect="none",
    ),
    _write_runtime(("session", "index", "rebuild"), "Rebuild history index and native search."),
    _read_runtime(("work",), "Show work dashboard.", effect="none"),
    _read_runtime(("work", "list"), "List work items.", effect="none"),
    _read_runtime(("work", "show"), "Show work item.", effect="none"),
    _read_runtime(("work", "sessions"), "Show sessions for work.", effect="none"),
    _read_runtime(("work", "current"), "Show current work.", effect="none"),
    _write_runtime(
        ("work", "path"),
        "Materialize a path under the active work scope.",
        agent_route="tool",
    ),
    _read_runtime(("work", "root"), "Show work root.", effect="none"),
    _write_runtime(
        ("work", "start"),
        "Start work item.",
        agent_route="tool",
    ),
    _write_runtime(("work", "switch"), "Switch current work.", agent_route="tool"),
    _write_runtime(("work", "done"), "Mark work done.", agent_route="tool"),
    _write_runtime(("work", "reopen"), "Reopen work item.", agent_route="tool"),
    _write_runtime(("work", "update"), "Update work item.", agent_route="tool"),
    _write_runtime(("work", "delete"), "Delete work item.", agent_route="tool"),
    _write_runtime(("work", "rename"), "Rename work item.", agent_route="tool"),
    _write_runtime(("work", "clear"), "Clear current work.", agent_route="tool"),
    _write_runtime(
        ("work", "task-dir"),
        "Print or set the active work item's source-code edit directory.",
        agent_route="tool",
    ),
    _read_rootless(("config", "show"), "Show resolved config.", effect="none"),
    _read_rootless(("config", "get"), "Get config value.", effect="none"),
    _write_project(
        ("config", "init"),
        "Initialize config.",
        root_source=RootSource.ARGV,
    ),
    _author_project(
        ("config", "set"),
        "Set config value.",
    ),
    _author_project(("config", "reset"), "Reset config value."),
    _read_project(("context",), "Show context paths.", effect="none"),
    # Not in the tool: it runs outside the sandbox, so it would print a folder that the
    # session's own shell may not be able to write.
    _read_runtime(("scratch",), "Create and print the throwaway folder.", agent_route="shell-only"),
    _read_runtime(("standing",), "Show standing orders and current work.", effect="none"),
    _read_runtime(
        ("live",),
        "Show this project's live sessions, or every project's with --global.",
        effect="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("dashboard",),
        "Serve a read-only page of work items and sessions.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    replace(
        _read_rootless(("doctor",), "Run doctor checks.", agent_route="tool"),
        tool_excluded_options=("prune", "global_", "kill_orphans"),
    ),
    _read_runtime(
        ("telemetry", "status"),
        "Show telemetry status.",
        effect="none",
        needs_project=_unless_global,
    ),
    # The tool buffers output until exit, so it cannot deliver a live tail.
    _read_runtime(
        ("telemetry", "tail"),
        "Tail telemetry events.",
        effect="none",
        agent_route="shell-only",
        needs_project=_unless_global,
    ),
    _read_runtime(
        ("telemetry", "query"),
        "Query telemetry events.",
        effect="none",
        needs_project=_unless_global,
    ),
    _write_project(("init",), "Initialize meridian in a project.", root_source=RootSource.ARGV),
    _read_runtime(
        ("ext",),
        "List extension commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(("ext", "list"), "List extensions.", effect="none", needs_project=_never),
    _read_runtime(("ext", "show"), "Show extension.", effect="none", needs_project=_never),
    _read_rootless(
        ("ext", "commands"), "List extension commands.", effect="none", needs_project=_never
    ),
    _read_runtime(("ext", "run"), "Run extension command."),
    _read_project(("hooks",), "List hooks.", effect="none"),
    _read_project(("hooks", "list"), "List hooks.", effect="none"),
    _read_project(("hooks", "check"), "Check hook configuration.", effect="none"),
    _read_project(("hooks", "run"), "Run hooks."),
    _read_runtime(("task-dir",), "Print the effective task directory.", effect="none"),
    _write_runtime(
        ("task-dir", "set"),
        "Set the spawn-scope task directory.",
        agent_route="tool",
    ),
    _write_runtime(
        ("task-dir", "clear"),
        "Clear the spawn-scope task directory override.",
        agent_route="tool",
    ),
    _read_rootless(("sync", "run"), "Run the sync daemon in the foreground.", needs_project=_never),
    _read_project(("sync", "now"), "Sync this project's git contexts now."),
    _read_project(
        ("sync", "status"), "Show the sync daemon and git context states.", effect="none"
    ),
    _write_rootless(
        ("sync", "service", "install"),
        "Install the sync daemon's user service.",
        needs_project=_never,
    ),
    _write_rootless(
        ("sync", "service", "uninstall"),
        "Remove the sync daemon's user service.",
        needs_project=_never,
    ),
    _author_project(
        ("workspace", "init"),
        "Initialize workspace config.",
    ),
    _read_rootless(
        ("kg",), "Summarize the document graph.", effect="none", needs_project=_unless_named("path")
    ),
    _read_rootless(
        ("kg", "graph"),
        "Render knowledge graph.",
        effect="none",
        needs_project=_unless_named("root"),
    ),
    _read_rootless(
        ("kg", "check"),
        "Check knowledge graph links.",
        effect="none",
        needs_project=_unless_named("path"),
    ),
    _read_rootless(
        ("mermaid",),
        "Show Mermaid validation help and parser.",
        effect="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("mermaid", "check"),
        "Check Mermaid diagrams.",
        effect="none",
        needs_project=_unless_named("path"),
    ),
    _read_rootless(
        ("artifact",), "Show artifact serving help.", effect="none", needs_project=_never
    ),
    _write_rootless(
        ("artifact", "serve"),
        "Serve a directory over tailscale.",
        needs_project=_unless_named("directory"),
    ),
    _read_rootless(
        ("artifact", "list"),
        "List active artifact serves.",
        effect="none",
        needs_project=_never,
    ),
    _write_rootless(("artifact", "stop"), "Stop an artifact serve.", needs_project=_never),
    _write_rootless(
        ("artifact", "gc"), "Garbage-collect expired artifact serves.", needs_project=_never
    ),
    _write_rootless(
        ("notify",), "Send a notification through its hook routes.", agent_route="tool"
    ),
    _read_runtime(
        ("message",),
        "Send a message to a session or a person.",
        agent_route="tool",
        startup_error=StartupErrorShape.MESSAGE,
        needs_project=_message_needs_project,
    ),
    _read_rootless(
        ("inbox",),
        "Show inbox help.",
        startup_error=StartupErrorShape.MESSAGE,
        needs_project=_never,
        effect="none",
    ),
    _read_rootless(
        ("inbox", "list"),
        "List the machine inbox's waiting messages.",
        startup_error=StartupErrorShape.MESSAGE,
        needs_project=_never,
        effect="none",
    ),
    _read_rootless(
        ("inbox", "read"),
        "Print one inbox message.",
        startup_error=StartupErrorShape.MESSAGE,
        needs_project=_never,
        effect="none",
    ),
    replace(
        _write_rootless(
            ("inbox", "take"),
            "Claim an inbox message.",
            agent_route="tool",
            agent_tier="primary-or-spawner",
            startup_error=StartupErrorShape.MESSAGE,
            needs_project=_never,
        ),
        repeat=_REPEAT_IS_SAFE,
    ),
    replace(
        _write_rootless(
            ("inbox", "release"),
            "Give an inbox claim back.",
            agent_route="tool",
            agent_tier="primary-or-spawner",
            startup_error=StartupErrorShape.MESSAGE,
            needs_project=_never,
        ),
        # A session releases only its own claim; a terminal releases anyone's.
        repeat=(
            "Read the message before you run it again: from a terminal, a repeat also "
            "releases a claim another session has made since."
        ),
    ),
    replace(
        _write_rootless(
            ("inbox", "offer"),
            "Tell a running session an inbox message looks like its own.",
            agent_route="tool",
            startup_error=StartupErrorShape.MESSAGE,
            needs_project=_never,
        ),
        repeat="Run it again: a repeat sends the notice again.",
    ),
    _read_rootless(
        ("machine",),
        "Machines this one can reach.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _write_rootless(("machine", "add"), "Save a machine.", needs_project=_never),
    _read_rootless(
        ("machine", "list"), "List saved machines.", effect="none", needs_project=_never
    ),
    _write_rootless(("machine", "remove"), "Forget a saved machine.", needs_project=_never),
    _read_rootless(
        ("machine", "status"),
        "Call each saved machine and report its state.",
        effect="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("machine", "name"), "Print this machine's name.", effect="none", needs_project=_never
    ),
    _write_rootless(("machine", "rename"), "Rename this machine.", needs_project=_never),
    _read_rootless(
        ("machine", "run"), "Receive a call from another machine.", needs_project=_never
    ),
    _read_rootless(
        ("idle",),
        "Manage harness idle schedules.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
        effect="none",
        agent_route="none",
    ),
    _read_rootless(
        ("idle", "config"),
        "Resolve idle policy.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
        effect="none",
    ),
    _write_rootless(
        ("idle", "arm"),
        "Arm an idle schedule.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "activity"),
        "Record whether a primary is mid-turn.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "return"),
        "Close an idle stretch.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "needs-permission"),
        "Forward a waiting permission prompt.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "fire"),
        "Claim an idle stage.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "event"),
        "Handle a harness idle event.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _read_rootless(
        ("idle", "status"),
        "Show open idle stretches.",
        startup_error=StartupErrorShape.IDLE,
        effect="none",
    ),
    _read_rootless(
        ("idle", "mod-path"),
        "Print the bundled Claude idle mod path.",
        startup_error=StartupErrorShape.IDLE,
        effect="none",
    ),
    _read_rootless(
        ("idle", "keepwarm"),
        "Manage per-session idle keepwarm state.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
        effect="none",
        agent_route="none",
    ),
    _read_rootless(
        ("idle", "keepwarm", "status"),
        "Show per-session idle keepwarm status.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
        effect="none",
    ),
    _write_rootless(
        ("idle", "keepwarm", "on"),
        "Enable keepwarm for this session.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "keepwarm", "off"),
        "Disable keepwarm for this session.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "keepwarm", "toggle"),
        "Toggle keepwarm for this session.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "keepwarm", "claim"),
        "Claim and render the next due idle prompt.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _write_rootless(
        ("idle", "keepwarm", "end"),
        "End idle prompts for the active stretch.",
        default_output_mode="json",
        startup_error=StartupErrorShape.IDLE,
    ),
    _read_rootless(("qi",), "Show inline knowledge for current path.", effect="none"),
    _read_rootless(("qi", "graph"), "Show the project guidance graph.", effect="none"),
    _read_rootless(("qi", "list"), "List all inline knowledge locations.", effect="none"),
    _read_rootless(("qi", "check"), "Check inline knowledge health.", effect="none"),
    _descriptor(
        ("streaming", "serve"),
        StartupClass.SERVICE_RUNTIME,
        StateRequirement.RUNTIME_WRITE,
        TelemetryMode.SEGMENT,
        "text",
        "Deprecated: use meridian spawn instead.",
    ),
    _descriptor(
        ("test",),
        StartupClass.TRIVIAL,
        StateRequirement.NONE,
        TelemetryMode.NONE,
        "text",
        "Show help for test and demo commands.",
        effect="none",
        agent_route="none",
    ),
    _descriptor(
        ("bootstrap",),
        StartupClass.WRITE_RUNTIME,
        StateRequirement.RUNTIME_WRITE,
        TelemetryMode.SEGMENT,
        "text",
        "Bootstrap an agent runtime.",
    ),
    _read_rootless(
        ("completion",),
        "Show completion commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _write_rootless(("statusline",), "Customize harness statuslines.", needs_project=_never),
    _read_rootless(
        ("statusline", "status"), "Show statusline setup.", effect="none", needs_project=_never
    ),
    _write_rootless(
        ("statusline", "install"), "Install bundled statuslines.", needs_project=_never
    ),
    _write_rootless(
        ("statusline", "uninstall"), "Uninstall bundled statuslines.", needs_project=_never
    ),
    _read_rootless(
        ("statusline", "render"),
        "Render one harness statusline.",
        effect="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("config",),
        "Show configuration commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("session",),
        "Show session commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    # Keep the removal notice reachable through MCP without advertising it to Bash.
    _read_rootless(
        ("spawn", "log"),
        "Removed: use meridian session log.",
        effect="none",
        agent_route="tool",
        needs_project=_never,
    ),
    _read_rootless(
        ("spawn", "report"),
        "Show report commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("streaming",),
        "Show streaming commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("sync",),
        "Show context sync commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("sync", "service"),
        "Show sync service commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("telemetry",),
        "Show telemetry commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
    _read_rootless(
        ("workspace",),
        "Show workspace commands.",
        effect="none",
        agent_route="none",
        needs_project=_never,
    ),
)

COMMAND_CATALOG = CommandCatalog(_COMMAND_DESCRIPTORS)

# `meridian --version`, which has no command path: sent to another machine, it reports that
# machine's version.
VERSION_DESCRIPTOR: Final = _read_rootless(
    (), "Print the version.", effect="none", needs_project=_never
)

__all__ = [
    "COMMAND_CATALOG",
    "VERSION_DESCRIPTOR",
    "CommandCatalog",
    "CommandDescriptor",
    "Unless",
]
