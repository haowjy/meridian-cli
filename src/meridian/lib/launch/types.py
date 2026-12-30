from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

from pydantic import BaseModel, ConfigDict, Field

from meridian.lib.core.context_ref import ContextRef
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.permission_policy import EnforcementReport
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.launch_types import ManagedPrimaryPreview
from meridian.lib.harness.user_settings import UserSettings
from meridian.lib.launch.composition import PromptDocument
from meridian.lib.launch.request import InheritedOverrides, NetworkOverrides, SessionRequest
from meridian.lib.ops.default_agent import DefaultAgent

_CONTINUATION_GUIDANCE = (
    "You are resuming an existing Meridian session. Continue from the current state, "
    "preserve prior decisions unless evidence has changed, and avoid duplicating "
    "already-completed work."
)
_FORK_GUIDANCE = (
    "You are working in a forked Meridian session - a branch from a prior conversation. "
    "You have the full context from the original session. The user wants to explore "
    "a different direction from here. Do not repeat completed work."
)


class SessionMode(StrEnum):
    """How this launch relates to prior conversation state."""

    FRESH = "fresh"
    RESUME = "resume"
    FORK = "fork"


@dataclass(frozen=True)
class SessionIntent:
    """Resolved session intent for launch planning."""

    mode: SessionMode
    harness_session_id: str | None = None
    chat_id: str | None = None
    forked_from_chat_id: str | None = None


class LaunchRequest(BaseModel):
    """Inputs for launching one primary agent session."""

    model_config = ConfigDict(frozen=True)

    model: str | None = None
    harness: str | None = None
    agent: str | None = None
    agent_opt_out: bool = False
    work_id: str | None = None
    task_dir: str | None = None
    from_task_dir: str | None = None
    inherited_overrides: InheritedOverrides = Field(default_factory=InheritedOverrides)
    session_mode: SessionMode = SessionMode.FRESH
    passthrough_args: tuple[str, ...] = ()
    pinned_context: str = ""
    supplemental_prompt_documents: tuple[PromptDocument, ...] = ()
    context_refs: tuple[ContextRef, ...] = ()  # resolved once by the caller; see SpawnRequest
    reference_files: tuple[str, ...] = ()
    reference_copies: dict[str, dict[str, str]] = Field(default_factory=dict)
    prompt: str | None = None
    skills: tuple[str, ...] = ()
    goal: str | None = None
    include_bootstrap_documents: bool = False
    dry_run: bool = False
    # Interactive primary launch prep already handled or attempted any mandatory host sync.
    host_sync_handled: bool = False
    ignore_direnv: bool | None = None
    network_overrides: NetworkOverrides = NetworkOverrides()
    # Replay persisted launch contract on primary --continue (idempotent resume).
    launch_policy_snapshot: LaunchPolicySnapshot | None = None
    # Execution policy carrier (replaces flat effort/sandbox/approval/autocompact/etc.)
    execution_policy: ResolvedExecutionPolicy = Field(default_factory=ResolvedExecutionPolicy)
    session: SessionRequest = Field(default_factory=SessionRequest)


class LaunchResult(BaseModel):
    """Result metadata from a completed primary launch."""

    model_config = ConfigDict(frozen=True)

    launch_plan: ManagedPrimaryPreview | None = None
    command: tuple[str, ...]
    permission_report: EnforcementReport = ()
    exit_code: int
    default_agent: DefaultAgent | None = None
    continue_ref: str | None = None
    continue_chat_id: str | None = None
    primary_spawn_id: str | None = None
    warning: str | None = None
    terminal_surface_mode: str | None = None
    turn_observed: bool | None = None
    launcher_diagnostics_path: Path | None = None
    # Plugin-held primaries return the prepared command without entering a runner.
    # Dry runs expose the same directory and environment overlay.
    plugin_hosted_harness: HarnessId | None = None
    command_cwd: Path | None = None
    command_env: dict[str, str] = Field(default_factory=dict)
    append_instructions: str | None = None
    user_settings: tuple[UserSettings, ...] = Field(default=(), exclude=True, repr=False)


def build_primary_prompt(request: LaunchRequest) -> str:

    sections: list[str] = ["# Meridian Session"]

    if request.session_mode == SessionMode.FRESH:
        sections.extend(
            [
                "",
                "# Session Mode",
                "",
                "Start a fresh primary conversation for this space.",
            ]
        )
    elif request.session_mode == SessionMode.FORK:
        sections.extend(["", "# Fork Guidance", "", _FORK_GUIDANCE])
    else:
        sections.extend(["", "# Continuation Guidance", "", _CONTINUATION_GUIDANCE])

    if request.pinned_context.strip():
        sections.extend(["", "# Re-Injected Pinned Context", "", request.pinned_context.strip()])

    return "\n".join(sections).strip()


__all__ = [
    "LaunchRequest",
    "LaunchResult",
    "SessionIntent",
    "SessionMode",
    "build_primary_prompt",
]
