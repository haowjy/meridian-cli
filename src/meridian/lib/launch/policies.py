from __future__ import annotations

import logging
import os
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Literal

from meridian.lib.catalog.agent import AgentMode, AgentProfile, parse_agent_profile
from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
from meridian.lib.catalog.model_aliases import AliasEntry, run_mars_models_for_harness
from meridian.lib.config.agent_routing import configured_agent_routing
from meridian.lib.config.models import MeridianConfig
from meridian.lib.core.caller_boundary import CallerBoundaryCheck
from meridian.lib.core.domain import (
    AppendInstructionPiece,
    AvailableSkillEntry,
    SkillContent,
    SkillDeliveryMode,
)
from meridian.lib.core.overrides import (
    EXECUTION_POLICY_FIELDS,
    ExecutionPolicyField,
    RuntimeOverrides,
    normalize_execution_policy_fields,
    resolve,
)
from meridian.lib.core.permission_policy import (
    CONSTRAINED_SANDBOX_MODES,
    SandboxDerivedNetwork,
    format_network_policy,
    intersect_network_policies,
    resolve_network_policy,
)
from meridian.lib.core.tools import PLATFORM_ORIGIN, PROJECT_ORIGIN, ToolRule
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.adapter import SubprocessHarness
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.ops.mars import MarsAgentInventory
from meridian.plugin_api.types import SpawnKind

from . import bundle_adapter
from .bundle_adapter import InheritedRank, LoadedSkillEntry
from .launch_types import (
    CompositionWarning,
    FieldProvenance,
    ProvenanceLevel,
    ResolvedExecutionPolicy,
    ResolvedLaunchRouting,
    TerminalSurfaceMode,
)
from .policy_snapshot import (
    ReplayedModelSelection,
    replay_launch_policy_snapshot,
)
from .request import (
    InheritedOverrides,
    LaunchCompositionSurface,
    LaunchPolicySnapshot,
    NetworkOverrides,
    SessionRequest,
)
from .resolve import (
    ResolvedSkills,
    dedupe_skill_names,
)

_LOGGER = logging.getLogger(__name__)
_DEFAULT_EXECUTION_POLICY_FIELDS: frozenset[ExecutionPolicyField] = frozenset(
    EXECUTION_POLICY_FIELDS
)


def _build_resolved_skills_from_bundle(
    loaded_entries: tuple[LoadedSkillEntry, ...],
    *,
    missing: tuple[str, ...],
) -> ResolvedSkills:
    loaded_skills: list[SkillContent] = []
    for entry in loaded_entries:
        if not entry.body:
            continue
        loaded_skills.append(
            SkillContent(
                name=entry.name,
                description="",
                content=entry.body,
                path=entry.source_path,
                skill_type=entry.skill_type,
            )
        )
    return ResolvedSkills(
        skill_names=tuple(entry.name for entry in loaded_entries),
        loaded_skills=tuple(loaded_skills),
        missing_skills=missing,
    )


@dataclass(frozen=True)
class ModelSelectionContext:
    """Carries model identity and routing context through policy resolution."""

    requested_token: str
    selected_model_token: str
    canonical_model_id: str
    harness_provenance: str
    harness_model_id: str | None = None
    provider_constraint: str | None = None
    catalog_row: dict[str, object] | None = None


@dataclass(frozen=True)
class SurfacePolicyInput:
    """Surface-neutral input for shared launch policy resolution."""

    surface: LaunchCompositionSurface
    catalog: CatalogSession
    # One `mars agents list` per launch, shared with `prepare_launch_surface`; None when
    # Mars cannot answer.
    mars_agents: MarsAgentInventory | None
    layers: tuple[RuntimeOverrides, ...]
    config_overrides: RuntimeOverrides
    config: MeridianConfig
    harness_registry: HarnessRegistry
    inherited_overrides: InheritedOverrides = field(default_factory=InheritedOverrides)
    models_readonly: bool = False
    requested_skills: tuple[str, ...] = ()
    network_overrides: NetworkOverrides = field(default_factory=NetworkOverrides)
    policy_snapshot: LaunchPolicySnapshot | None = None
    continuation: SessionRequest | None = None
    spawner_model: str | None = None
    agent_opt_out: bool = False
    supported_execution_policy_fields: frozenset[ExecutionPolicyField] = (
        _DEFAULT_EXECUTION_POLICY_FIELDS
    )

    def __post_init__(self) -> None:
        object.__setattr__(
            self,
            "supported_execution_policy_fields",
            frozenset(normalize_execution_policy_fields(self.supported_execution_policy_fields)),
        )

    @property
    def cli_overrides(self) -> RuntimeOverrides:
        return self.layers[0] if self.layers else RuntimeOverrides()

    @property
    def env_overrides(self) -> RuntimeOverrides:
        return self.layers[1] if len(self.layers) > 1 else RuntimeOverrides()


@dataclass(frozen=True)
class ResolvedLaunchPolicy:
    """Resolved launch policy shared across launch-like surfaces."""

    profile: AgentProfile | None
    model: str | None
    harness: HarnessId
    adapter: SubprocessHarness
    resolved_skills: ResolvedSkills
    routing: ResolvedLaunchRouting
    execution_policy: ResolvedExecutionPolicy
    resolved_tool_rules: tuple[ToolRule, ...] = ()
    platform_tool_rules: tuple[ToolRule, ...] = ()
    terminal_surface_mode: TerminalSurfaceMode = TerminalSurfaceMode.PTY_MEDIATED
    field_provenance: FieldProvenance = field(default_factory=FieldProvenance)
    matched_policy_rule: str | None = None
    model_selection: ModelSelectionContext | None = None
    selection_report: dict[str, object] | None = None
    warnings: tuple[CompositionWarning, ...] = ()
    alias_catalog: dict[str, AliasEntry] | None = None
    bundle_available_skills: tuple[AvailableSkillEntry, ...] = ()
    """Available skill entries from bundle (on-demand, not loaded at launch)."""
    skill_delivery: SkillDeliveryMode = "inline"
    """How loaded skills reach the prompt; snapshotted so an exact continue keeps it."""
    agent_opt_out: bool = False
    """True when ``-a ""`` was requested or inherited from the source."""
    append_instructions: tuple[AppendInstructionPiece, ...] = ()
    """Per-model and per-agent instructions resolved by Mars."""


ResolvedPolicies = ResolvedLaunchPolicy


# Which agents the launch prompt offers: the profile's ``subagents:`` list (``declared``),
# Meridian's built-in agents by name (``builtin``), or, with no list and ``spawn.builtin_agents``
# off, every installed agent through ``spawn subagents --all`` (``all``).
SpawnOffer = Literal["declared", "builtin", "all"]


@dataclass(frozen=True)
class SpawnAccess:
    mode: AgentMode
    offer: SpawnOffer | None

    @property
    def primary(self) -> bool:
        return self.mode == "primary"

    @property
    def may_spawn(self) -> bool:
        return self.offer is not None


def resolve_spawn_access(
    profile: AgentProfile | None, *, kind: SpawnKind, builtin_agents: bool = True
) -> SpawnAccess:
    mode = profile.mode if profile is not None else None
    if mode is None:
        mode = "primary" if kind == "primary" else "subagent"
    has_declared = profile is not None and bool(profile.subagents)
    capabilities = profile.meridian_capabilities if profile is not None else None
    may_spawn = capabilities.spawn if capabilities is not None else None
    if may_spawn is None:
        may_spawn = mode == "primary" or has_declared
    if not may_spawn:
        return SpawnAccess(mode=mode, offer=None)
    offer: SpawnOffer = "declared" if has_declared else "builtin" if builtin_agents else "all"
    return SpawnAccess(mode=mode, offer=offer)


def _policy_warnings(
    *,
    profile_warning: str | None,
    model_warning: str | None,
) -> tuple[CompositionWarning, ...]:
    normalized_profile_warning = (profile_warning or "").strip()
    normalized_model_warning = (model_warning or "").strip()

    if normalized_profile_warning and normalized_model_warning:
        return (
            CompositionWarning(
                code="policy_warning",
                message=f"{normalized_profile_warning}\n{normalized_model_warning}",
            ),
        )
    if normalized_profile_warning:
        return (
            CompositionWarning(
                code="profile_warning",
                message=normalized_profile_warning,
            ),
        )
    if normalized_model_warning:
        return (
            CompositionWarning(
                code="model_warning",
                message=normalized_model_warning,
            ),
        )
    return ()


def _resolve_bundle_model_default_harness(
    *,
    alias_catalog: dict[str, AliasEntry],
    selected_model_token: str,
    canonical_model_id: str,
) -> HarnessId | None:

    normalized_token = selected_model_token.strip()
    normalized_model_id = canonical_model_id.strip()

    for candidate in (normalized_token, normalized_model_id):
        if not candidate:
            continue
        entry = alias_catalog.get(candidate)
        if entry is None:
            continue
        try:
            return entry.harness
        except ValueError:
            continue

    if not normalized_model_id:
        return None
    for entry in alias_catalog.values():
        if str(entry.model_id) != normalized_model_id:
            continue
        try:
            return entry.harness
        except ValueError:
            continue
    return None


def resolve_policy_fields(
    *tiers: RuntimeOverrides | tuple[RuntimeOverrides, ...],
) -> RuntimeOverrides:
    resolved_tiers: tuple[RuntimeOverrides, ...]
    if len(tiers) == 1 and isinstance(tiers[0], tuple):
        resolved_tiers = tiers[0]
    else:
        resolved_tiers = tuple(_require_policy_tier(tier) for tier in tiers)
    return resolve(*resolved_tiers)


def _require_policy_tier(
    tier: RuntimeOverrides | tuple[RuntimeOverrides, ...],
) -> RuntimeOverrides:
    if isinstance(tier, tuple):
        raise TypeError("resolve_policy_fields() accepts a tier tuple only as its sole argument.")
    return tier


_EXECUTION_POLICY_PROVENANCE_KEYS: dict[ExecutionPolicyField, str] = {
    "sandbox": "sandbox_source",
    "approval": "approval_source",
    "autocompact": "autocompact_source",
    "autocompact_pct": "autocompact_pct_source",
    "timeout": "timeout_source",
    "resident_rearm_budget": "resident_rearm_budget_source",
}

# Routing tiers Meridian forwards to Mars, highest first. Each rides Mars's command-line tier
# (``--model``/``--harness``/``--effort``): Mars has no caller slot between that and its
# ``[agents.<name>]`` overlay, so ``agent-config`` ranks above the overlay and the profile.
_BUNDLE_ROUTING_PRECEDENCE: tuple[ProvenanceLevel, ...] = (
    ProvenanceLevel.CLI,
    ProvenanceLevel.ENV,
    ProvenanceLevel.AGENT_CONFIG,
)


@dataclass(frozen=True)
class _BundleRouting:
    model: str | None
    harness: str | None
    effort: str | None
    # False when the effort came from the agent's config section: it was not typed now,
    # so a level Mars moves stays silent.
    effort_typed: bool | None
    provenance_overrides: dict[str, str]


def _first_routing_candidate(
    values: tuple[str | None, ...],
) -> tuple[ProvenanceLevel, str] | None:
    for source, value in zip(_BUNDLE_ROUTING_PRECEDENCE, values, strict=True):
        if value is not None:
            return source, value
    return None


def _resolve_bundle_routing(
    *,
    surface: SurfacePolicyInput,
    agent_routing: RuntimeOverrides,
) -> _BundleRouting:
    tiers = (
        surface.cli_overrides,
        surface.env_overrides,
        agent_routing,
    )
    model_candidate = _first_routing_candidate(tuple(tier.model for tier in tiers))
    harness_candidate = _first_routing_candidate(tuple(tier.harness for tier in tiers))
    effort_candidate = _first_routing_candidate(tuple(tier.effort for tier in tiers))

    # A model named above the harness's tier drops that harness: it was chosen for another model.
    if (
        model_candidate is not None
        and harness_candidate is not None
        and _BUNDLE_ROUTING_PRECEDENCE.index(model_candidate[0])
        < _BUNDLE_ROUTING_PRECEDENCE.index(harness_candidate[0])
    ):
        harness_candidate = None

    provenance_overrides: dict[str, str] = {}
    if model_candidate is not None:
        provenance_overrides["model_source"] = model_candidate[0].value
    if harness_candidate is not None:
        provenance_overrides["harness_source"] = harness_candidate[0].value
    effort_not_typed = (
        effort_candidate is not None and effort_candidate[0] == ProvenanceLevel.AGENT_CONFIG
    )
    if effort_not_typed and effort_candidate is not None:
        provenance_overrides["effort_source"] = effort_candidate[0].value

    return _BundleRouting(
        model=model_candidate[1] if model_candidate is not None else None,
        harness=harness_candidate[1] if harness_candidate is not None else None,
        effort=effort_candidate[1] if effort_candidate is not None else None,
        effort_typed=False if effort_not_typed else None,
        provenance_overrides=provenance_overrides,
    )


_MARS_OWNED_EXECUTION_FIELDS: frozenset[ExecutionPolicyField] = frozenset(
    {"effort", "approval", "sandbox"}
)


def _resolve_bundle_execution_policy(
    *,
    surface: SurfacePolicyInput,
    bundle_execution_policy: RuntimeOverrides,
    profile_overrides: RuntimeOverrides,
) -> tuple[RuntimeOverrides, dict[str, str]]:
    # Mars owns effort, approval, and sandbox (ranking CLI/env, inherited, overlay, profile, and
    # Mars config once). Meridian layers only fields Mars does not own, plus primary config
    # defaults for approval/sandbox when Mars left them unset.
    meridian_fields: frozenset[ExecutionPolicyField] = (
        surface.supported_execution_policy_fields - _MARS_OWNED_EXECUTION_FIELDS
    )
    config_policy = surface.config_overrides.execution_policy_scope(
        surface.supported_execution_policy_fields
    )
    policy_layers: tuple[tuple[str, RuntimeOverrides], ...] = (
        ("cli", surface.cli_overrides.execution_policy_scope(meridian_fields)),
        ("env", surface.env_overrides.execution_policy_scope(meridian_fields)),
        ("bundle", bundle_execution_policy.execution_policy_scope(meridian_fields)),
        ("profile-default", profile_overrides.execution_policy_scope(meridian_fields)),
        ("config-default", config_policy.execution_policy_scope(meridian_fields)),
    )
    resolved = resolve_policy_fields(tuple(layer for _, layer in policy_layers))

    provenance_overrides: dict[str, str] = {}
    for field_name in meridian_fields:
        for source, layer in policy_layers:
            if getattr(layer, field_name) is None:
                continue
            if source != "bundle":
                provenance_overrides[_EXECUTION_POLICY_PROVENANCE_KEYS[field_name]] = source
            break

    mars_updates: dict[str, object] = {}
    if "effort" in surface.supported_execution_policy_fields:
        mars_updates["effort"] = bundle_execution_policy.effort
    for field_name in ("approval", "sandbox"):
        if field_name not in surface.supported_execution_policy_fields:
            continue
        bundle_value = getattr(bundle_execution_policy, field_name)
        config_value = getattr(config_policy, field_name)
        mars_updates[field_name] = bundle_value if bundle_value is not None else config_value
        if (
            getattr(surface.cli_overrides, field_name) is None
            and getattr(surface.env_overrides, field_name) is not None
        ):
            provenance_overrides[_EXECUTION_POLICY_PROVENANCE_KEYS[field_name]] = "env"
        elif bundle_value is None and config_value is not None:
            provenance_overrides[_EXECUTION_POLICY_PROVENANCE_KEYS[field_name]] = "config-default"
    if mars_updates:
        resolved = resolved.model_copy(update=mars_updates)

    return resolved, provenance_overrides


def _resolve_policy_from_bundle(surface: SurfacePolicyInput) -> ResolvedLaunchPolicy:
    project_root = surface.catalog.project_root
    explicit_user_overrides = resolve(*surface.layers)
    cli_agent = (surface.cli_overrides.agent or "").strip() or None
    env_agent = (surface.env_overrides.agent or "").strip() or None
    requested_agent = cli_agent or env_agent
    from_source = surface.inherited_overrides
    source_agent = (from_source.agent or "").strip() or None
    configured_default_agent = (surface.config_overrides.agent or "").strip() or None
    # Typed flags, then the source's choice, then the configured default.
    agent: str | None = None
    agent_source = ProvenanceLevel.UNSET
    inherited_agent: str | None = None
    inherited_agent_opt_out = False
    if surface.agent_opt_out:
        agent_source = ProvenanceLevel.CLI
    elif requested_agent is not None:
        agent = requested_agent
        agent_source = ProvenanceLevel.CLI if cli_agent is not None else ProvenanceLevel.ENV
    elif from_source.agent_opt_out:
        inherited_agent_opt_out = True
        agent_source = ProvenanceLevel.INHERITED
    elif source_agent is not None:
        agent = inherited_agent = source_agent
        agent_source = ProvenanceLevel.INHERITED
    elif configured_default_agent is not None:
        agent = configured_default_agent
        agent_source = ProvenanceLevel.CONFIG_DEFAULT
    effective_agent_opt_out = surface.agent_opt_out or inherited_agent_opt_out
    explicit_skills = dedupe_skill_names(surface.requested_skills)

    # One rank criterion, computed before agent resolution: a typed -a naming an agent other
    # than the source's chosen agent puts that agent's profile above the source's choices;
    # otherwise the source's choices sit above the profile.
    switched_agent = requested_agent is not None and (
        source_agent is None or requested_agent.casefold() != source_agent.casefold()
    )
    inherited_rank: InheritedRank = "below-profile" if switched_agent else "above-profile"

    def _carried_skills(bundle_agent: str | None) -> tuple[str, ...]:
        if not from_source.skills:
            return ()
        same_agent = (bundle_agent is None and source_agent is None) or (
            bundle_agent is not None
            and source_agent is not None
            and bundle_agent.casefold() == source_agent.casefold()
        )
        return dedupe_skill_names(from_source.skills) if same_agent else ()

    def ask_for_bundle(
        bundle_agent: str | None,
    ) -> tuple[
        _BundleRouting,
        dict[str, AliasEntry],
        bundle_adapter.BundleResult,
    ]:
        carried_skills = _carried_skills(bundle_agent)
        agent_routing = configured_agent_routing(bundle_agent)
        if inherited_rank == "above-profile":
            # Agent routing rides Mars's command-line tier; drop what the source set so its
            # (skippable) inherited value outranks [inbox.router] as it does the profile.
            agent_routing = agent_routing.model_copy(
                update={
                    "model": None if from_source.model else agent_routing.model,
                    "harness": None
                    if from_source.harness or from_source.model
                    else agent_routing.harness,
                    "effort": None if from_source.effort else agent_routing.effort,
                }
            )
        routing = _resolve_bundle_routing(surface=surface, agent_routing=agent_routing)
        alias_catalog: dict[str, AliasEntry] = {}
        if routing.model:
            alias_catalog = surface.catalog.alias_map(no_refresh_models=surface.models_readonly)
        bundle_request = bundle_adapter.BundleRequest(
            agent=bundle_agent,
            project_root=project_root,
            builtin_agents=surface.config.builtin_agents,
            model_override=routing.model,
            spawner_model=surface.spawner_model,
            harness_override=routing.harness,
            excluded_harnesses=_excluded_harnesses_for_surface(surface),
            effort_override=routing.effort,
            config_effort=surface.config_overrides.effort,
            approval_override=explicit_user_overrides.approval,
            sandbox_override=explicit_user_overrides.sandbox,
            inherited_defaults=from_source,
            inherited_rank=inherited_rank,
            network_overrides=surface.network_overrides,
            extra_skills=dedupe_skill_names((*carried_skills, *explicit_skills)),
            no_refresh_models=surface.models_readonly,
        )
        bundle = bundle_adapter.request_and_resolve(
            bundle_request,
            harness_registry=surface.harness_registry,
        )
        return routing, alias_catalog, bundle

    # Mars resolves the agent by name and the profile read here is the file it chose, so the
    # two never disagree about which profile runs. A missing inherited agent fails a --fork
    # (it replays that agent) and falls back to the configured default otherwise.
    profile_warnings: list[str] = []
    while True:
        try:
            routing, alias_catalog, bundle_result = ask_for_bundle(agent)
            break
        except MarsAgentNotFoundError as exc:
            if agent is None or requested_agent is not None:
                raise
            source_label = from_source.source_label or "source"
            if agent != inherited_agent:
                profile_warnings.append(
                    f"Configured agent profile '{agent}' is unavailable; running without an "
                    "agent profile."
                )
                agent = None
                agent_source = ProvenanceLevel.UNSET
            elif from_source.path == "fork":
                command = (
                    "meridian"
                    if surface.surface == LaunchCompositionSurface.PRIMARY
                    else "meridian spawn"
                )
                raise FileNotFoundError(
                    f"{exc}\nSession '{source_label}' ran as agent '{agent}', and --fork keeps "
                    f"the session's agent. Fork it with another agent: {command} --fork-fresh "
                    f"{source_label} -a <agent>"
                ) from exc
            else:
                profile_warnings.append(
                    f"--{from_source.path or 'from'} {source_label}: agent profile '{agent}' is "
                    "not available here; falling back to default agent."
                )
                agent, inherited_agent = configured_default_agent, None
                agent_source = (
                    ProvenanceLevel.CONFIG_DEFAULT
                    if configured_default_agent is not None
                    else ProvenanceLevel.UNSET
                )
    carried_skills = _carried_skills(agent)
    profile_warning = "\n".join(profile_warnings) or None
    profile = (
        parse_agent_profile(Path(bundle_result.agent_source_path).expanduser())
        if bundle_result.agent_source_path is not None
        else None
    )

    profile_overrides = RuntimeOverrides(
        resident_rearm_budget=None if profile is None else profile.resident_rearm_budget
    )

    resolved_model = bundle_result.model
    resolved_harness = bundle_result.harness
    selected_model_token = bundle_result.model_token or resolved_model
    requested_token = routing.model or selected_model_token or resolved_model
    harness_provenance = routing.provenance_overrides.get(
        "harness_source",
        bundle_result.provenance.get("harness_source", ""),
    )

    model_selection = ModelSelectionContext(
        requested_token=requested_token or resolved_model,
        selected_model_token=selected_model_token or resolved_model,
        canonical_model_id=resolved_model,
        harness_provenance=harness_provenance,
        harness_model_id=bundle_result.harness_model,
        provider_constraint=bundle_result.provider_constraint,
        catalog_row=bundle_result.catalog_row,
    )

    bundle_execution_policy = bundle_result.execution_policy.as_overrides(
        supported_fields=surface.supported_execution_policy_fields
    )
    (
        resolved_execution_policy_overrides,
        execution_policy_provenance_overrides,
    ) = _resolve_bundle_execution_policy(
        surface=surface,
        bundle_execution_policy=bundle_execution_policy,
        profile_overrides=profile_overrides,
    )
    final_sandbox = resolved_execution_policy_overrides.sandbox
    network_input = bundle_result.network
    caller = (
        CallerBoundaryCheck.recorded(os.environ).caller
        if surface.surface == LaunchCompositionSurface.SPAWN_PREPARE
        else None
    )
    inherited: list[str] = []
    if final_sandbox is None and caller is not None:
        final_sandbox = caller.sandbox
        inherited.append(f"sandbox {final_sandbox}")
        execution_policy_provenance_overrides["sandbox_source"] = ProvenanceLevel.CALLER_FLOOR.value

    resolved_network = resolve_network_policy(network_input, final_sandbox)
    if (
        caller is not None
        and caller.network is not None
        and network_input == SandboxDerivedNetwork()
    ):
        capped_network = intersect_network_policies(resolved_network, caller.network)
        if capped_network != resolved_network:
            resolved_network = capped_network
            inherited.append(f"network {format_network_policy(resolved_network)}")
            execution_policy_provenance_overrides["network_source"] = (
                ProvenanceLevel.CALLER_FLOOR.value
            )
    surface.harness_registry.get_subprocess_harness(resolved_harness).reject_removed_native_config(
        bundle_result.execution_policy.native_config
    )
    resolved_execution_policy = ResolvedExecutionPolicy(
        effort=resolved_execution_policy_overrides.effort,
        sandbox=final_sandbox,
        network=resolved_network,
        approval=resolved_execution_policy_overrides.approval,
        autocompact=resolved_execution_policy_overrides.autocompact,
        autocompact_pct=resolved_execution_policy_overrides.autocompact_pct,
        timeout=resolved_execution_policy_overrides.timeout,
        resident_rearm_budget=resolved_execution_policy_overrides.resident_rearm_budget,
        native_config=bundle_result.execution_policy.native_config,
    )

    resolved_skills = _build_resolved_skills_from_bundle(
        bundle_result.skills_loaded,
        missing=bundle_result.skills_missing,
    )

    bundle_model_warning = (
        "\n".join(
            bundle_adapter.warnings_to_print(bundle_result, effort_typed=routing.effort_typed)
        ).strip()
        or None
    )
    policy_warnings = list(
        _policy_warnings(
            profile_warning=profile_warning,
            model_warning=bundle_model_warning,
        )
    )
    if inherited:
        policy_warnings.append(
            CompositionWarning(
                code="caller_floor_inherited",
                message=f"Inherited caller floor: {', '.join(inherited)}.",
            )
        )
    if (
        isinstance(network_input, SandboxDerivedNetwork)
        and final_sandbox in CONSTRAINED_SANDBOX_MODES
        and network_input.allow
    ):
        policy_warnings.append(
            CompositionWarning(
                code="network_allow_hosts_dropped",
                message=(
                    f"network mode is unset and sandbox resolved to {final_sandbox}; "
                    f"dropping {len(network_input.allow)} network-allow host(s) as "
                    "the sandbox-derived network policy resolves to deny"
                ),
            )
        )

    # Post-bundle missing-runnable-path check:
    # - primary condition: no harness-specific model ID and the resolved harness
    #   differs from this model's catalog default harness.
    # - fallback condition: if catalog default harness is unknown, preserve the
    #   existing explicit-harness override warning behavior.
    default_harness = _resolve_bundle_model_default_harness(
        alias_catalog=alias_catalog,
        selected_model_token=selected_model_token,
        canonical_model_id=resolved_model,
    )
    if bundle_result.harness_model is None and resolved_model:
        if default_harness is not None and resolved_harness != default_harness:
            policy_warnings.append(
                CompositionWarning(
                    code="missing_runnable_path",
                    message=(
                        f"Harness '{resolved_harness}' is not the default harness "
                        f"'{default_harness}' for model '{resolved_model}', but no "
                        "harness-specific model ID is available. Using canonical "
                        "model ID."
                    ),
                )
            )
        elif default_harness is None and routing.harness is not None:
            policy_warnings.append(
                CompositionWarning(
                    code="missing_runnable_path",
                    message=(
                        f"Harness '{resolved_harness}' was explicitly requested but no "
                        f"harness-specific model ID is available for '{resolved_model}'. "
                        "Using canonical model ID."
                    ),
                )
            )

    provenance_overrides = dict(routing.provenance_overrides)
    provenance_overrides.update(execution_policy_provenance_overrides)
    provenance_overrides["agent_source"] = agent_source.value

    resolved = bundle_adapter.bundle_to_resolved_policy(
        bundle=bundle_result,
        profile=profile,
        resolved_skills=resolved_skills,
        model_selection=model_selection,
        resolved_model=resolved_model,
        resolved_harness=resolved_harness,
        routing_model=model_selection.selected_model_token,
        routing_agent=agent,
        execution_policy=resolved_execution_policy,
        warnings=tuple(policy_warnings),
        alias_catalog=alias_catalog,
        harness_registry=surface.harness_registry,
        terminal_surface_mode=surface.harness_registry.get_contract(
            resolved_harness
        ).capabilities.terminal_surface_mode,
        skill_delivery=surface.config.experimental.skill_delivery,
        provenance_overrides=provenance_overrides or None,
    )
    inherited_note = _format_inherited_note(
        source_label=from_source.source_label,
        inherited_agent=inherited_agent if agent == inherited_agent else None,
        inherited_agent_opt_out=inherited_agent_opt_out,
        inherited_skills=carried_skills,
        inherited_task_dir=from_source.task_dir,
        policy=resolved,
    )
    warnings = resolved.warnings
    if inherited_note is not None:
        warnings = (
            *warnings,
            CompositionWarning(code="inherited_launch_settings", message=inherited_note),
        )
    return replace(resolved, agent_opt_out=effective_agent_opt_out, warnings=warnings)


def _format_inherited_note(
    *,
    source_label: str | None,
    inherited_agent: str | None,
    inherited_agent_opt_out: bool,
    inherited_skills: tuple[str, ...],
    inherited_task_dir: str | None,
    policy: ResolvedLaunchPolicy,
) -> str | None:
    if not source_label:
        return None
    fp = policy.field_provenance
    items: list[str] = []
    if inherited_agent is not None:
        items.append(f"agent {inherited_agent}")
    elif inherited_agent_opt_out:
        items.append("agent none")
    if fp.harness_source == ProvenanceLevel.INHERITED:
        items.append(f"harness {policy.harness.value}")
    if fp.model_source == ProvenanceLevel.INHERITED:
        model_label = (
            policy.model_selection.requested_token if policy.model_selection else None
        ) or policy.model
        if model_label:
            items.append(f"model {model_label}")
    if inherited_skills:
        items.append(f"skills {', '.join(inherited_skills)}")
    if fp.effort_source == ProvenanceLevel.INHERITED and policy.execution_policy.effort:
        items.append(f"effort {policy.execution_policy.effort}")
    if fp.approval_source == ProvenanceLevel.INHERITED and policy.execution_policy.approval:
        items.append(f"approval {policy.execution_policy.approval}")
    if fp.sandbox_source == ProvenanceLevel.INHERITED and policy.execution_policy.sandbox:
        items.append(f"sandbox {policy.execution_policy.sandbox}")
    if inherited_task_dir:
        items.append(f"task-dir {inherited_task_dir}")
    if not items:
        return None
    return f"Inherited from {source_label}: {', '.join(items)}."


def _resolve_policy_from_snapshot(
    *,
    surface: SurfacePolicyInput,
    snapshot: LaunchPolicySnapshot,
) -> ResolvedLaunchPolicy:

    replayed = replay_launch_policy_snapshot(
        snapshot=snapshot,
        project_root=surface.catalog.project_root,
        harness_registry=surface.harness_registry,
        alias_catalog=surface.catalog.alias_map(no_refresh_models=surface.models_readonly),
        mars_root=surface.mars_agents.root if surface.mars_agents is not None else None,
    )
    execution_policy = replayed.execution_policy.model_copy(
        update={
            "network": resolve_network_policy(
                replayed.execution_policy.network,
                replayed.execution_policy.sandbox,
            )
        }
    )
    return ResolvedLaunchPolicy(
        profile=replayed.profile,
        model=replayed.model,
        harness=replayed.harness,
        adapter=replayed.adapter,
        resolved_skills=replayed.resolved_skills,
        routing=replayed.routing,
        execution_policy=execution_policy,
        resolved_tool_rules=replayed.resolved_tool_rules,
        platform_tool_rules=replayed.platform_tool_rules,
        terminal_surface_mode=replayed.terminal_surface_mode,
        matched_policy_rule=replayed.matched_policy_rule,
        model_selection=_model_selection_from_replayed_snapshot(replayed.model_selection),
        selection_report=replayed.selection_report,
        warnings=(),
        alias_catalog=replayed.alias_catalog,
        bundle_available_skills=replayed.available_skills,
        skill_delivery=snapshot.skill_delivery,
        append_instructions=replayed.append_instructions,
    )


def _first_line(exc: Exception) -> str:
    lines = str(exc).strip().splitlines()
    return lines[0] if lines else type(exc).__name__


# The origins Mars accepts back through ``--agent-tool-rules``.
_AGENT_ORIGINS = ("profile", "overlay")


def _ask_mars(
    surface: SurfacePolicyInput,
    *,
    harness: str,
    agent: str | None = None,
    model: str | None = None,
    agent_rules: tuple[ToolRule, ...] | None = None,
    effort: str | None = None,
) -> bundle_adapter.BundleResult:
    return bundle_adapter.request_and_resolve(
        bundle_adapter.BundleRequest(
            agent=agent,
            project_root=surface.catalog.project_root,
            builtin_agents=surface.config.builtin_agents,
            model_override=model,
            literal_model=model is not None,
            harness_override=harness,
            no_refresh_models=True,
            agent_tool_rules=agent_rules,
            effort_override=effort,
        ),
        harness_registry=surface.harness_registry,
    )


def _with_current_bundle_rules(
    policy: ResolvedLaunchPolicy,
    surface: SurfacePolicyInput,
    snapshot: LaunchPolicySnapshot,
    agentless_bundle: bundle_adapter.BundleResult | None = None,
) -> ResolvedLaunchPolicy:
    """Replace a replayed snapshot's rules with what Mars says is in force now.

    The agent's own rules (origin ``profile`` and ``overlay``) stay as the session started:
    they go to Mars with ``--agent-tool-rules``, which applies the current ``[settings.tools]``
    to them. A project-wide deny added since holds, one removed is gone, and a project allow
    or ask is shaped by the snapshot's ``*`` rule. The bundle's rules are the session's rules.
    Mars is asked with ``--agent`` for the agent's per-agent exemptions; when the agent no
    longer resolves it is asked without. When Mars cannot be asked at all, the error propagates.
    The bundle also names platform denies an older snapshot did not persist.

    A snapshot an older build wrote can hold agent rules with no ``capability``: native keys
    alone, which Mars cannot take. Such a snapshot keeps all its rules and gains the current
    project-wide denies, so it never opens a tool. It keeps its own project allows and asks,
    and a project deny removed since stays.
    """

    harness = str(policy.harness)
    effort = policy.execution_policy.effort
    agent_rules: tuple[ToolRule, ...] | None = tuple(
        rule
        for rule in policy.resolved_tool_rules
        if rule.origin not in (PROJECT_ORIGIN, PLATFORM_ORIGIN)
    )
    if not snapshot.tool_rules_recorded:
        # Nothing was recorded: Mars applies the agent's current profile rules. Sending
        # ``[]`` would tell it the agent has none.
        agent_rules = None
    sendable = agent_rules is None or all(
        rule.capability is not None and rule.origin in _AGENT_ORIGINS for rule in agent_rules
    )
    warning: str | None = None
    if not sendable:
        bundle = agentless_bundle or _ask_mars(
            surface, harness=harness, model=policy.model, effort=effort
        )
        denies = tuple(
            rule
            for rule in bundle.tool_rules
            if rule.origin == PROJECT_ORIGIN
            and rule.action == "deny"
            and rule not in policy.resolved_tool_rules
        )
        rules = (*policy.resolved_tool_rules, *denies)
    else:
        agent = (snapshot.agent or "").strip() or None
        bundle = None
        if agent is not None and not snapshot.agent_opt_out:
            try:
                bundle = _ask_mars(
                    surface,
                    harness=harness,
                    agent=agent,
                    model=policy.model,
                    agent_rules=agent_rules,
                    effort=effort,
                )
            except bundle_adapter.MarsTooOldError:
                raise
            except (FileNotFoundError, RuntimeError) as exc:
                lost = (
                    "without the agent's own rules, which were not recorded"
                    if agent_rules is None
                    else "without its per-agent exemptions"
                )
                warning = (
                    f"Could not resolve agent '{agent}' ({_first_line(exc)}); applied the "
                    f"project-wide tool rules {lost}."
                )
        bundle = bundle or _ask_mars(
            surface,
            harness=harness,
            model=policy.model,
            agent_rules=agent_rules,
            effort=effort,
        )
        rules = bundle.tool_rules
    warnings = policy.warnings
    if warning is not None:
        warnings = (*warnings, CompositionWarning(code="project_tool_rules_agent", message=warning))
    execution_policy = policy.execution_policy
    if agentless_bundle is None and effort is not None:
        # A replayed effort goes back through Mars: a stored level the model or harness no
        # longer takes (an older build's `none` for Claude) moves, with a warning.
        execution_policy = execution_policy.model_copy(
            update={"effort": bundle.execution_policy.effort}
        )
        # A replayed level was not typed now, so its move is silent.
        moved = "\n".join(bundle_adapter.warnings_to_print(bundle, effort_typed=False)).strip()
        if moved:
            warnings = (*warnings, CompositionWarning(code="model_warning", message=moved))
    return replace(
        policy,
        resolved_tool_rules=rules,
        platform_tool_rules=policy.platform_tool_rules or bundle.platform_tool_rules,
        execution_policy=execution_policy,
        warnings=warnings,
    )


def _model_selection_from_replayed_snapshot(
    replayed: ReplayedModelSelection | None,
) -> ModelSelectionContext | None:
    if replayed is None:
        return None
    return ModelSelectionContext(
        requested_token=replayed.requested_token,
        selected_model_token=replayed.selected_model_token,
        canonical_model_id=replayed.canonical_model_id,
        harness_provenance=replayed.harness_provenance,
        harness_model_id=replayed.harness_model_id,
        provider_constraint=replayed.provider_constraint,
        catalog_row=replayed.catalog_row,
    )


def _canonical_model_id_on_harness(token: str, *, harness: str, project_root: Path) -> str:
    """Map a harness launch name (e.g. agy's ``gemini-4-neon-high``) back to its canonical ID."""

    normalized = token.strip()
    if not normalized or not harness.strip():
        return normalized
    rows = run_mars_models_for_harness(harness, project_root) or ()
    matches: list[str] = []
    for row in rows:
        model_id = row.get("model_id")
        if not isinstance(model_id, str) or not model_id.strip():
            continue
        canonical = model_id.strip()
        launch = row.get("harness_model_id")
        provider = row.get("provider")
        names = {canonical}
        if isinstance(launch, str) and launch.strip():
            names.add(launch.strip())
        if isinstance(provider, str) and provider.strip():
            names.add(f"{provider.strip()}/{canonical}")
        if normalized in names:
            matches.append(canonical)
    unique = list(dict.fromkeys(matches))
    if len(unique) == 1:
        return unique[0]
    if normalized in unique:
        return normalized
    return normalized


def _continue_model_changed(
    *,
    snapshot: LaunchPolicySnapshot,
    bundle: bundle_adapter.BundleResult,
    harness: str,
    project_root: Path,
) -> tuple[bool, str]:
    stored_canonical = (snapshot.model_selection_canonical_id or snapshot.model or "").strip()
    stored_harness = (snapshot.model_selection_harness_model_id or "").strip()
    new_canonical = (bundle.model or "").strip()
    new_harness = (bundle.harness_model or "").strip()
    if stored_canonical == new_canonical:
        return False, stored_canonical
    if stored_harness and stored_harness in {new_harness, new_canonical}:
        return False, stored_canonical or new_canonical
    if stored_canonical and stored_canonical == new_harness:
        return False, stored_canonical
    mapped_stored = _canonical_model_id_on_harness(
        stored_canonical, harness=harness, project_root=project_root
    )
    mapped_new = _canonical_model_id_on_harness(
        new_canonical, harness=harness, project_root=project_root
    )
    if mapped_stored == mapped_new:
        return False, mapped_stored
    return True, mapped_new


def _resolve_continue_append_instructions(
    *,
    surface: SurfacePolicyInput,
    snapshot: LaunchPolicySnapshot,
    bundle: bundle_adapter.BundleResult,
    harness: str,
    requested_model: str,
    explicit_override: bool,
) -> tuple[tuple[AppendInstructionPiece, ...], str]:
    """Replay stored pieces on same-model continue; resolve with recorded agent on model change."""

    model_changed, canonical_new_model = _continue_model_changed(
        snapshot=snapshot,
        bundle=bundle,
        harness=harness,
        project_root=surface.catalog.project_root,
    )
    if not model_changed:
        return snapshot.append_instructions, canonical_new_model

    agent = None if snapshot.agent_opt_out else ((snapshot.agent or "").strip() or None)
    resolve_model = requested_model if explicit_override else canonical_new_model
    resolve_literal = not explicit_override
    if agent is not None:
        try:
            resolved_bundle = bundle_adapter.request_and_resolve(
                bundle_adapter.BundleRequest(
                    agent=agent,
                    project_root=surface.catalog.project_root,
                    builtin_agents=surface.config.builtin_agents,
                    model_override=resolve_model or None,
                    literal_model=resolve_literal,
                    harness_override=harness,
                    excluded_harnesses=_excluded_harnesses_for_surface(surface),
                    no_refresh_models=True,
                ),
                harness_registry=surface.harness_registry,
            )
            return resolved_bundle.append_instructions, (
                resolved_bundle.model or canonical_new_model
            )
        except bundle_adapter.MarsTooOldError:
            raise
        except (FileNotFoundError, RuntimeError):
            pass
    if canonical_new_model == (bundle.model or "").strip():
        return bundle.append_instructions, canonical_new_model
    fallback_bundle = bundle_adapter.request_and_resolve(
        bundle_adapter.BundleRequest(
            agent=None,
            project_root=surface.catalog.project_root,
            builtin_agents=surface.config.builtin_agents,
            model_override=canonical_new_model or None,
            literal_model=True,
            harness_override=harness,
            excluded_harnesses=_excluded_harnesses_for_surface(surface),
            no_refresh_models=True,
        ),
        harness_registry=surface.harness_registry,
    )
    return fallback_bundle.append_instructions, (fallback_bundle.model or canonical_new_model)


def _excluded_harnesses_for_surface(surface: SurfacePolicyInput) -> tuple[HarnessId, ...]:
    if surface.surface != LaunchCompositionSurface.SPAWN_PREPARE:
        return ()
    return tuple(HarnessId(name) for name in dict.fromkeys(surface.config.deny_headless_harnesses))


def resolve_launch_policy(surface: SurfacePolicyInput) -> ResolvedLaunchPolicy:
    if surface.continuation is not None:
        session = surface.continuation
        intent = session.conversation_intent
        model = (intent.mars_model if intent is not None else surface.cli_overrides.model) or ""
        snapshot = surface.policy_snapshot or LaunchPolicySnapshot(
            model=surface.cli_overrides.model or model,
            harness=session.continue_harness or "",
        )
        replayed = _resolve_policy_from_snapshot(surface=surface, snapshot=snapshot)
        # A continue replays the stored policy; the options it accepts replace the stored fields.
        given = surface.cli_overrides
        changed = {
            name: value
            for name in ("effort", "approval", "sandbox", "autocompact", "autocompact_pct")
            if (value := getattr(given, name)) is not None
        }
        execution_policy = replayed.execution_policy.model_copy(update=changed)
        net = surface.network_overrides
        network_given = net.mode is not None or bool(net.allow) or bool(net.deny)
        # A fresh launch derives the network from the sandbox; so does a continue that changes
        # the sandbox, unless the spawn's network was set explicitly.
        network_explicit = snapshot.field_provenance.get("network_source") == (
            ProvenanceLevel.CLI.value
        )
        recompute_network = network_given or ("sandbox" in changed and not network_explicit)
        bundle = bundle_adapter.request_and_resolve(
            bundle_adapter.BundleRequest(
                agent=None,
                project_root=surface.catalog.project_root,
                builtin_agents=surface.config.builtin_agents,
                model_override=model,
                literal_model=(
                    intent.literal_model or not model if intent is not None else not model
                ),
                harness_override=session.continue_harness,
                excluded_harnesses=_excluded_harnesses_for_surface(surface),
                effort_override=execution_policy.effort,
                approval_override=execution_policy.approval,
                sandbox_override=execution_policy.sandbox,
                network_overrides=net,
            ),
            harness_registry=surface.harness_registry,
        )
        selected_token = bundle.model_token
        if (
            intent is not None
            and intent.selection_source != "explicit_override"
            and intent.selected_token
        ):
            selected_token = intent.selected_token
        effort_resolved = execution_policy.effort is not None
        if effort_resolved:
            # Mars resolved the stored or given level for this model and harness.
            execution_policy = execution_policy.model_copy(
                update={"effort": bundle.execution_policy.effort}
            )
        if recompute_network:
            execution_policy = execution_policy.model_copy(
                update={"network": resolve_network_policy(bundle.network, execution_policy.sandbox)}
            )
        explicit_sources = {f"{name}_source": ProvenanceLevel.CLI for name in changed}
        if network_given:
            explicit_sources["network_source"] = ProvenanceLevel.CLI
        with_rules = _with_current_bundle_rules(replayed, surface, snapshot, bundle)
        resolved_append_instructions, canonical_model_id = _resolve_continue_append_instructions(
            surface=surface,
            snapshot=snapshot,
            bundle=bundle,
            harness=session.continue_harness or str(replayed.harness),
            requested_model=model,
            explicit_override=(
                intent is not None and intent.selection_source == "explicit_override"
            ),
        )
        # Only a level given on this continue is typed; a stored one moves silently.
        bundle_warnings = "\n".join(
            bundle_adapter.warnings_to_print(bundle, effort_typed="effort" in changed)
        ).strip()
        return replace(
            with_rules,
            warnings=(
                (
                    *with_rules.warnings,
                    CompositionWarning(code="model_warning", message=bundle_warnings),
                )
                if bundle_warnings
                else with_rules.warnings
            ),
            execution_policy=execution_policy,
            model=canonical_model_id or bundle.model or None,
            routing=replace(replayed.routing, model=canonical_model_id or bundle.model or None),
            model_selection=ModelSelectionContext(
                requested_token=model,
                selected_model_token=selected_token,
                canonical_model_id=canonical_model_id or bundle.model,
                harness_provenance=bundle.provenance.get("harness_source", "cli"),
                harness_model_id=bundle.harness_model,
                provider_constraint=bundle.provider_constraint,
                catalog_row=bundle.catalog_row,
            ),
            selection_report=bundle.selection_report,
            append_instructions=resolved_append_instructions,
            field_provenance=replace(
                replayed.field_provenance,
                model_source=ProvenanceLevel.CLI,
                harness_source=ProvenanceLevel.CLI,
                **explicit_sources,
            ),
        )

    if surface.policy_snapshot is not None:
        return _with_current_bundle_rules(
            _resolve_policy_from_snapshot(surface=surface, snapshot=surface.policy_snapshot),
            surface,
            surface.policy_snapshot,
        )

    if surface.surface in {
        LaunchCompositionSurface.PRIMARY,
        LaunchCompositionSurface.SPAWN_PREPARE,
    }:
        return _resolve_policy_from_bundle(surface)

    raise ValueError(
        f"resolve_launch_policy called with unsupported surface '{surface.surface}'. "
        "Use compile_prepared_policy_surface for PRIMARY/SPAWN_PREPARE. "
        "DIRECT callers must supply an already-prepared surface."
    )


__all__ = [
    "ModelSelectionContext",
    "ResolvedLaunchPolicy",
    "ResolvedPolicies",
    "SurfacePolicyInput",
    "resolve_launch_policy",
    "resolve_policy_fields",
]
