from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum, StrEnum
from pathlib import Path
from types import MappingProxyType
from typing import TYPE_CHECKING, Any, Literal, TypeVar, cast

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    model_validator,
)

from meridian.lib.core.execution_policy import (
    NativeConfigValue,
)
from meridian.lib.core.execution_policy import (
    ResolvedExecutionPolicy as ResolvedExecutionPolicy,
)
from meridian.lib.core.overrides import AutocompactPctValue, AutocompactValue
from meridian.lib.core.permission_policy import PermissionPolicy
from meridian.lib.state.native_identity import NativeIdentity

if TYPE_CHECKING:
    from meridian.lib.core.types import HarnessId
    from meridian.lib.harness.adapter import SpawnParams
    from meridian.lib.launch.composition import ComposedLaunchContent, ProjectedContent
    from meridian.lib.launch.reference import ReferenceItem


class TerminalSurfaceMode(StrEnum):
    """How Meridian surfaces an interactive harness terminal."""

    PTY_MEDIATED = "pty_mediated"
    NATIVE_INHERIT = "native_inherit"


class ProvenanceLevel(Enum):
    CLI = "cli"
    ENV = "env"
    # A per-agent section of the user's config.toml (``lib/config/agent_routing.py``).
    AGENT_CONFIG = "agent-config"
    OVERLAY_MODEL_POLICY = "overlay-model-policy"
    OVERLAY = "overlay"
    SETTINGS_MODEL_POLICY = "settings-model-policy"
    MATCHED_POLICY_RULE = "matched_policy_rule"
    PROFILE_MODEL_POLICY = "profile-model-policy"
    PROFILE_DEFAULT = "profile-default"
    CONFIG_DEFAULT = "config-default"
    ALIAS_DEFAULT = "alias-default"
    UNSET = "unset"


@dataclass(frozen=True)
class FieldProvenance:
    """Records where each effective field value came from."""

    model_source: ProvenanceLevel = ProvenanceLevel.UNSET
    harness_source: ProvenanceLevel = ProvenanceLevel.UNSET
    effort_source: ProvenanceLevel = ProvenanceLevel.UNSET
    approval_source: ProvenanceLevel = ProvenanceLevel.UNSET
    sandbox_source: ProvenanceLevel = ProvenanceLevel.UNSET
    network_source: ProvenanceLevel = ProvenanceLevel.UNSET
    autocompact_source: ProvenanceLevel = ProvenanceLevel.UNSET
    autocompact_pct_source: ProvenanceLevel = ProvenanceLevel.UNSET
    timeout_source: ProvenanceLevel = ProvenanceLevel.UNSET
    resident_rearm_budget_source: ProvenanceLevel = ProvenanceLevel.UNSET


class CompositionWarning(BaseModel):
    """User-visible warning emitted by launch composition stages."""

    model_config = ConfigDict(frozen=True, arbitrary_types_allowed=True)

    code: str
    message: str
    detail: dict[str, str] | None = None

    @model_validator(mode="before")
    @classmethod
    def _freeze_detail(cls, value: object) -> object:
        if not isinstance(value, dict):
            return value
        raw_value = cast("dict[Any, Any]", value)
        payload: dict[str, Any] = {str(key): item for key, item in raw_value.items()}
        detail = payload.get("detail")
        if isinstance(detail, dict):
            raw_detail = cast("dict[Any, Any]", detail)
            payload["detail"] = {str(key): str(item) for key, item in raw_detail.items()}
        return payload


@dataclass(frozen=True)
class ClaudeRuntimeResolution:
    """Per-launch Claude facts shared by projection and permission reporting."""

    plugin_dirs: tuple[str, ...] = ()
    warnings: tuple[CompositionWarning, ...] = ()
    # Populated from the final child environment by Claude's ``bind_spec`` port;
    # empty on a spec that did not pass through bind.
    settings_allows: tuple[tuple[str, tuple[str, ...]], ...] = ()
    # Whether the starting prompt reaches Claude through the first-turn mod instead of
    # argv. Decided once in ``bind_spec`` so argv and env cannot disagree.
    first_turn_by_mod: bool = False


@dataclass(frozen=True)
class CodexRuntimeResolution:
    """Per-launch result of projecting Meridian's Codex execpolicy rule."""

    rules_file_path: str | None = None
    rules_file_error: str | None = None
    # Names of the rules files in place after the launch's write, written or already current.
    rules_files_in_place: tuple[str, ...] = ()


@dataclass(frozen=True)
class UserGrantsResolution:
    """What a real launch did to the harness user settings file that grants Meridian's commands."""

    path: str
    # Why the file was left unchanged; None when every entry is in place.
    error: str | None = None


class ResolvedLaunchSpec(BaseModel):
    """Transport-neutral resolved configuration for one harness launch."""

    model_config = ConfigDict(frozen=True, arbitrary_types_allowed=True)

    # str at runtime (HarnessId is StrEnum — direct import triggers harness __init__ bootstrap).
    harness: str | None = None
    model: str | None = None

    effort: str | None = None
    autocompact: AutocompactValue = None
    autocompact_pct: AutocompactPctValue = None
    prompt: str = ""

    continue_session_id: str | None = None
    continue_fork: bool = False
    native_identity: NativeIdentity | None = None

    permission_policy: PermissionPolicy = PermissionPolicy()
    native_config: NativeConfigValue = Field(
        default_factory=lambda: ResolvedExecutionPolicy().native_config
    )
    extra_args: tuple[str, ...] = ()

    interactive: bool = False

    projected_roots: tuple[Path, ...] = ()

    # Adapter-local projections: fields used by specific harness adapters.
    # All are optional and default to their zero values so unused adapters
    # don't need to set them.

    # Harness-level agent identity. Codex also shows it in the managed bootstrap turn.
    agent_name: str | None = None
    appended_system_prompt: str | None = None

    agents_payload: str | None = None
    prompt_file_path: str | None = None
    settings_file_path: str | None = None
    claude_runtime: ClaudeRuntimeResolution = ClaudeRuntimeResolution()

    user_turn_content: str | None = None

    # Codex only: subprocess `-o` target; None for every other harness.
    report_output_path: str | None = None
    base_instructions: str | None = None
    developer_instructions: str | None = None
    codex_runtime: CodexRuntimeResolution = CodexRuntimeResolution()
    # Set by a real launch of a harness whose user settings carry Meridian's command grants;
    # None on a dry run and for other harnesses.
    user_grants: UserGrantsResolution | None = None

    skills: tuple[str, ...] = ()
    # Using Any for reference_items to avoid circular import with ReferenceItem.
    reference_items: tuple[Any, ...] = ()
    # OpenCode's backend version, resolved once at bind from ``[harness.opencode] version``
    # and the installed binary (the harness's ``bind_spec`` port). The permission compile,
    # the config projection, argv guards and the connection all read it. ``None`` on a
    # spec that did not pass through bind.
    opencode_version: Literal["v1", "v2"] | None = None

    task_cwd: str | None = None

    pi_extension_entrypoints: tuple[str, ...] = ()
    load_all_pi_extensions: bool = False

    @model_validator(mode="after")
    def _validate_continue_fork_requires_session(self) -> ResolvedLaunchSpec:
        if self.continue_fork and not self.continue_session_id:
            raise ValueError("continue_fork=True requires continue_session_id")
        return self


@dataclass(frozen=True)
class ResolvedLaunchRouting:
    """Typed launch-routing output from policy resolution."""

    model: str | None
    harness: HarnessId
    agent: str | None


@dataclass(frozen=True)
class PreparedPromptPayload:
    """Typed prompt-channel payload carried from content composition into bind."""

    adhoc_agent_payload: str = ""
    appended_system_prompt: str | None = None
    user_turn_content: str | None = None


@dataclass(frozen=True)
class PreparedLaunchContent:
    """Typed content-composition output consumed by later launch binding."""

    final_prompt: str = ""
    loaded_references: tuple[ReferenceItem, ...] = ()
    prompt_payload: PreparedPromptPayload = field(default_factory=PreparedPromptPayload)
    projected_content: ProjectedContent | None = None
    composed_content: ComposedLaunchContent | None = None


@dataclass(frozen=True)
class PreparedLaunchRuntimeSeeds:
    """Prepare-phase runtime/session facts carried into bind."""

    seed_harness_session_id: str | None = None
    seed_session_args: tuple[str, ...] = ()


@dataclass(frozen=True)
class ResolvedLaunchEnvironment:
    """Categorized child-environment facts owned by bind/runtime resolution."""

    child_context_env: MappingProxyType[str, str]
    plan_env: MappingProxyType[str, str]
    runtime_override_env: MappingProxyType[str, str]
    bind_env_overrides: MappingProxyType[str, str]
    runner_overlay_env: MappingProxyType[str, str]
    final_env: MappingProxyType[str, str]

    @classmethod
    def build(
        cls,
        *,
        child_context_env: dict[str, str],
        plan_env: dict[str, str],
        runtime_override_env: dict[str, str],
        bind_env_overrides: dict[str, str],
        runner_overlay_env: dict[str, str],
        final_env: dict[str, str],
    ) -> ResolvedLaunchEnvironment:
        return cls(
            child_context_env=MappingProxyType(dict(child_context_env)),
            plan_env=MappingProxyType(dict(plan_env)),
            runtime_override_env=MappingProxyType(dict(runtime_override_env)),
            bind_env_overrides=MappingProxyType(dict(bind_env_overrides)),
            runner_overlay_env=MappingProxyType(dict(runner_overlay_env)),
            final_env=MappingProxyType(dict(final_env)),
        )


@dataclass(frozen=True)
class ResolvedLaunchBinding:
    """Typed runtime/session/launch-spec output produced by bind."""

    work_id: str | None
    child_cwd: Path
    run_params: SpawnParams
    spec: ResolvedLaunchSpec
    argv: tuple[str, ...]
    environment: ResolvedLaunchEnvironment
    effective_harness_session_id: str | None = None
    seed_harness_session_args: tuple[str, ...] = ()


SpecT = TypeVar("SpecT", bound=ResolvedLaunchSpec)


def summarize_composition_warnings(
    warnings: tuple[CompositionWarning, ...],
) -> str | None:
    parts = [warning.message.strip() for warning in warnings if warning.message.strip()]
    if not parts:
        return None
    return "; ".join(parts)
