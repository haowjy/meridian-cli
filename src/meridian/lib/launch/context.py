from __future__ import annotations

import os
import tempfile
from collections.abc import Callable, Mapping
from dataclasses import asdict, dataclass, field, replace
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING

import structlog

from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.catalog.model_aliases import AliasEntry
from meridian.lib.config.context_config import (
    ContextConfig,
    ContextSourceType,
)
from meridian.lib.config.harness_models import HarnessProfileConfig, PiHarnessProfileConfig
from meridian.lib.config.loader import (
    load_config,
    load_config_for_launch,
    resolve_pi_harness_profile,
)
from meridian.lib.config.models import MeridianConfig
from meridian.lib.config.project_paths import ProjectConfigPaths
from meridian.lib.config.workspace import get_projectable_roots
from meridian.lib.context.resolved import IndexedContextBackend, ResolvedContext
from meridian.lib.context.resolver import ResolvedContextPaths, resolve_context_paths
from meridian.lib.core.caller_boundary import (
    CALLER_BOUNDARY_ENV,
    CallerBoundary,
    CallerBoundaryCheck,
    sandbox_identity,
)
from meridian.lib.core.context_ref import ContextRef, render_context_refs
from meridian.lib.core.depth import CALLER_MAX_DEPTH_ENV, bound_max_depth
from meridian.lib.core.execution_policy import NativeConfig
from meridian.lib.core.overrides import RuntimeOverrides
from meridian.lib.core.permission_policy import (
    EnforcementReport,
    PermissionPolicy,
    build_permission_policy,
)
from meridian.lib.core.tools import PLATFORM_ORIGIN, PROJECT_ORIGIN, ToolRule
from meridian.lib.core.types import HarnessId, ModelId, SpawnId
from meridian.lib.harness.adapter import SpawnParams, SubprocessHarness
from meridian.lib.harness.bundle import (
    bind_launch_runtime,
    bind_launch_spec,
    get_launch_ports,
    project_effective_policy,
)
from meridian.lib.harness.user_settings import (
    UserSettings,
    ensure_user_settings,
    user_settings_problem,
)
from meridian.lib.inbox.count import launch_line
from meridian.lib.launch.child_env import validate_child_env_keys
from meridian.lib.launch.composition import ContentProjectionContext
from meridian.lib.launch.launch_types import (
    CompositionWarning,
    PreparedLaunchContent,
    PreparedLaunchRuntimeSeeds,
    PreparedPromptPayload,
    ProvenanceLevel,
    ResolvedLaunchBinding,
    ResolvedLaunchEnvironment,
    ResolvedLaunchSpec,
    summarize_composition_warnings,
)
from meridian.lib.launch.request import cross_harness_continue_error
from meridian.lib.launch.session_links import (
    execution_link_chat,
    republish_chat_links,
    session_task_link_path,
    session_work_link_path,
)
from meridian.lib.launch.workspace_projection import (
    project_workspace_roots,
)
from meridian.lib.ops.default_agent import DefaultAgent
from meridian.lib.ops.mars import MarsAgentInventory
from meridian.lib.platform import IS_POSIX
from meridian.lib.state import work_repository
from meridian.lib.state.native_identity import PrecreatedSession
from meridian.lib.state.paths import (
    LaunchPaths,
    load_context_config,
    resolve_ambient_work_dir,
    resolve_kb_dir,
    resolve_project_paths,
)
from meridian.lib.state.runtime_root import derive_runtime_root_from_project
from meridian.lib.state.spawn_scope import write_spawn_scope_task_dir
from meridian.lib.state.user_paths import ensure_project_lifetime_lock
from meridian.lib.streaming.control_socket import socket_directory
from meridian.lib.telemetry import emit_telemetry
from meridian.plugin_api.git import resolve_clone_path
from meridian.plugin_api.types import SpawnKind

from .cli_shim import drop_inherited_shims, pin_launching_build, write_pinned_shim
from .command import (
    build_launch_argv,
    normalize_system_prompt_passthrough_args,
    resolve_launch_spec_stage,
)
from .composition import (
    ComposedLaunchContent,
    CompositionBlock,
    GuidancePhase,
    ProjectedContent,
    build_inline_file_contributions,
    build_reference_routing,
    join_content_blocks,
    render_append_instructions_block,
    replace_capabilities_block,
    snapshot_append_instructions,
)
from .cwd import LaunchDirectoryContext
from .env import build_env_plan, merge_env_overrides, path_within, undo_direnv
from .permissions import launch_permission_rules
from .policies import (
    ModelSelectionContext,
    ResolvedLaunchPolicy,
    SpawnAccess,
    SpawnOffer,
    SurfacePolicyInput,
    resolve_launch_policy,
    resolve_spawn_access,
)
from .policy_snapshot import build_launch_policy_snapshot, overlay_continue_selection
from .prompt import (
    build_goal_instruction,
    build_primary_preamble,
    build_report_instruction,
    build_spawn_preamble,
)
from .prompt_context import compose_skill_prompt_documents
from .reference import (
    ReferenceItem,
    load_reference_items,
    resolve_template_variables,
    substitute_template_variables,
)
from .request import (
    LaunchArgvIntent,
    LaunchCompositionSurface,
    LaunchRuntime,
    RequestPromptPayload,
    SpawnRequest,
    is_exact_continue_session,
)
from .resolve import (
    format_missing_skills_warning,
    resolve_profile_path,
    resolve_skill_paths,
)
from .spawn_guidance import (
    build_capabilities_prompt,
    build_guidance_blocks,
    build_launch_facts_prompt,
)
from .text_utils import strip_stale_report_paths
from .workspace import resolve_workspace_snapshot_for_launch

if TYPE_CHECKING:
    from meridian.lib.harness.registry import HarnessRegistry


logger = structlog.get_logger(__name__)


@dataclass(frozen=True)
class ChildEnvContext:
    resolved: ResolvedContext

    @classmethod
    def from_environment(
        cls,
        *,
        project_paths: ProjectConfigPaths,
        runtime_root: Path,
        explicit_work_id: str | None = None,
    ) -> ChildEnvContext:
        resolved_project_root = project_paths.project_root.resolve()
        resolved_runtime_root = runtime_root.resolve()
        normalized_explicit_work_id = (explicit_work_id or "").strip() or None
        context_config = load_context_config(resolved_project_root) or ContextConfig()
        resolved = ResolvedContext.from_environment(
            explicit_work_id=normalized_explicit_work_id,
            explicit_project_root=resolved_project_root,
            explicit_runtime_root=resolved_runtime_root,
            backend=IndexedContextBackend(),
            context_config=context_config,
        )
        return cls(resolved=resolved)

    @property
    def parent_spawn_id(self) -> str | None:
        return str(self.resolved.spawn_id) if self.resolved.spawn_id else None

    @property
    def project_root(self) -> Path:
        assert self.resolved.project_root is not None
        return self.resolved.project_root

    @property
    def runtime_root(self) -> Path:
        assert self.resolved.runtime_root is not None
        return self.resolved.runtime_root

    @property
    def parent_chat_id(self) -> str | None:
        return self.resolved.chat_id.strip() or None

    @property
    def parent_depth(self) -> int:
        return self.resolved.depth

    @property
    def work_id(self) -> str | None:
        return self.resolved.work_id

    @property
    def work_dir(self) -> Path | None:
        if self.resolved.work_id is None:
            return None
        return self.resolved.work_dir

    @property
    def context_dirs(self) -> tuple[tuple[str, Path], ...]:
        return self.resolved.context_dirs

    def child_context(
        self,
        *,
        child_spawn_id: str | None = None,
        increment_depth: bool = True,
    ) -> dict[str, str]:
        work_dir = self.resolved.work_dir
        if self.resolved.work_id is None and child_spawn_id is not None:
            work_dir = resolve_ambient_work_dir(
                self.project_root,
                child_spawn_id,
                runtime_root=self.runtime_root,
            )
        elif self.resolved.work_id is None:
            work_dir = None

        ctx = replace(self.resolved, work_dir=work_dir)
        overrides = ctx.child_env_overrides(
            increment_depth=increment_depth,
            child_spawn_id=child_spawn_id,
        )
        validate_child_env_keys(overrides)
        return overrides


@dataclass(frozen=True)
class LaunchContext:
    request: SpawnRequest
    runtime: LaunchRuntime
    # Compatibility alias for project/config operations only.
    project_root: Path
    # Legacy alias for requested task cwd (or control root when unset).
    execution_cwd: Path
    control_root: Path
    task_cwd: Path | None
    runtime_root: Path
    work_id: str | None
    binding: ResolvedLaunchBinding
    harness: SubprocessHarness
    resolved_request: SpawnRequest
    projected_content: ProjectedContent | None = None
    seed_harness_session_id: str | None = None
    seed_harness_session_args: tuple[str, ...] = ()
    # Adapter input transformations surface here instead of silently mutating.
    warnings: tuple[CompositionWarning, ...] = ()
    model_selection: ModelSelectionContext | None = None
    user_settings: tuple[UserSettings, ...] = ()
    # The cache lifetime Meridian set for this launch, as the child's environment carries it.
    cache_env: Mapping[str, str] = field(default_factory=dict[str, str])

    def enforcement_report(self) -> EnforcementReport:

        return get_launch_ports(self.harness.id).projections.permission_report(self.binding.spec)


@dataclass(frozen=True)
class PreparedLaunchSurface:
    request: SpawnRequest
    harness: SubprocessHarness
    composition_warnings: tuple[CompositionWarning, ...]
    content: PreparedLaunchContent
    runtime_seeds: PreparedLaunchRuntimeSeeds
    profile_tool_rules: tuple[ToolRule, ...]
    spawn_access: SpawnAccess
    # The profile's `standing-context`; true without a profile.
    standing_context: bool
    model_selection: ModelSelectionContext | None
    # The last sync installed agents natively into this harness: its own agent tool stays usable.
    native_agent_copy: bool
    alias_catalog: dict[str, AliasEntry] | None = None
    # Original launch request preserved for LaunchContext.request compatibility.
    # `request` carries the resolved request used by bind.
    launch_request: SpawnRequest | None = None

    @property
    def prompt_payload(self) -> PreparedPromptPayload:
        return self.content.prompt_payload

    @property
    def loaded_references(self) -> tuple[ReferenceItem, ...]:
        return self.content.loaded_references

    @property
    def projected_content(self) -> ProjectedContent | None:
        return self.content.projected_content

    @property
    def seed_harness_session_id(self) -> str | None:
        return self.runtime_seeds.seed_harness_session_id

    @property
    def seed_session_args(self) -> tuple[str, ...]:
        return self.runtime_seeds.seed_session_args


@dataclass(frozen=True)
class MaterializedLaunchArtifacts:
    """Shared launch materialization below policy resolution."""

    run_params: SpawnParams
    spec: ResolvedLaunchSpec
    warnings: tuple[CompositionWarning, ...] = ()


@dataclass(frozen=True)
class RuntimeBindings:
    """Runtime-only values for the bind phase."""

    launch: LaunchPaths
    runtime_work_id: str | None = None
    chat_id: str | None = None
    precreated: PrecreatedSession | None = None
    plan_overrides: dict[str, str] = field(default_factory=lambda: {})
    dry_run: bool = False

    @property
    def spawn_id(self) -> str:
        return str(self.launch.spawn_id)


@dataclass(frozen=True)
class PreparedPolicySurface:
    """Shared policy boundary plus stable launch-surface inputs."""

    project_paths: ProjectConfigPaths
    runtime_root: Path
    resolved_policy: ResolvedLaunchPolicy


@dataclass(frozen=True)
class ResolvedContinuation:
    """Harness continuation/fork state after capability checks."""

    harness_session_id: str | None
    continue_fork: bool
    warning: str | None = None


@dataclass(frozen=True)
class TaskContextInputs:
    """Resolved user-turn context fields for launch content composition."""

    reference_items: tuple[ReferenceItem, ...]
    prior_output: str


def _config_overrides(config: MeridianConfig | None, *, primary: bool) -> RuntimeOverrides:
    """The config layer: a primary takes the ``[primary]`` table, a spawn only the rearm budget.

    ``primary.agent`` comes through ``SurfacePolicyInput.default_agent``, with the packages'.
    """

    if config is None:
        return RuntimeOverrides()
    if not primary:
        return RuntimeOverrides(resident_rearm_budget=config.resident_rearm_budget)
    return RuntimeOverrides(
        effort=config.primary.effort,
        sandbox=config.primary.sandbox,
        approval=config.primary.approval,
        autocompact=config.primary.autocompact,
        autocompact_pct=config.primary.autocompact_pct,
        timeout=config.primary.timeout,
        resident_rearm_budget=config.resident_rearm_budget,
    )


def resolve_task_context_inputs(
    *,
    context_refs: tuple[ContextRef, ...],
    reference_files: tuple[str, ...],
    reference_copies: dict[str, dict[str, str]] | None = None,
    authority_root: Path,
    reference_anchor: Path,
) -> TaskContextInputs:

    resolved_authority_root = authority_root.expanduser().resolve()
    resolved_reference_anchor = reference_anchor.expanduser().resolve()

    loaded_references = load_reference_items(
        reference_files,
        reference_anchor=resolved_reference_anchor,
        kb_dir=resolve_kb_dir(resolved_authority_root),
        reference_copies=reference_copies,
    )
    return TaskContextInputs(
        reference_items=loaded_references,
        prior_output=render_context_refs(context_refs),
    )


def _build_composition_warnings(
    *,
    request_warning: str | None,
    policy_warnings: tuple[CompositionWarning, ...] = (),
    missing_skills_warning: str | None,
    continuation_warning: str | None,
) -> tuple[CompositionWarning, ...]:
    warnings: list[CompositionWarning] = []
    for code, message in (("request_warning", request_warning),):
        normalized = (message or "").strip()
        if not normalized:
            continue
        warnings.append(CompositionWarning(code=code, message=normalized))
    warnings.extend(policy_warnings)
    for code, message in (
        ("missing_skills", missing_skills_warning),
        ("continuation_warning", continuation_warning),
    ):
        normalized = (message or "").strip()
        if not normalized:
            continue
        warnings.append(CompositionWarning(code=code, message=normalized))
    return tuple(warnings)


_INLINE_FILE_REFS_WARNING_THRESHOLD = 5

_INLINE_FILE_REFS_WARNING_MESSAGE = (
    "Many file refs will be inlined and may drain context; "
    "prefer folder refs or a design/context artifact."
)
# Launch task-cwd sources no store can recompute: this run's `--task-dir`, a pin its
# launcher passed on, or the caller's directory outside the project. The checkout
# belongs to this execution, so bind pins it in the spawn scope that every later
# link publish reads. Anything else — the item's checkout, the project root — is
# recomputed from the work store, so it is never pinned and follows `work task-dir`.
_PINNED_TASK_DIR_SOURCES = frozenset({"explicit-task-dir", "inherited-task-dir", "ambient-cwd"})


def _build_inline_file_refs_warning(content: PreparedLaunchContent) -> CompositionWarning | None:
    reference_items = content.loaded_references
    if not reference_items:
        return None

    reference_routing = (
        content.projected_content.reference_routing
        if content.projected_content is not None
        else build_reference_routing(reference_items)
    )
    contributions = build_inline_file_contributions(
        reference_items, reference_routing, exclude_warning_only=True
    )
    if len(contributions) < _INLINE_FILE_REFS_WARNING_THRESHOLD:
        return None

    return CompositionWarning(
        code="inline_file_refs_context_risk",
        message=_INLINE_FILE_REFS_WARNING_MESSAGE,
        detail={
            "inline_file_reference_count": str(len(contributions)),
            "total_inline_file_bytes": str(
                sum(contribution.byte_count for contribution in contributions)
            ),
        },
    )


def prepare_prompt_payload(
    *,
    adhoc_agent_payload: str = "",
    projected_content: ProjectedContent | None = None,
    appended_system_prompt: str | None = None,
    user_turn_content: str | None = None,
) -> PreparedPromptPayload:

    projected_system_prompt = (
        projected_content.system_prompt.strip() if projected_content is not None else ""
    )
    projected_user_turn = (
        projected_content.user_turn_content.strip() if projected_content is not None else ""
    )
    normalized_system_prompt = (
        projected_system_prompt or (appended_system_prompt or "").strip() or None
    )
    normalized_user_turn = projected_user_turn or (user_turn_content or "").strip() or None
    return PreparedPromptPayload(
        adhoc_agent_payload=adhoc_agent_payload.strip(),
        appended_system_prompt=normalized_system_prompt,
        user_turn_content=normalized_user_turn,
    )


def _request_prompt_payload(prompt_payload: PreparedPromptPayload) -> RequestPromptPayload:

    return RequestPromptPayload(
        adhoc_agent_payload=prompt_payload.adhoc_agent_payload,
        appended_system_prompt=prompt_payload.appended_system_prompt,
        user_turn_content=prompt_payload.user_turn_content,
    )


def materialize_launch_artifacts(
    *,
    harness: SubprocessHarness,
    prompt: str,
    model: str | None,
    effort: str | None,
    autocompact: int | None,
    autocompact_pct: int | None,
    skills: tuple[str, ...],
    agent: str | None,
    prompt_payload: PreparedPromptPayload,
    extra_args: tuple[str, ...] = (),
    control_root: str | None = None,
    task_cwd: str | None = None,
    projected_roots: tuple[Path, ...] = (),
    workspace_roots: tuple[Path, ...] = (),
    interactive: bool = False,
    continue_harness_session_id: str | None = None,
    continue_fork: bool = False,
    model_override_explicit: bool = False,
    reference_items: tuple[ReferenceItem, ...] = (),
    permission_policy: PermissionPolicy,
    native_config: NativeConfig,
    pi_harness_profile: PiHarnessProfileConfig | None = None,
) -> MaterializedLaunchArtifacts:

    run_params = SpawnParams(
        prompt=prompt,
        model=ModelId(model) if model else None,
        model_override_explicit=model_override_explicit,
        effort=effort,
        autocompact=autocompact,
        autocompact_pct=autocompact_pct,
        skills=skills,
        agent=agent,
        adhoc_agent_payload=prompt_payload.adhoc_agent_payload,
        extra_args=extra_args,
        control_root=control_root,
        task_cwd=task_cwd,
        projected_roots=projected_roots,
        workspace_roots=workspace_roots,
        interactive=interactive,
        continue_harness_session_id=continue_harness_session_id,
        continue_fork=continue_fork,
        appended_system_prompt=prompt_payload.appended_system_prompt,
        reference_items=reference_items,
        user_turn_content=prompt_payload.user_turn_content,
        pi_harness_profile=pi_harness_profile,
    )
    spec = resolve_launch_spec_stage(
        adapter=harness,
        run_inputs=run_params,
        permission_policy=permission_policy,
        native_config=native_config,
    )
    return MaterializedLaunchArtifacts(
        run_params=run_params,
        spec=spec,
        warnings=harness.launch_spec_warnings(spec),
    )


def _resolve_deny_headless_harnesses(
    runtime: LaunchRuntime,
    project_paths: ProjectConfigPaths,
) -> tuple[str, ...]:
    if runtime.config_snapshot:
        try:
            return tuple(
                MeridianConfig.model_validate(runtime.config_snapshot).deny_headless_harnesses
            )
        except Exception:
            pass
    return tuple(load_config(project_paths.project_root).deny_headless_harnesses)


def _enforce_headless_harness_policy(
    *,
    request: SpawnRequest,
    harness: SubprocessHarness,
    runtime: LaunchRuntime,
    project_paths: ProjectConfigPaths,
    mars_agents: MarsAgentInventory | None,
) -> None:
    """Reject denied headless harnesses before a spawn can be persisted.

    ``mars_agents``: the launch's inventory, for the native-copy hint; None where the launch
    holds none (a persisted worker request), which gets the ``-m`` hint.
    """

    if (
        runtime.composition_surface != LaunchCompositionSurface.SPAWN_PREPARE
        or harness.id.value not in _resolve_deny_headless_harnesses(runtime, project_paths)
    ):
        return

    parent_harness = os.getenv("_MERIDIAN_HARNESS", "")
    if (
        parent_harness == harness.id.value
        and mars_agents is not None
        and any(
            entry.name == request.agent and harness.id.value in entry.native_harnesses
            for entry in mars_agents.agents
        )
    ):
        agent_hint = (
            f' Use your native Agent(subagent_type="{request.agent}") tool to delegate instead.'
        )
    else:
        agent_hint = (
            " Use a different model with '-m <model>' to route to an allowed harness,"
            " or override with '--harness <harness>'."
        )
    raise ValueError(
        f"Headless spawns on the '{harness.id.value}' harness are denied by "
        f"'[spawn] deny_headless_harnesses' in meridian.toml."
        f"{agent_hint}"
    )


def _missing_continue_session_error(source_ref: str | None) -> str:
    normalized_source = (source_ref or "").strip()
    return (
        f"{normalized_source or 'Source reference'} has no verified native session; "
        "cannot continue/fork."
    )


def _collect_git_context_clone_roots(resolved: ResolvedContextPaths) -> tuple[Path, ...]:
    return tuple(
        resolve_clone_path(c.remote.strip())
        for c in resolved.contexts
        if c.source == ContextSourceType.GIT and c.remote and c.remote.strip()
    )


def _collect_context_projection_roots(resolved: ResolvedContextPaths) -> tuple[Path, ...]:
    builtins = (
        ("work", resolved.work_root),
        ("work_archive", resolved.work_archive),
        ("kb", resolved.kb_root),
    )
    candidates: list[tuple[str, Path]] = [
        (name, path) for name, path in builtins if path is not None
    ]
    candidates.extend((name, path) for name, (path, _source) in resolved.extra.items())

    # Context directories such as work_archive may not exist yet; skip missing paths without
    # warning.
    roots: list[Path] = []
    for name, path in candidates:
        if path.exists():
            roots.append(path)
        else:
            logger.debug(
                "context_projection_root_skipped_missing",
                context_root=name,
                path=path.as_posix(),
            )

    return tuple(roots)


def _ambient_ref_roots() -> tuple[Path, ...]:
    """Shared reference-repo cache (``~/.meridian/ref``), projected when present."""
    from meridian.lib.state.user_paths import get_user_home

    ref_dir = get_user_home() / "ref"
    try:
        if not ref_dir.is_dir():
            return ()
        resolved = ref_dir.resolve()
    except OSError:
        return ()
    return (resolved,) if resolved.is_dir() else ()


def _dedupe_roots_in_order(roots: tuple[Path, ...]) -> tuple[Path, ...]:

    deduped: list[Path] = []
    seen: set[str] = set()
    for root in roots:
        key = os.path.normcase(str(root))
        if key in seen:
            continue
        seen.add(key)
        deduped.append(root)
    return tuple(deduped)


def _is_task_cwd_covered_by_projection(
    *,
    task_cwd: Path,
    control_root: Path,
    projected_roots: tuple[Path, ...],
) -> bool:
    if path_within(task_cwd, control_root):
        return True
    return any(path_within(task_cwd, root) for root in projected_roots)


_KNOWN_MODEL_FAMILIES: dict[str, str] = {
    "gpt-5": "gpt-5",
    "gpt-5.3": "gpt-5.3",
    "gpt-5.4": "gpt-5.4",
    "gpt-5.5": "gpt-5.5",
    "gpt-55": "gpt-5.5",
    "gpt-5-mini": "gpt-5-mini",
    "gpt-5.3-mini": "gpt-5.3-mini",
    "gpt-5.4-mini": "gpt-5.4-mini",
    "gpt-4o": "gpt-4o",
    "gpt-4o-mini": "gpt-4o-mini",
    "claude-opus": "claude-opus",
    "claude-sonnet": "claude-sonnet",
    "claude-haiku": "claude-haiku",
    "codex": "codex",
    "codex-mini": "codex-mini",
    "o3": "openai-o",
    "o4-mini": "openai-o",
}


def normalize_usage_model_family(model: str | None) -> str:

    normalized = (model or "").strip().lower()
    if not normalized:
        return "other"

    normalized = "-".join(part for part in normalized.replace("_", "-").split("-") if part)
    if not normalized:
        return "other"

    parts = normalized.split("-")
    for end in range(len(parts), 0, -1):
        candidate = "-".join(parts[:end])
        if candidate in _KNOWN_MODEL_FAMILIES:
            return _KNOWN_MODEL_FAMILIES[candidate]

    if "codex" in parts:
        return "codex"
    if parts[0].startswith("o") and any(char.isdigit() for char in parts[0]):
        return "openai-o"
    return "other"


def normalize_explicit_work_id(
    *,
    request_work_id_hint: str | None = None,
    runtime_work_id: str | None = None,
) -> str | None:
    return (runtime_work_id or "").strip() or (request_work_id_hint or "").strip() or None


def _suppresses_ambient_work(request: SpawnRequest) -> bool:
    return is_exact_continue_session(request.session)


def build_child_runtime_env_overrides(
    *,
    project_paths: ProjectConfigPaths,
    runtime_root: Path,
    child_spawn_id: str,
    work_id: str | None = None,
    increment_depth: bool = True,
    additional_overrides: Mapping[str, str] | None = None,
) -> dict[str, str]:

    runtime_ctx = ChildEnvContext.from_environment(
        project_paths=project_paths,
        runtime_root=runtime_root,
        explicit_work_id=work_id,
    )
    runtime_overrides = runtime_ctx.child_context(
        child_spawn_id=child_spawn_id,
        increment_depth=increment_depth,
    )
    if additional_overrides:
        runtime_overrides.update(additional_overrides)
        validate_child_env_keys(runtime_overrides)
    return runtime_overrides


def _project_content_at_bind(
    *,
    composed_prompt: str,
    prompt_payload: PreparedPromptPayload,
    projected_content: ProjectedContent | None,
    composed_content: ComposedLaunchContent | None,
    harness: SubprocessHarness,
    project_root: Path,
    control_root: Path,
    task_link: Path | None,
    work_link: Path | None,
    chat_id: str | None,
    launch_facts: str,
    offer: SpawnOffer | None,
    standing_context: bool,
    primary_prompt_is_synthetic: bool = False,
    projection_context: ContentProjectionContext | None = None,
) -> tuple[str, PreparedPromptPayload, ProjectedContent | None]:
    if composed_content is None:
        existing_user_turn = (prompt_payload.user_turn_content or "").strip()
        user_turn = existing_user_turn
        updated_payload = prompt_payload
        if launch_facts and existing_user_turn:
            user_turn = join_content_blocks(launch_facts, existing_user_turn)
            updated_payload = replace(updated_payload, user_turn_content=user_turn)
        return (user_turn or composed_prompt), updated_payload, projected_content

    prompt_policy = harness.run_prompt_policy()
    capabilities = build_capabilities_prompt(
        offer=offer,
        project_root=project_root,
        control_root=control_root,
        task_link=task_link,
        work_link=work_link,
        chat_id=chat_id,
        standing_context=standing_context,
        policy=prompt_policy,
    )
    refreshed_guidance = replace_capabilities_block(
        composed_content.guidance_blocks,
        new_content=capabilities,
    )
    refreshed_content = replace(composed_content, guidance_blocks=refreshed_guidance)
    updated_projected = harness.project_content(refreshed_content, context=projection_context)
    if launch_facts and updated_projected.user_turn_content.strip():
        updated_projected = replace(
            updated_projected,
            user_turn_content=join_content_blocks(
                launch_facts, updated_projected.user_turn_content
            ),
        )
    updated_payload = prepare_prompt_payload(
        adhoc_agent_payload=prompt_payload.adhoc_agent_payload,
        projected_content=updated_projected,
    )
    if primary_prompt_is_synthetic:
        updated_payload = replace(updated_payload, user_turn_content=None)

    refreshed_prompt = (
        updated_projected.user_turn_content.strip() or refreshed_content.user_task_prompt
    )
    return refreshed_prompt, updated_payload, updated_projected


def _resolve_session_continuation(
    *,
    request: SpawnRequest,
    harness: SubprocessHarness,
) -> ResolvedContinuation:
    requested_harness_session_id = (
        request.session.requested_harness_session_id or ""
    ).strip() or None
    requested_continue_fork = request.session.continue_fork
    requested_harness = (request.session.continue_harness or "").strip()
    if request.session.continue_source_tracked and requested_harness_session_id is None:
        raise ValueError(_missing_continue_session_error(request.session.continue_source_ref))

    if not requested_harness_session_id:
        return ResolvedContinuation(harness_session_id=None, continue_fork=False)
    if requested_harness and requested_harness != str(harness.id):
        chat_ref = (
            request.session.continue_chat_id
            or request.session.continue_source_ref
            or "the source chat"
        )
        raise ValueError(cross_harness_continue_error(chat_ref, requested_harness, str(harness.id)))
    if not harness.capabilities.supports_session_resume:
        raise ValueError(f"{harness.id} cannot resume sessions")
    if requested_continue_fork and not harness.capabilities.supports_session_fork:
        raise ValueError(
            f"{harness.id} cannot fork sessions; use --continue with the source chat "
            "or start fresh."
        )
    return ResolvedContinuation(
        harness_session_id=requested_harness_session_id,
        continue_fork=requested_continue_fork,
    )


def compile_prepared_policy_surface(
    *,
    request: SpawnRequest,
    runtime: LaunchRuntime,
    project_root: Path,
    harness_registry: HarnessRegistry,
    catalog: CatalogSession,
    default_agent: Callable[[], DefaultAgent],
    mars_agents: MarsAgentInventory | None,
    dry_run: bool = False,
) -> PreparedPolicySurface:
    """``mars_agents``: the launch's one ``mars agents list``, None when Mars cannot answer."""

    requested_task_cwd = runtime.resolved_requested_task_cwd or runtime.resolved_control_root
    project_paths = ProjectConfigPaths(
        project_root=project_root.expanduser().resolve(),
        execution_cwd=Path(requested_task_cwd).expanduser().resolve(),
    )
    config = (
        MeridianConfig.model_validate(runtime.config_snapshot)
        if runtime.config_snapshot
        else load_config(project_paths.project_root)
    )
    cli_overrides = RuntimeOverrides(
        model=(request.model or "").strip() or None,
        harness=(request.harness or "").strip() or None,
        agent=(request.agent or "").strip() or None,
        effort=request.execution_policy.effort,
        sandbox=request.execution_policy.sandbox,
        approval=request.execution_policy.approval,
        autocompact=request.execution_policy.autocompact,
        autocompact_pct=request.execution_policy.autocompact_pct,
        timeout=request.execution_policy.timeout,
        resident_rearm_budget=request.execution_policy.resident_rearm_budget,
    )
    env_overrides = (
        runtime.resolved_runtime_overrides
        if runtime.has_runtime_override_snapshot
        else RuntimeOverrides.from_env()
    )
    config_overrides = _config_overrides(
        config, primary=runtime.composition_surface == LaunchCompositionSurface.PRIMARY
    )

    try:
        resolved_policy = resolve_launch_policy(
            SurfacePolicyInput(
                surface=runtime.composition_surface,
                catalog=catalog,
                layers=(cli_overrides, env_overrides),
                inherited_overrides=request.inherited_overrides,
                config_overrides=config_overrides,
                config=config,
                harness_registry=harness_registry,
                default_agent=default_agent,
                models_readonly=dry_run,
                requested_skills=request.skills,
                network_overrides=request.network_overrides,
                policy_snapshot=request.launch_policy_snapshot,
                continuation=request.session
                if is_exact_continue_session(request.session)
                else None,
                spawner_model=(
                    request.spawner_model
                    if runtime.composition_surface == LaunchCompositionSurface.SPAWN_PREPARE
                    and not is_exact_continue_session(request.session)
                    and not request.session.continue_fork
                    else None
                ),
                agent_opt_out=request.agent_opt_out,
            )
        )
    except FileNotFoundError as exc:
        # A failed sync is the likely reason the agent is missing, and no launch follows to warn.
        if mars_agents is None or mars_agents.sync_error is None:
            raise
        raise FileNotFoundError(f"{exc}\n{mars_agents.sync_error}") from exc

    return PreparedPolicySurface(
        project_paths=project_paths,
        runtime_root=Path(runtime.runtime_root).expanduser().resolve(),
        resolved_policy=resolved_policy,
    )


def _build_shared_composition(
    *,
    policy: ResolvedLaunchPolicy,
    has_agent: bool,
    kind: SpawnKind,
    offer: SpawnOffer | None,
    lead: bool,
    inbox_line: str | None = None,
) -> tuple[CompositionBlock, ...]:
    prompt_policy = policy.adapter.run_prompt_policy()
    network = policy.execution_policy.network
    assert network is not None
    return build_guidance_blocks(
        has_agent=has_agent,
        offer=offer,
        lead=lead,
        loaded_skills=frozenset(
            skill.name for skill in policy.resolved_skills.loaded_skills if skill.content.strip()
        ),
        kind=kind,
        policy=prompt_policy,
        harness_guidance=policy.adapter.shell_network_guidance(
            sandbox=policy.execution_policy.sandbox,
            network=network,
            native_config=policy.execution_policy.native_config,
        ),
        inbox_line=inbox_line,
    )


def _goal_block(request: SpawnRequest) -> CompositionBlock | None:

    instruction = build_goal_instruction(request.goal)
    if not instruction:
        return None
    return CompositionBlock("goal-contract", GuidancePhase.GUIDANCE, 2, instruction)


def _resolve_spawn_prepare_projection(
    *,
    request: SpawnRequest,
    project_paths: ProjectConfigPaths,
    policy: ResolvedLaunchPolicy,
    guidance_blocks: tuple[CompositionBlock, ...],
) -> PreparedLaunchContent:

    profile = policy.profile
    harness = policy.adapter
    resolved_skills = policy.resolved_skills

    task_ctx = resolve_task_context_inputs(
        context_refs=request.context_refs,
        reference_files=request.reference_files,
        reference_copies=request.reference_copies,
        authority_root=project_paths.project_root,
        reference_anchor=project_paths.execution_cwd,
    )

    resolved_template_variables = resolve_template_variables(request.template_vars)
    cleaned_user_prompt = substitute_template_variables(
        strip_stale_report_paths(request.prompt),
        resolved_template_variables,
    )

    supplemental_documents = compose_skill_prompt_documents(
        resolved_skills.loaded_skills, policy.skill_delivery
    )

    agent_profile_body = ""
    if (
        profile is not None
        and profile.body.strip()
        and not harness.capabilities.native_agent_carries_body
    ):
        rendered_agent_body = substitute_template_variables(
            profile.body.strip(),
            resolved_template_variables,
        )
        agent_profile_body = f"# Agent Profile\n\n{rendered_agent_body}"

    # A spawn always has a user turn, so its completion contract travels with the
    # task and spawns with different goals share the cached prefix.
    task_contract = build_goal_instruction(request.goal)

    composed = ComposedLaunchContent(
        supplemental_documents=supplemental_documents,
        available_skills=policy.bundle_available_skills,
        agent_profile_body=agent_profile_body,
        report_instruction=build_report_instruction(),
        guidance_blocks=guidance_blocks,
        append_instructions=render_append_instructions_block(
            policy.append_instructions,
            model=policy.model,
        ),
        launch_preamble=build_spawn_preamble(),
        passthrough_system_fragments=(),
        user_task_prompt=join_content_blocks(task_contract, cleaned_user_prompt),
        reference_items=task_ctx.reference_items,
        prior_output=task_ctx.prior_output,
    )

    return PreparedLaunchContent(
        final_prompt=composed.user_task_prompt,
        loaded_references=composed.reference_items,
        prompt_payload=PreparedPromptPayload(user_turn_content=composed.user_task_prompt),
        composed_content=composed,
    )


def _resolve_primary_projection(
    *,
    request: SpawnRequest,
    project_paths: ProjectConfigPaths,
    policy: ResolvedLaunchPolicy,
    guidance_blocks: tuple[CompositionBlock, ...],
    session_mode: str,
    resolved_continue_harness_session_id: str | None,
) -> tuple[PreparedLaunchContent, tuple[str, ...], str | None, tuple[str, ...]]:
    profile = policy.profile
    harness = policy.adapter
    resolved_skills = policy.resolved_skills

    # A primary goal must not create a user turn, including on resume.
    if (goal_block := _goal_block(request)) is not None:
        guidance_blocks = (goal_block, *guidance_blocks)

    seed = harness.seed_session(
        is_resume=session_mode == "resume",
        harness_session_id=resolved_continue_harness_session_id or "",
        passthrough_args=request.extra_args,
    )
    seeded_passthrough_args = (*request.extra_args, *seed.session_args)
    passthrough_args, passthrough_prompt_fragments = normalize_system_prompt_passthrough_args(
        seeded_passthrough_args
    )
    passthrough_system_fragments = tuple(
        frag.strip() for frag in passthrough_prompt_fragments if frag.strip()
    )

    supplemental_documents = (
        *compose_skill_prompt_documents(resolved_skills.loaded_skills, policy.skill_delivery),
        *request.supplemental_prompt_documents,
    )
    agent_profile_body = ""
    if (
        profile is not None
        and profile.body.strip()
        and not harness.capabilities.native_agent_carries_body
    ):
        agent_profile_body = profile.body.strip()

    task_ctx = resolve_task_context_inputs(
        context_refs=request.context_refs,
        reference_files=request.reference_files,
        reference_copies=request.reference_copies,
        authority_root=project_paths.project_root,
        reference_anchor=project_paths.execution_cwd,
    )

    composed = ComposedLaunchContent(
        supplemental_documents=supplemental_documents,
        available_skills=policy.bundle_available_skills,
        agent_profile_body=agent_profile_body,
        report_instruction="",
        guidance_blocks=guidance_blocks,
        append_instructions=render_append_instructions_block(
            policy.append_instructions,
            model=policy.model,
        ),
        launch_preamble=build_primary_preamble(),
        passthrough_system_fragments=passthrough_system_fragments,
        user_task_prompt=request.prompt,
        reference_items=task_ctx.reference_items,
        prior_output=task_ctx.prior_output,
    )

    projected = harness.project_content(
        composed,
    )

    prompt_payload = prepare_prompt_payload(projected_content=projected)
    if request.primary_prompt_is_synthetic:
        prompt_payload = replace(prompt_payload, user_turn_content=None)

    return (
        PreparedLaunchContent(
            final_prompt=projected.user_turn_content.strip() or request.prompt,
            loaded_references=task_ctx.reference_items,
            prompt_payload=prompt_payload,
            projected_content=projected,
            composed_content=composed,
        ),
        passthrough_args,
        seed.session_id or resolved_continue_harness_session_id,
        seed.session_args,
    )


def _prepare_primary_surface(
    *,
    request: SpawnRequest,
    project_paths: ProjectConfigPaths,
    policy: ResolvedLaunchPolicy,
    guidance_blocks: tuple[CompositionBlock, ...],
    session_mode: str,
) -> tuple[
    PreparedLaunchContent,
    tuple[str, ...],
    str | None,
    tuple[str, ...],
    ResolvedContinuation,
]:
    if (
        is_exact_continue_session(request.session)
        and policy.model
        and not policy.adapter.capabilities.supports_named_primary_resume
    ):
        raise ValueError(
            f"Harness '{policy.harness}' cannot preserve a named model on primary continuation. "
            "The conversation and recorded selection were not changed."
        )
    continuation = _resolve_session_continuation(request=request, harness=policy.adapter)
    (
        content,
        final_passthrough_args,
        seed_harness_session_id,
        seed_session_args,
    ) = _resolve_primary_projection(
        request=request,
        project_paths=project_paths,
        policy=policy,
        guidance_blocks=guidance_blocks,
        session_mode=session_mode,
        resolved_continue_harness_session_id=continuation.harness_session_id,
    )
    return (
        content,
        final_passthrough_args,
        seed_harness_session_id,
        seed_session_args,
        continuation,
    )


def prepare_launch_surface(
    *,
    request: SpawnRequest,
    runtime: LaunchRuntime,
    prepared_policy: PreparedPolicySurface,
    mars_agents: MarsAgentInventory | None,
) -> PreparedLaunchSurface:
    """``mars_agents``: the launch's one ``mars agents list``, None when Mars cannot answer."""

    project_paths = prepared_policy.project_paths
    policies = prepared_policy.resolved_policy
    effective_agent_opt_out = request.agent_opt_out or policies.agent_opt_out
    if effective_agent_opt_out:
        policies = replace(
            policies,
            profile=None,
            routing=replace(policies.routing, agent=None),
        )
    profile = policies.profile
    if effective_agent_opt_out:
        resolved_agent_name = None
    elif profile is not None:
        resolved_agent_name = profile.name
    else:
        resolved_agent_name = policies.routing.agent or request.agent
    using_policy_snapshot = request.launch_policy_snapshot is not None
    execution_policy = policies.execution_policy
    model_selection = policies.model_selection
    harness = policies.adapter
    resolved_skills = policies.resolved_skills

    content = PreparedLaunchContent(final_prompt=request.prompt)
    final_passthrough_args = request.extra_args
    continuation = ResolvedContinuation(harness_session_id=None, continue_fork=False)
    seed_harness_session_id: str | None = None
    seed_session_args: tuple[str, ...] = ()
    kind: SpawnKind = (
        "primary" if runtime.composition_surface == LaunchCompositionSurface.PRIMARY else "child"
    )
    spawn_access = resolve_spawn_access(
        profile,
        agent=policies.routing.agent,
        kind=kind,
        builtin_agents=load_config_for_launch(
            config_snapshot=runtime.config_snapshot, project_root=project_paths.project_root
        ).builtin_agents,
        bundle_subagents=policies.bundle_subagents,
    )
    session_mode = ((request.session.primary_session_mode or "fresh").strip().lower()) or "fresh"
    guidance_blocks = ()
    if runtime.composition_surface != LaunchCompositionSurface.DIRECT:
        guidance_blocks = _build_shared_composition(
            policy=policies,
            has_agent=bool(resolved_agent_name),
            kind=kind,
            offer=spawn_access.offer,
            # A root launch is the session the user steers, whatever its profile says.
            lead=kind == "primary" or spawn_access.primary,
            # Fresh launch only, so every continue recomposes the same bytes.
            inbox_line=launch_line(Path(runtime.runtime_root), datetime.now(UTC))
            if kind == "primary" and session_mode == "fresh"
            else None,
        )
    if runtime.composition_surface == LaunchCompositionSurface.SPAWN_PREPARE:
        content = _resolve_spawn_prepare_projection(
            request=request,
            project_paths=project_paths,
            policy=policies,
            guidance_blocks=guidance_blocks,
        )
        continuation = _resolve_session_continuation(request=request, harness=harness)
        seed_harness_session_id = continuation.harness_session_id
    elif runtime.composition_surface == LaunchCompositionSurface.PRIMARY:
        (
            content,
            final_passthrough_args,
            seed_harness_session_id,
            seed_session_args,
            continuation,
        ) = _prepare_primary_surface(
            request=request,
            project_paths=project_paths,
            policy=policies,
            guidance_blocks=guidance_blocks,
            session_mode=session_mode,
        )

    missing_skills_warning = (
        format_missing_skills_warning(
            resolved_skills.missing_skills, project=project_paths.project_root
        )
        if resolved_skills.missing_skills
        else None
    )
    composition_warnings = _build_composition_warnings(
        request_warning=request.warning,
        policy_warnings=policies.warnings,
        missing_skills_warning=missing_skills_warning,
        continuation_warning=continuation.warning,
    )
    for reference in content.loaded_references:
        if reference.copy_warning and reference.copy_warning not in (request.warning or ""):
            composition_warnings = (
                *composition_warnings,
                CompositionWarning(code="carried_reference", message=reference.copy_warning),
            )
    inline_file_refs_warning = _build_inline_file_refs_warning(content)
    if inline_file_refs_warning is not None:
        composition_warnings = (*composition_warnings, inline_file_refs_warning)
    if mars_agents is not None and mars_agents.sync_error is not None:
        composition_warnings = (
            *composition_warnings,
            CompositionWarning(code="mars_sync_failed", message=mars_agents.sync_error),
        )
    if mars_agents is not None:
        composition_warnings = (
            *composition_warnings,
            *(
                CompositionWarning(code="mars_sync_left_out", message=message)
                for message in mars_agents.sync_left_out
            ),
        )
    warning = summarize_composition_warnings(composition_warnings)

    agent_metadata = dict(request.agent_metadata)
    if effective_agent_opt_out:
        for metadata_key in (
            "session_agent",
            "session_agent_description",
            "session_agent_profile_body",
            "session_agent_path",
        ):
            agent_metadata.pop(metadata_key, None)
    model_selection_update: dict[str, str | None] = {
        "model_selection_requested_token": None,
        "model_selection_canonical_id": None,
        "model_selection_harness_provenance": None,
    }
    if model_selection is not None:
        model_selection_update = {
            "model_selection_requested_token": model_selection.requested_token,
            "model_selection_canonical_id": model_selection.canonical_model_id,
            "model_selection_provider_constraint": model_selection.provider_constraint,
            "model_selection_harness_provenance": model_selection.harness_provenance,
        }
    session_agent_path = resolve_profile_path(profile)
    if resolved_agent_name is not None:
        agent_metadata["session_agent"] = resolved_agent_name
    if profile is not None and profile.description.strip():
        agent_metadata["session_agent_description"] = profile.description.strip()
    if profile is not None and profile.body.strip():
        agent_metadata["session_agent_profile_body"] = profile.body
    if session_agent_path:
        agent_metadata["session_agent_path"] = session_agent_path
    adhoc_agent_payload = ""
    if profile is not None and harness.capabilities.native_agent_carries_body:
        adhoc_agent_payload = harness.build_adhoc_agent_payload(
            name=profile.name,
            description=profile.description,
            prompt=profile.body,
        )
    content = PreparedLaunchContent(
        final_prompt=content.final_prompt,
        loaded_references=content.loaded_references,
        prompt_payload=PreparedPromptPayload(
            adhoc_agent_payload=adhoc_agent_payload,
            appended_system_prompt=content.prompt_payload.appended_system_prompt,
            user_turn_content=content.prompt_payload.user_turn_content,
        ),
        projected_content=content.projected_content,
        composed_content=content.composed_content,
    )
    # Only the agent's own rules can opt a spawn out of the platform `task` deny: a
    # project-wide `task = "allow"` must not.
    profile_tool_rules = (
        tuple(
            rule
            for rule in policies.resolved_tool_rules
            if rule.origin not in (PROJECT_ORIGIN, PLATFORM_ORIGIN)
        )
        if (profile is not None or using_policy_snapshot)
        else ()
    )

    resolved_request = request.model_copy(
        update={
            "model": policies.model,
            "harness": str(policies.harness),
            "agent": resolved_agent_name,
            "agent_opt_out": effective_agent_opt_out,
            "skills": resolved_skills.skill_names,
            "extra_args": final_passthrough_args,
            "execution_policy": execution_policy,
            # Prefer the bundle's authoritative resolved tool rules whenever they exist
            # (covers spawned subagents, where profile/snapshot aren't set at bind but the
            # resolved rules — e.g. a Codex web grant — must still propagate). Falls back
            # to request.tool_rules only when no rules were resolved.
            "tool_rules": policies.resolved_tool_rules or request.tool_rules,
            "platform_tool_rules": policies.platform_tool_rules,
            "session": request.session.model_copy(
                update={
                    "requested_harness_session_id": continuation.harness_session_id,
                    "continue_fork": continuation.continue_fork,
                }
            ),
            "warning": warning,
            "agent_metadata": agent_metadata,
            "prompt_payload": _request_prompt_payload(content.prompt_payload),
            "skill_paths": resolve_skill_paths(resolved_skills.loaded_skills),
            "selection_report": policies.selection_report,
            "terminal_surface_mode": policies.terminal_surface_mode,
            "matched_policy_rule": policies.matched_policy_rule,
            **model_selection_update,
        }
    )
    resolved_request = resolved_request.model_copy(
        update={
            "launch_policy_snapshot": (
                None if effective_agent_opt_out else request.launch_policy_snapshot
            )
            or build_launch_policy_snapshot(
                resolved_request,
                model_selection=model_selection,
                loaded_skills=resolved_skills.loaded_skills,
                available_skills=policies.bundle_available_skills,
                subagents=policies.bundle_subagents,
                requested_skills=policies.requested_skills,
                profile=profile,
                skill_delivery=policies.skill_delivery,
                append_instructions=policies.append_instructions,
            )
        }
    )
    if is_exact_continue_session(request.session) and model_selection is not None:
        original = request.launch_policy_snapshot or resolved_request.launch_policy_snapshot
        assert original is not None
        resolved_request = resolved_request.model_copy(
            update={
                "launch_policy_snapshot": overlay_continue_selection(
                    original,
                    harness=str(policies.harness),
                    model_selection=model_selection,
                    execution_policy=execution_policy,
                    selection_report=policies.selection_report,
                    append_instructions=policies.append_instructions,
                    profile=profile,
                    field_provenance={
                        **original.field_provenance,
                        **{
                            key: value.value
                            for key, value in asdict(policies.field_provenance).items()
                            if value is ProvenanceLevel.CLI
                        },
                    },
                ),
            }
        )
    elif (
        resolved_request.launch_policy_snapshot is not None
        and request.launch_policy_snapshot is None
    ):
        resolved_request = resolved_request.model_copy(
            update={
                "launch_policy_snapshot": resolved_request.launch_policy_snapshot.model_copy(
                    update={
                        "field_provenance": {
                            key: value.value
                            for key, value in asdict(policies.field_provenance).items()
                        },
                    }
                ),
            }
        )
    launch_snapshot = resolved_request.launch_policy_snapshot
    assert launch_snapshot is not None
    session_snapshot = request.launch_policy_snapshot
    if request.session.continue_fork or (
        session_snapshot is not None
        and (
            session_snapshot.ignore_recorded_prompt
            or (
                policies.model_changed
                and snapshot_append_instructions(session_snapshot)
                != snapshot_append_instructions(launch_snapshot)
            )
        )
    ):
        resolved_request = resolved_request.model_copy(
            update={
                "launch_policy_snapshot": launch_snapshot.model_copy(
                    update={"ignore_recorded_prompt": True}
                )
            }
        )
    _enforce_headless_harness_policy(
        request=resolved_request,
        harness=harness,
        runtime=runtime,
        project_paths=project_paths,
        mars_agents=mars_agents,
    )
    return PreparedLaunchSurface(
        request=resolved_request,
        harness=harness,
        composition_warnings=composition_warnings,
        content=content,
        runtime_seeds=PreparedLaunchRuntimeSeeds(
            seed_harness_session_id=seed_harness_session_id,
            seed_session_args=seed_session_args,
        ),
        profile_tool_rules=profile_tool_rules,
        spawn_access=spawn_access,
        standing_context=profile is None or profile.standing_context,
        model_selection=model_selection,
        native_agent_copy=(
            mars_agents is not None and mars_agents.installs_natively(harness.id.value)
        ),
        alias_catalog=policies.alias_catalog,
        launch_request=request,
    )


def bind_launch_context(
    *,
    prepared: PreparedLaunchSurface,
    bindings: RuntimeBindings,
    runtime: LaunchRuntime,
    project_root: Path,
    harness_registry: HarnessRegistry,
) -> LaunchContext:

    _ = harness_registry

    resolved_config_root = Path(runtime.resolved_config_root).expanduser().resolve()
    resolved_control_root = Path(runtime.resolved_control_root).expanduser().resolve()
    resolved_requested_task_cwd = (
        Path(runtime.resolved_requested_task_cwd).expanduser().resolve()
        if runtime.resolved_requested_task_cwd is not None
        else resolved_control_root
    )
    project_paths = ProjectConfigPaths(
        project_root=resolved_config_root,
        execution_cwd=resolved_requested_task_cwd,
    )
    workspace_snapshot = resolve_workspace_snapshot_for_launch(project_paths.project_root)
    workspace_roots = get_projectable_roots(workspace_snapshot)
    context_config = load_context_config(project_paths.project_root)
    resolved_contexts = resolve_context_paths(
        project_paths.project_root, context_config or ContextConfig()
    )
    git_context_roots = _collect_git_context_clone_roots(resolved_contexts)
    context_projection_roots = _collect_context_projection_roots(resolved_contexts)
    runtime_root = Path(runtime.runtime_root).expanduser().resolve()
    system_temp_root = Path(tempfile.gettempdir()).resolve()
    socket_roots = (socket_directory(),) if IS_POSIX else ()
    resolved_request = prepared.request
    ignore_direnv = resolved_request.ignore_direnv
    if ignore_direnv is None:
        config = (
            MeridianConfig.model_validate(runtime.config_snapshot)
            if runtime.config_snapshot
            else load_config(project_paths.project_root)
        )
        ignore_direnv = config.environment.ignore_direnv
    base_env = undo_direnv(os.environ) if ignore_direnv else dict(os.environ)
    harness = prepared.harness
    effective_session_id = (
        bindings.precreated.session_id
        if bindings.precreated is not None
        else prepared.seed_harness_session_id
    )
    composition_warnings = prepared.composition_warnings
    prompt_payload = prepared.prompt_payload
    loaded_references = prepared.loaded_references
    profile_tool_rules = prepared.profile_tool_rules
    projected_content = prepared.projected_content
    seed_harness_session_args = prepared.seed_session_args
    model_selection = prepared.model_selection
    system_prompt_path = bindings.launch.system_prompt
    logical_task_cwd = project_paths.execution_cwd.resolve()
    directory_context = LaunchDirectoryContext(
        authority_root=resolved_control_root,
        logical_task_cwd=logical_task_cwd,
        reference_anchor=logical_task_cwd,
        actual_process_cwd=logical_task_cwd,
        task_cwd_source=(resolved_request.task_cwd_source or "").strip() or "authority-root",
        work_item=(resolved_request.task_cwd_work_item or "").strip() or None,
    )
    task_cwd = (
        directory_context.logical_task_cwd if directory_context.has_distinct_task_cwd else None
    )
    # Invariant: harness subprocess cwd always stays at control_root.
    # Distinct task directories are exposed via task_cwd/env/instructions only.
    child_cwd = resolved_control_root

    workspace_authority_roots = _dedupe_roots_in_order(
        (
            *workspace_roots,
            *git_context_roots,
            *context_projection_roots,
            *_ambient_ref_roots(),
        )
    )
    if task_cwd is not None and not _is_task_cwd_covered_by_projection(
        task_cwd=task_cwd,
        control_root=resolved_control_root,
        projected_roots=workspace_authority_roots,
    ):
        workspace_authority_roots = _dedupe_roots_in_order(
            (
                *workspace_authority_roots,
                task_cwd,
            )
        )
    projected_roots = _dedupe_roots_in_order(
        (
            *workspace_authority_roots,
            runtime_root,
            system_temp_root,
            *socket_roots,
        )
    )
    workspace_projection = project_workspace_roots(
        support=harness.contract.workspace_roots,
        roots=projected_roots,
    )
    if workspace_projection.diagnostics:
        composition_warnings = (
            *composition_warnings,
            *(
                CompositionWarning(code=diag.code, message=diag.message)
                for diag in workspace_projection.diagnostics
            ),
        )
        resolved_request = resolved_request.model_copy(
            update={"warning": summarize_composition_warnings(composition_warnings)}
        )

    task_cwd_projection_missing = task_cwd is not None and (
        workspace_projection.applicability not in ("active", "unrestricted")
        or not _is_task_cwd_covered_by_projection(
            task_cwd=task_cwd,
            control_root=resolved_control_root,
            projected_roots=workspace_authority_roots,
        )
    )
    if task_cwd_projection_missing:
        assert task_cwd is not None
        composition_warnings = (
            *composition_warnings,
            CompositionWarning(
                code="task_cwd_not_projected",
                message=(
                    "Task cwd is outside control root and projected workspace roots; "
                    "launch continues, but access is not granted automatically."
                ),
                detail={
                    "task_cwd": task_cwd.as_posix(),
                    "control_root": resolved_control_root.as_posix(),
                },
            ),
        )
        resolved_request = resolved_request.model_copy(
            update={"warning": summarize_composition_warnings(composition_warnings)}
        )

    directory_context = directory_context.with_actual_process_cwd(child_cwd)

    model = (resolved_request.model or "").strip()
    model_family = normalize_usage_model_family(model)
    emit_telemetry(
        "usage",
        "usage.model.selected",
        scope="core.launch",
        ids={"spawn_id": bindings.spawn_id},
        data={"model_family": model_family, "harness": harness.id.value},
    )
    effective_model = model
    if model_selection is not None and model_selection.harness_model_id is not None:
        effective_model = model_selection.harness_model_id

    launch_config = load_config_for_launch(
        config_snapshot=runtime.config_snapshot,
        project_root=project_paths.project_root,
    )
    harness_profile = getattr(launch_config.harness, harness.id.value, None)
    allow_builtin_agents = (
        isinstance(harness_profile, HarnessProfileConfig) and harness_profile.allow_builtin_agents
    )
    prompt_policy = harness.run_prompt_policy()
    platform_tool_rules, platform_rules = launch_permission_rules(
        tool_rules=resolved_request.tool_rules,
        profile_tool_rules=profile_tool_rules,
        platform_tool_rules=resolved_request.platform_tool_rules,
        spawn=runtime.composition_surface == LaunchCompositionSurface.SPAWN_PREPARE,
        primary=runtime.composition_surface == LaunchCompositionSurface.PRIMARY,
        has_spawn_capability=prepared.spawn_access.may_spawn,
        native_agent_copy=prepared.native_agent_copy,
        allow_builtin_agents=allow_builtin_agents,
        shell_routes=prompt_policy.meridian_wait_in_shell,
        split_shell_and_tool_routes=(
            prompt_policy.meridian_tool_name is not None and prompt_policy.meridian_wait_in_shell
        ),
    )
    network = resolved_request.execution_policy.network
    assert network is not None
    permission_policy = build_permission_policy(
        rules=(*resolved_request.tool_rules, *platform_tool_rules),
        sandbox=resolved_request.execution_policy.sandbox,
        network=network,
        sandbox_write_roots=tuple(
            root.as_posix()
            for root in _dedupe_roots_in_order((resolved_control_root, *workspace_authority_roots))
        ),
        approval=resolved_request.execution_policy.approval or "default",
        platform_rules=platform_rules,
    )

    # Defense in depth for persisted worker requests that bypassed preparation.
    _enforce_headless_harness_policy(
        request=resolved_request,
        harness=harness,
        runtime=runtime,
        project_paths=project_paths,
        mars_agents=None,
    )

    is_primary_launch = runtime.composition_surface == LaunchCompositionSurface.PRIMARY
    bounds = project_effective_policy(
        harness.id,
        permission_policy,
        native_config=resolved_request.execution_policy.native_config,
    )
    # Every spawn launch binds here (`spawn`, `streaming serve`, the background worker), so
    # this is where a child is held to the floor its caller recorded. A primary is the
    # person's own session and has no caller to answer to.
    if not is_primary_launch:
        CallerBoundaryCheck.recorded(os.environ).enforce(
            bounds.widest,
            requested_sandbox=permission_policy.sandbox,
            harness=str(harness.id),
        )
    pi_harness_profile = (
        resolve_pi_harness_profile(base_profile=launch_config.harness.pi)
        if harness.id == HarnessId.PI
        else None
    )
    requested_work_id = normalize_explicit_work_id(
        request_work_id_hint=resolved_request.work_id_hint,
        runtime_work_id=bindings.runtime_work_id,
    )
    suppresses_ambient_work = requested_work_id is None and _suppresses_ambient_work(
        resolved_request
    )
    # Per-chat links follow work changes; spawn links go in the user turn so
    # siblings share a system-prompt cache prefix.
    bound_work_link: Path | None = None
    bound_task_link: Path | None = None
    link_chat = execution_link_chat(
        runtime_root,
        spawn_id=bindings.spawn_id,
        chat_id=bindings.chat_id,
    )
    if not link_chat and bindings.dry_run:
        # A preview names the paths the launch would: its text decides what a continued
        # thread is sent.
        continued = is_exact_continue_session(resolved_request.session)
        link_chat = (continued and resolved_request.session.continue_chat_id) or "<chat>"
    if link_chat:
        bound_work_link = session_work_link_path(runtime_root, link_chat)
        bound_task_link = session_task_link_path(runtime_root, link_chat)
        if not bindings.dry_run:
            if directory_context.task_cwd_source in _PINNED_TASK_DIR_SOURCES:
                write_spawn_scope_task_dir(
                    project_paths.project_root,
                    bindings.spawn_id,
                    directory_context.logical_task_cwd,
                )
            if requested_work_id is not None:
                work_repository.ensure_item_links(
                    resolve_project_paths(project_paths.project_root).root_dir,
                    requested_work_id,
                )
            republish_chat_links(
                project_paths.project_root,
                runtime_root,
                link_chat,
                spawn_id=bindings.spawn_id,
            )
    # Bind the child env first so prompt facts match the launched process.
    launch_env_overrides: dict[str, str] = {}
    # Resolve before restoring the environment, then carry the decision to
    # descendants even when direnv originally supplied the setting itself.
    launch_env_overrides["MERIDIAN_IGNORE_DIRENV"] = str(ignore_direnv).lower()
    launch_env_overrides.update(harness.launch_env_from_config(launch_config))
    child_context_env = build_child_runtime_env_overrides(
        project_paths=project_paths,
        runtime_root=runtime_root,
        child_spawn_id=bindings.spawn_id,
        work_id=requested_work_id,
        increment_depth=not is_primary_launch,
        additional_overrides=launch_env_overrides or None,
    )
    if suppresses_ambient_work:
        child_context_env.pop("MERIDIAN_ACTIVE_WORK_ID", None)
        child_context_env.pop("MERIDIAN_ACTIVE_WORK_DIR", None)
    if bound_work_link is not None:
        # The link is the one work path this execution names; an ID in the env would
        # shadow the session row every work command writes.
        child_context_env.pop("MERIDIAN_ACTIVE_WORK_ID", None)
        child_context_env["MERIDIAN_ACTIVE_WORK_DIR"] = bound_work_link.as_posix()
    effective_work_id = requested_work_id
    # A primary's own chat is its conversation and survives resume, so the system
    # prompt may name it. A spawn's chat is whichever conversation launched this run:
    # it changes with the launcher, so it goes in the user turn with the launch facts.
    primary_chat_id: str | None = None
    launching_chat_id: str | None = None
    if is_primary_launch:
        primary_chat_id = link_chat or None
    else:
        launching_chat_id = child_context_env.get("MERIDIAN_CHAT_ID", "").strip() or None
    # A primary has no caller holding its spawn ID: the human addresses it by chat ID,
    # which the capability block already names, so it gets no spawn-ID line.
    launch_facts = build_launch_facts_prompt(
        spawn_id=None if is_primary_launch else child_context_env.get("MERIDIAN_SPAWN_ID"),
        chat_id=launching_chat_id,
        work_link=None if is_primary_launch else bound_work_link,
        task_link=None if is_primary_launch else bound_task_link,
        shell_cwd=(
            resolved_control_root
            if directory_context.logical_task_cwd != resolved_control_root
            else None
        ),
        shell_env=prompt_policy.meridian_shell_env,
    )
    conversation_intent = resolved_request.session.conversation_intent
    model_override_explicit = (
        conversation_intent is None or conversation_intent.selection_source == "explicit_override"
    )
    materialized = materialize_launch_artifacts(
        harness=harness,
        prompt=resolved_request.prompt,
        model=effective_model,
        model_override_explicit=model_override_explicit,
        effort=resolved_request.execution_policy.effort,
        autocompact=resolved_request.execution_policy.autocompact,
        autocompact_pct=resolved_request.execution_policy.autocompact_pct,
        skills=resolved_request.skills,
        agent=resolved_request.agent,
        prompt_payload=prompt_payload,
        extra_args=tuple(resolved_request.extra_args),
        control_root=resolved_control_root.as_posix(),
        task_cwd=(task_cwd.as_posix() if task_cwd is not None else None),
        projected_roots=projected_roots,
        workspace_roots=tuple(
            root
            for root in _dedupe_roots_in_order((*workspace_authority_roots, runtime_root))
            if root != resolved_control_root
        ),
        interactive=is_primary_launch,
        continue_harness_session_id=effective_session_id,
        # A pre-created session already exists: the launch continues it, whichever way it
        # came to exist.
        continue_fork=resolved_request.session.continue_fork and bindings.precreated is None,
        reference_items=loaded_references,
        permission_policy=permission_policy,
        native_config=resolved_request.execution_policy.native_config,
        pi_harness_profile=pi_harness_profile,
    )
    run_params = materialized.run_params
    spec = materialized.spec
    composition_warnings = (*composition_warnings, *materialized.warnings)
    spec = harness.bind_launch_paths(spec, launch=bindings.launch)
    # Informational: tells the child its own harness for yield timing.
    # Not a policy override — from_env() does not read it back.
    child_context_env["_MERIDIAN_HARNESS"] = harness.id.value
    child_context_env["MERIDIAN_SESSION_ROLE"] = "primary" if is_primary_launch else "spawn"
    if not is_primary_launch:
        # A session's own config can't raise this later: it can write a project file or a
        # `--config` one.
        child_context_env[CALLER_MAX_DEPTH_ENV] = str(bound_max_depth(launch_config.max_depth))
    resolved_agent = (resolved_request.agent or "").strip()
    if resolved_agent:
        child_context_env["MERIDIAN_SESSION_AGENT"] = resolved_agent
    child_context_env["MERIDIAN_PROJECT_DIR"] = resolved_control_root.as_posix()
    # The child's own checkout: its link, which follows its pin and its item, or the
    # resolved directory when there is no link.
    child_context_env["MERIDIAN_TASK_DIR"] = (
        bound_task_link or directory_context.logical_task_cwd
    ).as_posix()
    # Only inherit an explicitly overridden runtime; otherwise a nested process
    # must resolve its own home rather than treating the parent's path as an override.
    derived_runtime_root = derive_runtime_root_from_project(resolved_control_root)
    if derived_runtime_root is None or runtime_root.resolve() != derived_runtime_root.resolve():
        child_context_env["_MERIDIAN_RUNTIME_DIR"] = runtime_root.as_posix()
    if harness.id == HarnessId.PI:
        child_context_env["_MERIDIAN_PI_STATE_DIR"] = runtime_root.as_posix()
    runtime_override_env = (
        runtime.resolved_runtime_overrides.to_env()
        if runtime.has_runtime_override_snapshot
        else RuntimeOverrides.from_env().to_env()
    )
    bind_env_overrides = merge_env_overrides(
        plan_overrides=bindings.plan_overrides,
        runtime_overrides={**runtime_override_env, **child_context_env},
    )
    env = build_env_plan(
        base_env=base_env,
        adapter=harness,
        run_inputs=run_params,
        runtime_env_overrides=bind_env_overrides,
    )
    # After the env is final so config.env and request overrides cannot undo it.
    # Pure, so preview binds (which carry the primary launch's warnings) run it too.
    pin_warning = pin_launching_build(env, write_roots=(child_cwd, *projected_roots))
    if pin_warning:
        drop_inherited_shims(env)
    pin_warnings = (
        (CompositionWarning(code="cli_shim_skipped", message=pin_warning),) if pin_warning else ()
    )
    intent = harness.plan_native_identity(run_params, precreated=bindings.precreated)
    if intent is not None:
        spec = spec.model_copy(
            update={
                "native_identity": harness.finalize_native_identity(
                    intent,
                    child_env=env,
                    child_cwd=child_cwd,
                    session=resolved_request.session,
                    spawn_id=SpawnId(bindings.spawn_id),
                    interactive=run_params.interactive,
                )
            }
        )
    # Resume or fork may pin a harness home, so resolve adapter facts from the final env.
    spec = bind_launch_spec(
        harness.id,
        spec,
        env=env,
        child_cwd=child_cwd,
    )
    refreshed_prompt, prompt_payload, projected_content = _project_content_at_bind(
        composed_prompt=resolved_request.prompt,
        prompt_payload=prompt_payload,
        projected_content=projected_content,
        composed_content=prepared.content.composed_content,
        harness=harness,
        project_root=project_paths.project_root,
        control_root=resolved_control_root,
        work_link=bound_work_link if is_primary_launch else None,
        task_link=bound_task_link if is_primary_launch else None,
        chat_id=primary_chat_id,
        launch_facts=launch_facts,
        offer=prepared.spawn_access.offer,
        standing_context=prepared.standing_context,
        primary_prompt_is_synthetic=resolved_request.primary_prompt_is_synthetic,
        projection_context=ContentProjectionContext(spec=spec),
    )
    run_params = run_params.model_copy(
        update={
            "prompt": refreshed_prompt,
            "appended_system_prompt": prompt_payload.appended_system_prompt,
            "user_turn_content": prompt_payload.user_turn_content,
        }
    )
    projected_spec = resolve_launch_spec_stage(
        adapter=harness,
        run_inputs=run_params,
        permission_policy=permission_policy,
        native_config=resolved_request.execution_policy.native_config,
    )
    # Keep bind-time facts and paths while replacing the adapter's content channels.
    spec = spec.model_copy(
        update={
            name: getattr(projected_spec, name)
            for name in type(projected_spec).model_fields
            if getattr(projected_spec, name) != getattr(materialized.spec, name)
        }
    )
    launch_environment_warnings = harness.launch_environment_warnings(
        child_env=env, child_cwd=child_cwd
    )
    caller_boundary = CallerBoundary.from_floor(
        # A primary is the person's session: it records what its harness may apply, so a sandbox
        # the harness chooses gives it no floor. A spawn records the narrowest, so it never
        # hands its children more than it may have.
        floor=bounds.widest if is_primary_launch else bounds.floor,
        pid_namespace=sandbox_identity(),
        may_spawn=prepared.spawn_access.may_spawn,
        primary=is_primary_launch,
    ).to_env_value()
    child_context_env[CALLER_BOUNDARY_ENV] = caller_boundary
    bind_env_overrides[CALLER_BOUNDARY_ENV] = caller_boundary
    env[CALLER_BOUNDARY_ENV] = caller_boundary
    validate_child_env_keys(child_context_env)
    env.update(
        harness.project_launch_env(
            spec=spec,
            system_prompt_path=system_prompt_path,
            env=env,
            primary_mode=prepared.spawn_access.primary,
        )
    )
    if (policy_snapshot := resolved_request.launch_policy_snapshot) is not None:
        policy_snapshot = policy_snapshot.model_copy(
            update={
                "instructions_digest": (
                    projected_content.instructions_digest if projected_content is not None else None
                )
            }
        )
        resolved_request = resolved_request.model_copy(
            update={"launch_policy_snapshot": policy_snapshot}
        )
    spec = bind_launch_runtime(harness.id, spec, env=env, policy=policy_snapshot)
    user_settings = harness.user_settings(spec=spec, child_env=env, child_cwd=child_cwd)
    environment_warnings = (
        *pin_warnings,
        *launch_environment_warnings,
        *_user_settings_warnings(user_settings),
    )
    if environment_warnings:
        composition_warnings = (*composition_warnings, *environment_warnings)
        resolved_request = resolved_request.model_copy(
            update={"warning": summarize_composition_warnings(composition_warnings)}
        )
    environment = ResolvedLaunchEnvironment.build(
        child_context_env=child_context_env,
        plan_env=dict(bindings.plan_overrides),
        runtime_override_env=runtime_override_env,
        bind_env_overrides=bind_env_overrides,
        runner_overlay_env={},
        final_env=env,
    )
    argv: tuple[str, ...] = ()
    if runtime.argv_intent != LaunchArgvIntent.SPEC_ONLY:
        argv = build_launch_argv(adapter=harness, projected_spec=spec)

    binding = ResolvedLaunchBinding(
        work_id=effective_work_id,
        child_cwd=child_cwd,
        run_params=run_params,
        spec=spec,
        argv=argv,
        environment=environment,
        effective_harness_session_id=effective_session_id,
        seed_harness_session_args=seed_harness_session_args,
    )

    return LaunchContext(
        request=prepared.launch_request or prepared.request,
        runtime=runtime,
        project_root=project_paths.project_root,
        execution_cwd=directory_context.logical_task_cwd,
        control_root=resolved_control_root,
        task_cwd=task_cwd,
        runtime_root=runtime_root,
        work_id=effective_work_id,
        binding=binding,
        harness=harness,
        resolved_request=resolved_request,
        projected_content=projected_content,
        seed_harness_session_id=effective_session_id,
        seed_harness_session_args=seed_harness_session_args,
        warnings=composition_warnings,
        model_selection=model_selection,
        user_settings=user_settings,
        cache_env={
            key: value
            for key, value in harness.cache_env(
                interactive=spec.interactive, primary_mode=prepared.spawn_access.primary
            ).items()
            if env.get(key) == value
        },
    )


def _user_settings_warnings(files: tuple[UserSettings, ...]) -> tuple[CompositionWarning, ...]:
    """Say, at bind (so ``--bg`` and ``--dry-run`` show it too), what a launch can't add."""

    return tuple(
        CompositionWarning(code="harness_user_settings_unchanged", message=problem)
        for settings in files
        if (problem := user_settings_problem(settings)) is not None
    )


def materialize_launch_context(context: LaunchContext) -> None:

    ensure_project_lifetime_lock(context.runtime_root)
    binding = context.binding
    write_pinned_shim(binding.environment.final_env)
    known_warnings = {warning.message for warning in context.warnings}
    for warning in ensure_user_settings(context.user_settings):
        if warning not in known_warnings:
            logger.warning(warning)


__all__ = [
    "ChildEnvContext",
    "LaunchContext",
    "MaterializedLaunchArtifacts",
    "PreparedLaunchContent",
    "PreparedLaunchSurface",
    "PreparedPolicySurface",
    "PreparedPromptPayload",
    "RuntimeBindings",
    "TaskContextInputs",
    "bind_launch_context",
    "build_child_runtime_env_overrides",
    "build_launch_policy_snapshot",
    "compile_prepared_policy_surface",
    "materialize_launch_artifacts",
    "materialize_launch_context",
    "normalize_usage_model_family",
    "prepare_launch_surface",
    "prepare_prompt_payload",
    "resolve_task_context_inputs",
]
