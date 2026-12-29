from __future__ import annotations

import logging
import os
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from functools import partial
from pathlib import Path
from typing import Literal

from meridian.lib.catalog.agent import AgentMode, AgentProfile, parse_agent_profile
from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
from meridian.lib.catalog.model_aliases import AliasEntry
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
from meridian.lib.ops.default_agent import DefaultAgent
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
    layers: tuple[RuntimeOverrides, ...]
    config_overrides: RuntimeOverrides
    config: MeridianConfig
    harness_registry: HarnessRegistry
    # Called only when no flag and no source names an agent.
    default_agent: Callable[[], DefaultAgent] | None = None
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
    bundle_subagents: tuple[str, ...] = ()
    """Subagents returned by Mars in the launch bundle (including skill-declared ones)."""
    requested_skills: tuple[str, ...] = ()
    """Unexpanded skills requested for this launch (carried + explicit ``--skills``)."""
    skill_delivery: SkillDeliveryMode = "inline"
    """How loaded skills reach the prompt; snapshotted so an exact continue keeps it."""
    agent_opt_out: bool = False
    """True when ``-a ""`` was requested or inherited from the source."""
    default_agent: DefaultAgent | None = None
    """The default that chose the agent (or none), when no typed flag or source did."""
    append_instructions: tuple[AppendInstructionPiece, ...] = ()
    """Per-model and per-agent instructions resolved by Mars."""
    model_changed: bool = False
    """A continue runs another model than its session's snapshot names, by resolved ID."""


ResolvedPolicies = ResolvedLaunchPolicy


# Which agents the launch prompt offers: the list Mars gives for the agent (``declared``),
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
    profile: AgentProfile | None,
    *,
    agent: str | None,
    kind: SpawnKind,
    builtin_agents: bool = True,
    bundle_subagents: tuple[str, ...] = (),
) -> SpawnAccess:
    """``agent`` is the name the session runs as, which outlives a failed profile lookup."""

    mode = profile.mode if profile is not None else None
    if mode is None:
        mode = "primary" if kind == "primary" else "subagent"
    if agent and profile is None:
        # The agent's limits are unknown, and it may be one that must not spawn.
        return SpawnAccess(mode=mode, offer=None)
    has_declared = (profile is not None and bool(profile.subagents)) or bool(bundle_subagents)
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


def _ask_default_agent(
    surface: SurfacePolicyInput,
) -> tuple[DefaultAgent | None, ProvenanceLevel]:
    default = surface.default_agent() if surface.default_agent is not None else None
    if default is None or default.source == "builtin":
        return default, ProvenanceLevel.UNSET
    if default.source == "package":
        return default, ProvenanceLevel.PACKAGE_DEFAULT
    if default.source == "env var":
        return default, ProvenanceLevel.ENV
    return default, ProvenanceLevel.CONFIG_DEFAULT


def _resolve_policy_from_bundle(surface: SurfacePolicyInput) -> ResolvedLaunchPolicy:
    project_root = surface.catalog.project_root
    explicit_user_overrides = resolve(*surface.layers)
    # ``-a`` alone: MERIDIAN_AGENT is a setting, so it comes from ``default_agent``.
    requested_agent = (surface.cli_overrides.agent or "").strip() or None
    from_source = surface.inherited_overrides
    source_agent = (from_source.agent or "").strip() or None
    default: DefaultAgent | None = None
    # Typed flags, then the source's choice, then the default.
    agent: str | None = None
    agent_source = ProvenanceLevel.UNSET
    inherited_agent: str | None = None
    inherited_agent_opt_out = False
    if surface.agent_opt_out:
        agent_source = ProvenanceLevel.CLI
    elif requested_agent is not None:
        agent = requested_agent
        agent_source = ProvenanceLevel.CLI
    elif from_source.agent_opt_out:
        inherited_agent_opt_out = True
        agent_source = ProvenanceLevel.INHERITED
    elif source_agent is not None:
        agent = inherited_agent = source_agent
        agent_source = ProvenanceLevel.INHERITED
    else:
        default, agent_source = _ask_default_agent(surface)
        agent = default.agent if default is not None else None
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
    # (it replays that agent) and falls back to the default otherwise. A missing default starts
    # without a profile, unless MERIDIAN_AGENT named it.
    profile_warnings: list[str] = []
    while True:
        try:
            routing, alias_catalog, bundle_result = ask_for_bundle(agent)
            break
        except MarsAgentNotFoundError as exc:
            if agent is None or requested_agent is not None:
                raise
            if agent_source is ProvenanceLevel.ENV:
                # Child sessions inherit the variable: a typo would run each of them without
                # the agent's instructions and limits.
                raise FileNotFoundError(f"{exc}\nMERIDIAN_AGENT names this agent.") from exc
            source_label = from_source.source_label or "source"
            if agent != inherited_agent:
                named = default.describe() if default is not None else agent
                profile_warnings.append(
                    f"The default agent, {named}, is unavailable; running without an agent profile."
                )
                agent = default = None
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
                default, agent_source = _ask_default_agent(surface)
                agent = default.agent if default is not None else None
                inherited_agent = None
    carried_skills = _carried_skills(agent)
    requested_skills = dedupe_skill_names((*carried_skills, *explicit_skills))
    profile_warning = "\n".join(profile_warnings) or None
    profile = _bundle_profile(bundle_result)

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
        requested_skills=requested_skills,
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
    return replace(
        resolved,
        agent_opt_out=effective_agent_opt_out,
        default_agent=default,
        warnings=warnings,
    )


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
        harness_registry=surface.harness_registry,
        alias_catalog=surface.catalog.alias_map(no_refresh_models=surface.models_readonly),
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
        bundle_subagents=replayed.bundle_subagents,
        requested_skills=snapshot.requested_skills or (),
        skill_delivery=snapshot.skill_delivery,
        append_instructions=snapshot.append_instructions or (),
    )


def _bundle_profile(bundle: bundle_adapter.BundleResult) -> AgentProfile | None:
    if bundle.agent_source_path is None:
        return None
    return parse_agent_profile(
        Path(bundle.agent_source_path).expanduser(), subagents=bundle.subagents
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
    literal_model: bool = True,
    agent_rules: tuple[ToolRule, ...] | None = None,
    effort: str | None = None,
) -> bundle_adapter.BundleResult:
    return bundle_adapter.request_and_resolve(
        bundle_adapter.BundleRequest(
            agent=agent,
            project_root=surface.catalog.project_root,
            builtin_agents=surface.config.builtin_agents,
            model_override=model,
            literal_model=literal_model and model is not None,
            harness_override=harness,
            excluded_harnesses=_excluded_harnesses_for_surface(surface),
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
    *,
    model: str | None = None,
    literal_model: bool = True,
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
    and a project deny removed since stays. Those denies come from Mars asked without the agent,
    so none is missing for an exemption the agent has.

    The snapshot's ``append_instructions`` are replayed too, unless the model changed or an
    older build recorded none: then they come from Mars asked with the agent. So does the
    agent's profile when the session recorded none (an agy conversation an older build adopted).
    """

    effort = policy.execution_policy.effort
    model = model or policy.model
    stored_model = snapshot.model_selection_canonical_id or snapshot.model
    model_changed = agentless_bundle is not None and {
        stored_model,
        snapshot.model_selection_harness_model_id or stored_model,
    }.isdisjoint({agentless_bundle.model, agentless_bundle.harness_model or agentless_bundle.model})
    resolve_append_instructions = snapshot.append_instructions is None or model_changed
    if resolve_append_instructions and not model_changed:
        # An agent's entries and rules match the name the session was launched with, not the
        # model it resolved to. Use that name while it still means the same model.
        alias = (policy.alias_catalog or {}).get(snapshot.model_selection_selected_token or "")
        if alias is not None and alias.model_id == stored_model:
            model, literal_model = alias.alias, False
    agent = (snapshot.agent or "").strip() or None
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
    ask = partial(
        _ask_mars,
        surface,
        harness=str(policy.harness),
        model=model,
        literal_model=literal_model,
        agent_rules=agent_rules if sendable else None,
        effort=effort,
    )
    warning: str | None = None
    agent_bundle = None
    if (
        agent is not None
        and not snapshot.agent_opt_out
        and (sendable or resolve_append_instructions or policy.profile is None)
    ):
        try:
            agent_bundle = ask(agent=agent)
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
    bundle = (agent_bundle if sendable else agentless_bundle) or ask()
    if sendable:
        rules = bundle.tool_rules
    else:
        denies = tuple(
            rule
            for rule in bundle.tool_rules
            if rule.origin == PROJECT_ORIGIN
            and rule.action == "deny"
            and rule not in policy.resolved_tool_rules
        )
        rules = (*policy.resolved_tool_rules, *denies)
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
    profile = policy.profile
    if profile is None and agent_bundle is not None:
        profile = _bundle_profile(agent_bundle)
    return replace(
        policy,
        profile=profile,
        resolved_tool_rules=rules,
        platform_tool_rules=policy.platform_tool_rules or bundle.platform_tool_rules,
        execution_policy=execution_policy,
        append_instructions=(
            (agent_bundle or bundle).append_instructions
            if resolve_append_instructions
            else policy.append_instructions
        ),
        model_changed=model_changed,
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
    return tuple(HarnessId(name) for name in dict.fromkeys(surface.config.deny_headless_harnesses))


def resolve_launch_policy(surface: SurfacePolicyInput) -> ResolvedLaunchPolicy:
    if surface.continuation is not None:
        session = surface.continuation
        intent = session.conversation_intent
        model = (intent.mars_model if intent is not None else surface.cli_overrides.model) or ""
        literal_model = not model or (intent is not None and intent.literal_model)
        snapshot = surface.policy_snapshot or LaunchPolicySnapshot(
            model=surface.cli_overrides.model or model,
            harness=session.continue_harness or "",
            agent=surface.cli_overrides.agent,
            tool_rules_recorded=False,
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
                literal_model=literal_model,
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
        with_rules = _with_current_bundle_rules(
            replayed,
            surface,
            snapshot,
            bundle,
            model=bundle.model if literal_model else model,
            literal_model=literal_model,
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
