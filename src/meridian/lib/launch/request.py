from collections.abc import Sequence
from enum import StrEnum
from typing import Literal, Self
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field

from meridian.lib.core.context_ref import ContextRef
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.overrides import ApprovalValue, EffortValue, RuntimeOverrides
from meridian.lib.core.permission_policy import EnforcementReport
from meridian.lib.core.tools import ToolRule
from meridian.lib.harness.launch_types import OutgoingRequest
from meridian.lib.launch.composition import PromptDocument
from meridian.lib.launch.launch_types import TerminalSurfaceMode
from meridian.lib.state.machine_ids import claim_root
from meridian.lib.state.session_store import ConversationModelSelection, SessionModelSelectionEvent


def _empty_template_vars() -> dict[str, str]:
    return {}


def _empty_agent_metadata() -> dict[str, str]:
    return {}


def cross_harness_continue_error(
    chat_ref: str | None, source_harness: str, requested_harness: str
) -> str:
    reference = chat_ref or "the source chat"
    return (
        f"Cannot continue chat {reference} from harness '{source_harness}' "
        f"with requested harness '{requested_harness}'; start a new chat."
    )


def _empty_config_snapshot() -> dict[str, object]:
    return {}


def present(value: str | None) -> str | None:
    """Return *value* stripped, or ``None`` when blank."""

    if value is None:
        return None
    normalized = value.strip()
    return normalized or None


InheritPath = Literal["fork", "fork-fresh", "from"]


class InheritedOverrides(BaseModel):
    """What a ``--fork`` / ``--fork-fresh`` / ``--from`` source hands the new launch.

    ``agent`` is the source's agent; policy resolution runs it only when no ``-a`` was
    given and compares the agent it resolves against it. Mars ranks ``model`` through
    ``sandbox`` once (``--inherited-*``, ``--inherited-rank``); ``skills`` (forks only),
    ``source_label`` and ``task_dir`` feed skill carry and the ``Inherited from`` note.
    """

    model_config = ConfigDict(frozen=True)

    path: InheritPath | None = None
    agent: str | None = None
    agent_opt_out: bool = False
    model: str | None = None
    harness: str | None = None
    effort: EffortValue = None
    approval: ApprovalValue = None
    sandbox: str | None = None
    skills: tuple[str, ...] = ()
    source_label: str | None = None
    task_dir: str | None = None


class NetworkOverrides(BaseModel):
    """Raw per-launch network additions passed to Mars for policy resolution."""

    model_config = ConfigDict(frozen=True)

    mode: Literal["allow", "deny", "allowlist"] | None = None
    allow: tuple[str, ...] = ()
    deny: tuple[str, ...] = ()


class SessionRequest(BaseModel):
    """Session continuation options carried across prepare/execute boundaries."""

    model_config = ConfigDict(frozen=True)

    continue_chat_id: str | None = None
    requested_harness_session_id: str | None = None
    initial_model_selection: SessionModelSelectionEvent | None = None
    continue_fork: bool = False
    source_control_root: str | None = None
    source_execution_cwd: str | None = None
    source_native_store: str | None = None
    forked_from_chat_id: str | None = None
    forked_from_history_id: UUID | None = None
    context_from_chat_id: str | None = None
    context_from_history_id: UUID | None = None
    context_from_chat_ids: tuple[str, ...] = ()
    continue_harness: str | None = None
    continue_source_tracked: bool = False
    continue_source_ref: str | None = None
    primary_session_mode: str | None = None
    conversation_intent: ConversationModelSelection | None = None
    # A fork's native session starts with the instructions its source's session holds.
    held_append_instructions: str | None = ""
    held_instructions_digest: str | None = None

    @property
    def source_ref(self) -> str:
        return self.continue_source_ref or self.requested_harness_session_id or "source"

    def given_context(self, refs: Sequence[ContextRef]) -> Self:
        """This request with the ``--from`` sources its session starts from recorded.

        Another machine's chat isn't in this machine's records. A chat in another project is
        named only by a machine-wide ID: an older one may also name a chat of this project.
        """

        local = [
            ref
            for ref in refs
            if ref.machine is None
            and ref.chat_id is not None
            and (ref.same_project or claim_root(ref.chat_id) is not None)
        ]
        chats = tuple(dict.fromkeys(ref.chat_id for ref in local))
        return self.model_copy(
            update={
                "context_from_chat_id": local[0].chat_id if local else None,
                "context_from_history_id": local[0].history_id if local else None,
                "context_from_chat_ids": chats if len(chats) > 1 else (),
            }
        )


def is_exact_continue_session(session: SessionRequest) -> bool:

    primary_mode = ((session.primary_session_mode or "").strip().lower()) or None
    return not session.continue_fork and (
        primary_mode == "resume"
        or (
            ((session.requested_harness_session_id or "").strip() != "")
            and ((session.continue_source_ref or "").strip() != "")
        )
    )


class RequestPromptPayload(BaseModel):
    """Typed managed prompt payload carried across persisted request boundaries."""

    model_config = ConfigDict(frozen=True)

    adhoc_agent_payload: str = ""
    appended_system_prompt: str | None = None
    user_turn_content: str | None = None


class SpawnRequest(BaseModel):
    """Raw spawn request used to reconstruct launch composition at execute time."""

    model_config = ConfigDict(frozen=True)

    # The caller's task prompt. Never the composed launch text: every prepare
    # renders ``context_refs`` and ``reference_files`` around it, so feeding the
    # composed text back in would render them twice.
    prompt: str
    primary_prompt_is_synthetic: bool = False
    model: str | None = None
    # The spawning session's model ID, for fresh spawns only (sent to Mars as --spawner-model).
    spawner_model: str | None = None
    harness: str | None = None
    agent: str | None = None
    agent_opt_out: bool = False
    skills: tuple[str, ...] = ()
    supplemental_prompt_documents: tuple[PromptDocument, ...] = ()

    extra_args: tuple[str, ...] = ()
    tool_rules: tuple[ToolRule, ...] = ()
    # Mars-named agent/task deny candidates; bind selects them after profile opt-outs.
    platform_tool_rules: tuple[ToolRule, ...] = ()
    env: dict[str, str] = Field(default_factory=dict)
    ignore_direnv: bool | None = None
    network_overrides: NetworkOverrides = NetworkOverrides()

    # Execution policy carrier (replaces flat effort/sandbox/approval/autocompact/autocompact_pct)
    execution_policy: ResolvedExecutionPolicy = Field(default_factory=ResolvedExecutionPolicy)
    # Launch defaults inherited from a --fork / --fork-fresh / --from source (own provenance tier).
    inherited_overrides: InheritedOverrides = Field(default_factory=InheritedOverrides)

    session: SessionRequest = Field(default_factory=SessionRequest)

    # ``--from`` refs, resolved once at the request boundary (cli or spawn prepare).
    context_refs: tuple[ContextRef, ...] = ()
    reference_files: tuple[str, ...] = ()
    reference_copies: dict[str, dict[str, str]] = Field(default_factory=dict)
    template_vars: dict[str, str] = Field(default_factory=_empty_template_vars)

    work_id_hint: str | None = None
    inherited_context_work_id: str | None = None
    goal: str | None = None
    warning: str | None = None
    agent_metadata: dict[str, str] = Field(default_factory=_empty_agent_metadata)
    prompt_payload: RequestPromptPayload = Field(default_factory=RequestPromptPayload)
    launch_policy_snapshot: LaunchPolicySnapshot | None = None

    # Resolved metadata (computed at prepare time; NOT used by executors for composition)
    skill_paths: tuple[str, ...] = ()
    model_selection_requested_token: str | None = None
    model_selection_canonical_id: str | None = None
    model_selection_provider_constraint: str | None = None
    model_selection_harness_provenance: str | None = None
    matched_policy_rule: str | None = None
    selection_report: dict[str, object] | None = None
    terminal_surface_mode: TerminalSurfaceMode = TerminalSurfaceMode.PTY_MEDIATED
    # Preview command for dry-run display only.  Executors MUST NOT use this field.
    cli_command: tuple[str, ...] = ()
    # Dry-run display only, like ``cli_command``: what a server-driven harness is then sent.
    harness_requests: tuple[OutgoingRequest, ...] = ()
    # Dry-run display only, like ``cli_command``: what the harness enforces from the policy.
    permission_report: EnforcementReport = ()
    authority_root: str | None = None
    task_cwd: str | None = None
    reference_anchor: str | None = None
    task_cwd_source: str | None = None
    task_cwd_work_item: str | None = None
    pi_task_ping_interval_seconds: float | None = None
    pi_task_ping_reset_on_activity: bool | None = None


class LaunchArgvIntent(StrEnum):
    """Whether the caller needs subprocess argv or only the typed launch spec."""

    REQUIRED = "required"
    SPEC_ONLY = "spec_only"


class LaunchCompositionSurface(StrEnum):
    """Which launch surface is asking the factory to normalize raw inputs."""

    DIRECT = "direct"
    PRIMARY = "primary"
    SPAWN_PREPARE = "spawn_prepare"


class LaunchRuntime(BaseModel):
    """Runtime context known by the driving adapter, not provided by callers."""

    model_config = ConfigDict(frozen=True)

    argv_intent: LaunchArgvIntent = LaunchArgvIntent.REQUIRED
    # DIRECT = pre-resolved request; spawn must use build_spawn_mars_runtime.
    composition_surface: LaunchCompositionSurface = LaunchCompositionSurface.DIRECT
    config_snapshot: dict[str, object] = Field(default_factory=_empty_config_snapshot)
    runtime_override_snapshot: dict[str, object] | None = None
    debug: bool = False
    runtime_root: str
    config_root: str | None = None
    control_root: str | None = None
    requested_task_cwd: str | None = None
    # Legacy aliases retained for compatibility with older persisted payloads.
    # project_paths_project_root == config_root
    # project_paths_execution_cwd == requested_task_cwd
    project_paths_project_root: str | None = None
    project_paths_execution_cwd: str | None = None

    @property
    def resolved_config_root(self) -> str:
        configured = (self.config_root or "").strip()
        if configured:
            return configured
        legacy = (self.project_paths_project_root or "").strip()
        if legacy:
            return legacy
        raise ValueError("LaunchRuntime is missing config_root/project_paths_project_root.")

    @property
    def resolved_control_root(self) -> str:
        explicit = (self.control_root or "").strip()
        if explicit:
            return explicit
        return self.resolved_config_root

    @property
    def resolved_requested_task_cwd(self) -> str | None:
        explicit = (self.requested_task_cwd or "").strip()
        if explicit:
            return explicit
        legacy = (self.project_paths_execution_cwd or "").strip()
        return legacy or None

    @property
    def has_runtime_override_snapshot(self) -> bool:
        return self.runtime_override_snapshot is not None

    @property
    def resolved_runtime_overrides(self) -> RuntimeOverrides:
        if self.runtime_override_snapshot is not None:
            return RuntimeOverrides.model_validate(self.runtime_override_snapshot)
        return RuntimeOverrides()


__all__ = [
    "InheritPath",
    "InheritedOverrides",
    "LaunchArgvIntent",
    "LaunchCompositionSurface",
    "LaunchPolicySnapshot",
    "LaunchRuntime",
    "NetworkOverrides",
    "RequestPromptPayload",
    "SessionRequest",
    "SpawnRequest",
]
