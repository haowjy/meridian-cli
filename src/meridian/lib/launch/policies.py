from __future__ import annotations

import logging
import os
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Literal

from meridian.lib.catalog.agent import AgentMode, AgentProfile, parse_agent_profile
from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
from meridian.lib.catalog.model_aliases import AliasEntry
from meridian.lib.config.agent_routing import configured_agent_routing
from meridian.lib.config.models import MeridianConfig
from meridian.lib.core.caller_boundary import CallerBoundaryCheck
from meridian.lib.core.domain import AvailableSkillEntry, SkillContent, SkillDeliveryMode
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
from meridian.lib.harness.bundle import get_launch_ports
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.ops.mars import MarsAgentInventory
from meridian.plugin_api.types import SpawnKind

from . import bundle_adapter
from .bundle_adapter import LoadedSkillEntry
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
    ProvenanceLevel.INHERITED,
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
    precedence: tuple[ProvenanceLevel, ...],
    values: tuple[str | None, ...],
) -> tuple[ProvenanceLevel, str] | None:
    for source, value in zip(precedence, values, strict=True):
        if value is not None:
            return source, value
    return None


def _resolve_bundle_routing(
    *,
    surface: SurfacePolicyInput,
    agent_routing: RuntimeOverrides,
) -> _BundleRouting:
    if surface.inherited_overrides.below_profile:
        precedence: tuple[ProvenanceLevel, ...] = (
            ProvenanceLevel.CLI,
            ProvenanceLevel.ENV,
            ProvenanceLevel.AGENT_CONFIG,
        )
        tiers: tuple[RuntimeOverrides, ...] = (
            surface.cli_overrides,
            surface.env_overrides,
            agent_routing,
        )
    else:
        precedence = _BUNDLE_ROUTING_PRECEDENCE
        tiers = (
            surface.cli_overrides,
            surface.env_overrides,
            surface.inherited_overrides,
            agent_routing,
        )
    model_candidate = _first_routing_candidate(precedence, tuple(tier.model for tier in tiers))
    harness_candidate = _first_routing_candidate(precedence, tuple(tier.harness for tier in tiers))
    effort_candidate = _first_routing_candidate(precedence, tuple(tier.effort for tier in tiers))

    # A model named above the harness's tier drops that harness: it was chosen for another model.
    if (
        model_candidate is not None
        and harness_candidate is not None
        and precedence.index(model_candidate[0]) < precedence.index(harness_candidate[0])
    ):
        harness_candidate = None

    provenance_overrides: dict[str, str] = {}
    if model_candidate is not None:
        provenance_overrides["model_source"] = model_candidate[0].value
    if harness_candidate is not None:
        provenance_overrides["harness_source"] = harness_candidate[0].value
    effort_not_typed = effort_candidate is not None and effort_candidate[0] in (
        ProvenanceLevel.INHERITED,
        ProvenanceLevel.AGENT_CONFIG,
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


def _resolve_bundle_execution_policy(
    *,
    surface: SurfacePolicyInput,
    bundle_execution_policy: RuntimeOverrides,
    profile_overrides: RuntimeOverrides,
) -> tuple[RuntimeOverrides, dict[str, str]]:
    # Effort is Mars's: the bundle already holds the level the model and harness take, so
    # it has no layer here.
    fields: frozenset[ExecutionPolicyField] = surface.supported_execution_policy_fields - {"effort"}
    config_policy = surface.config_overrides.execution_policy_scope(fields)
    if surface.inherited_overrides.below_profile:
        policy_layers: tuple[tuple[str, RuntimeOverrides], ...] = (
            ("cli", surface.cli_overrides.execution_policy_scope(fields)),
            ("env", surface.env_overrides.execution_policy_scope(fields)),
            ("bundle", bundle_execution_policy),
            ("profile-default", profile_overrides.execution_policy_scope(fields)),
            ("inherited", surface.inherited_overrides.execution_policy_scope(fields)),
            ("config-default", config_policy),
        )
    else:
        policy_layers = (
            ("cli", surface.cli_overrides.execution_policy_scope(fields)),
            ("env", surface.env_overrides.execution_policy_scope(fields)),
            ("inherited", surface.inherited_overrides.execution_policy_scope(fields)),
            ("bundle", bundle_execution_policy),
            ("profile-default", profile_overrides.execution_policy_scope(fields)),
            ("config-default", config_policy),
        )
    resolved = resolve_policy_fields(tuple(layer for _, layer in policy_layers))
    if "effort" in surface.supported_execution_policy_fields:
        resolved = resolved.model_copy(update={"effort": bundle_execution_policy.effort})

    provenance_overrides: dict[str, str] = {}
    for field_name in fields:
        for source, layer in policy_layers:
            if getattr(layer, field_name) is None:
                continue
            if source != "bundle":
                provenance_overrides[_EXECUTION_POLICY_PROVENANCE_KEYS[field_name]] = source
            break
    return resolved, provenance_overrides


# Provenance values Mars reports when neither the agent profile nor a higher tier named a value.
_BELOW_INHERITED_PROVENANCE: frozenset[str] = frozenset(
    {
        "",
        "unset",
        "config",
        "project",
        "config-default",
        "config-order",
        "provider",
        "alias-default",
    }
)


def _resolve_policy_from_bundle(surface: SurfacePolicyInput) -> ResolvedLaunchPolicy:
    project_root = surface.catalog.project_root
    pre_profile_resolved = resolve(*surface.layers, surface.config_overrides)
    explicit_user_overrides = resolve(*surface.layers)
    requested_agent = (explicit_user_overrides.agent or "").strip() or None
    inherited_agent = (
        None
        if requested_agent is not None or surface.agent_opt_out
        else (surface.inherited_overrides.agent or "").strip() or None
    )
    configured_default_agent = (
        None
        if requested_agent is not None or inherited_agent is not None or surface.agent_opt_out
        else (pre_profile_resolved.agent or "").strip() or None
    )
    agent = (
        None
        if surface.agent_opt_out
        else requested_agent or inherited_agent or configured_default_agent
    )
    explicit_skills = dedupe_skill_names(surface.requested_skills)
    inherited_skills = (
        () if explicit_skills else dedupe_skill_names(surface.inherited_overrides.skills)
    )

    def ask_for_bundle(
        agent: str | None,
    ) -> tuple[
        _BundleRouting,
        dict[str, AliasEntry],
        bundle_adapter.BundleResult,
        tuple[CompositionWarning, ...],
    ]:
        routing = _resolve_bundle_routing(
            surface=surface, agent_routing=configured_agent_routing(agent)
        )
        below_profile = surface.inherited_overrides.below_profile
        inherited_effort_below = (
            surface.inherited_overrides.effort if below_profile and routing.effort is None else None
        )
        bundle_request = bundle_adapter.BundleRequest(
            agent=agent,
            project_root=project_root,
            builtin_agents=surface.config.builtin_agents,
            model_override=routing.model,
            spawner_model=surface.spawner_model,
            harness_override=routing.harness,
            excluded_harnesses=_excluded_harnesses_for_surface(surface),
            effort_override=routing.effort,
            config_effort=inherited_effort_below or surface.config_overrides.effort,
            approval_override=(
                explicit_user_overrides.approval
                if below_profile
                else (explicit_user_overrides.approval or surface.inherited_overrides.approval)
            ),
            sandbox_override=(
                explicit_user_overrides.sandbox
                if below_profile
                else (explicit_user_overrides.sandbox or surface.inherited_overrides.sandbox)
            ),
            network_overrides=surface.network_overrides,
            extra_skills=explicit_skills or inherited_skills,
            no_refresh_models=surface.models_readonly,
        )
        bundle = bundle_adapter.request_and_resolve(
            bundle_request,
            harness_registry=surface.harness_registry,
        )
        warnings: list[CompositionWarning] = []
        if below_profile:
            profile_has_model = (
                routing.model is not None
                or bundle.provenance.get("model_source", "") not in _BELOW_INHERITED_PROVENANCE
            )
            profile_has_harness = (
                routing.harness is not None
                or bundle.provenance.get("harness_source", "") not in _BELOW_INHERITED_PROVENANCE
            )
            fallback_model = surface.inherited_overrides.model if not profile_has_model else None
            fallback_harness = (
                surface.inherited_overrides.harness
                if not profile_has_model and not profile_has_harness
                else None
            )
            if fallback_model is not None or fallback_harness is not None:
                # Keep a higher-tier harness (CLI/env/agent-config/profile) pinned so a
                # lower-tier inherited model cannot silently route it to another harness.
                pinned_harness = (
                    routing.harness or bundle.harness.value
                    if profile_has_harness
                    else fallback_harness
                )
                prior_harness_source = bundle.provenance.get("harness_source", "")
                fallback_request = replace(
                    bundle_request,
                    model_override=fallback_model or bundle_request.model_override,
                    harness_override=pinned_harness,
                )
                try:
                    bundle = bundle_adapter.request_and_resolve(
                        fallback_request,
                        harness_registry=surface.harness_registry,
                    )
                except bundle_adapter.MarsSelectionError:
                    if fallback_model is not None:
                        warnings.append(
                            CompositionWarning(
                                code="inherited_model_dropped",
                                message=(
                                    f"Skipped inherited model '{fallback_model}': "
                                    f"not available on harness '{bundle.harness.value}'."
                                    if profile_has_harness
                                    else f"Skipped inherited model '{fallback_model}': "
                                    "no permitted harness offers it here."
                                ),
                            )
                        )
                else:
                    bundle_request = fallback_request
                    updated_provenance = dict(routing.provenance_overrides)
                    if fallback_model is not None:
                        updated_provenance["model_source"] = ProvenanceLevel.INHERITED.value
                    if fallback_harness is not None:
                        updated_provenance["harness_source"] = ProvenanceLevel.INHERITED.value
                    elif profile_has_harness and routing.harness is None and prior_harness_source:
                        updated_provenance["harness_source"] = prior_harness_source
                    routing = replace(
                        routing,
                        model=fallback_model or routing.model,
                        harness=fallback_harness or routing.harness,
                        provenance_overrides=updated_provenance,
                    )
        alias_catalog: dict[str, AliasEntry] = {}
        if routing.model:
            alias_catalog = surface.catalog.alias_map(no_refresh_models=surface.models_readonly)
        if inherited_effort_below is not None and bundle.provenance.get("effort_source") in {
            "config",
            "config-default",
        }:
            routing = replace(
                routing,
                effort_typed=False,
                provenance_overrides={
                    **routing.provenance_overrides,
                    "effort_source": ProvenanceLevel.INHERITED.value,
                },
            )
        if inherited_skills and surface.surface == LaunchCompositionSurface.PRIMARY:
            ports = get_launch_ports(bundle.harness).plugin_primary
            reason = ports.refused_options.get("--skills") if ports is not None else None
            if reason is not None:
                # Recompile without the extra requests: Mars decides what the profile
                # loads or offers on demand, including any overlap with those requests.
                bundle = bundle_adapter.request_and_resolve(
                    replace(bundle_request, extra_skills=()),
                    harness_registry=surface.harness_registry,
                )
                warnings.append(
                    CompositionWarning(
                        code="inherited_skills_dropped",
                        message=(
                            f"Skipped inherited --skills ({', '.join(inherited_skills)}): {reason}."
                        ),
                    )
                )
        return routing, alias_catalog, bundle, tuple(warnings)

    # Mars resolves the agent by name and the profile read here is the file it chose, so the
    # two never disagree about which profile runs.
    profile_warning: str | None = None
    try:
        routing, alias_catalog, bundle_result, bundle_warnings = ask_for_bundle(agent)
    except MarsAgentNotFoundError:
        if configured_default_agent is None:
            raise
        profile_warning = (
            f"Configured agent profile '{agent}' is unavailable; running without an agent profile."
        )
        agent = None
        routing, alias_catalog, bundle_result, bundle_warnings = ask_for_bundle(agent)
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
    policy_warnings.extend(bundle_warnings)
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

    return bundle_adapter.bundle_to_resolved_policy(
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


def _excluded_harnesses_for_surface(surface: SurfacePolicyInput) -> tuple[HarnessId, ...]:
    if surface.surface != LaunchCompositionSurface.SPAWN_PREPARE:
        return ()
    # `spawn subagents` tells Mars only `deny_headless_harnesses`; Mars excludes a plugin-hosted
    # harness (agy) itself. This list is for the launch, which has no runner for it.
    denied = surface.config.deny_headless_harnesses
    return tuple(HarnessId(name) for name in dict.fromkeys(denied))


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
            model=bundle.model or None,
            routing=replace(replayed.routing, model=bundle.model or None),
            model_selection=ModelSelectionContext(
                requested_token=model,
                selected_model_token=selected_token,
                canonical_model_id=bundle.model,
                harness_provenance=bundle.provenance.get("harness_source", "cli"),
                harness_model_id=bundle.harness_model,
                provider_constraint=bundle.provider_constraint,
                catalog_row=bundle.catalog_row,
            ),
            selection_report=bundle.selection_report,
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
