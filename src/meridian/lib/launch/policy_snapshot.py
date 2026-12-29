from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from meridian.lib.catalog.agent import AgentProfile
from meridian.lib.catalog.model_aliases import AliasEntry
from meridian.lib.core.domain import (
    AppendInstructionPiece,
    AvailableSkillEntry,
    SkillContent,
    SkillDeliveryMode,
)
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.tools import ToolRule, legacy_tool_rules
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.adapter import SubprocessHarness
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.launch.launch_types import ResolvedLaunchRouting, TerminalSurfaceMode

from .request import SpawnRequest
from .resolve import ResolvedSkills


class SnapshotModelSelection(Protocol):
    """Shape needed to serialize model-selection metadata into snapshots."""

    @property
    def selected_model_token(self) -> str: ...

    @property
    def harness_model_id(self) -> str | None: ...

    @property
    def catalog_row(self) -> dict[str, object] | None: ...


class ContinueModelSelectionOverlay(Protocol):
    """Shape needed to copy continue routing fields onto a snapshot working copy."""

    @property
    def requested_token(self) -> str: ...

    @property
    def selected_model_token(self) -> str: ...

    @property
    def canonical_model_id(self) -> str: ...

    @property
    def harness_model_id(self) -> str | None: ...

    @property
    def harness_provenance(self) -> str: ...

    @property
    def provider_constraint(self) -> str | None: ...

    @property
    def catalog_row(self) -> dict[str, object] | None: ...


@dataclass(frozen=True)
class ReplayedModelSelection:
    """Model-selection context reconstructed from a persisted snapshot."""

    requested_token: str
    selected_model_token: str
    canonical_model_id: str
    harness_provenance: str
    harness_model_id: str | None = None
    provider_constraint: str | None = None
    catalog_row: dict[str, object] | None = None


@dataclass(frozen=True)
class ReplayedLaunchPolicySnapshot:
    """Resolved policy fields reconstructed directly from a snapshot."""

    profile: AgentProfile | None
    model: str | None
    harness: HarnessId
    adapter: SubprocessHarness
    resolved_skills: ResolvedSkills
    routing: ResolvedLaunchRouting
    execution_policy: ResolvedExecutionPolicy
    resolved_tool_rules: tuple[ToolRule, ...] = ()
    available_skills: tuple[AvailableSkillEntry, ...] = ()
    bundle_subagents: tuple[str, ...] = ()
    # Candidate platform denies named for the snapshotted harness; empty when an older build
    # wrote the snapshot (the policy layer then asks Mars for them).
    platform_tool_rules: tuple[ToolRule, ...] = ()
    terminal_surface_mode: TerminalSurfaceMode = TerminalSurfaceMode.PTY_MEDIATED
    matched_policy_rule: str | None = None
    model_selection: ReplayedModelSelection | None = None
    selection_report: dict[str, object] | None = None
    alias_catalog: dict[str, AliasEntry] | None = None


def overlay_continue_selection(
    snapshot: LaunchPolicySnapshot,
    *,
    harness: str,
    model_selection: ContinueModelSelectionOverlay,
    execution_policy: ResolvedExecutionPolicy,
    selection_report: dict[str, object] | None,
    field_provenance: dict[str, str],
    append_instructions: tuple[AppendInstructionPiece, ...],
    profile: AgentProfile | None,
) -> LaunchPolicySnapshot:
    """Write a continue's routing and policy onto a snapshot copy; persist the same flat fields."""

    return snapshot.model_copy(
        update={
            "model": model_selection.canonical_model_id,
            "harness": harness,
            "model_selection_requested_token": model_selection.requested_token,
            "model_selection_selected_token": model_selection.selected_model_token,
            "model_selection_canonical_id": model_selection.canonical_model_id,
            "model_selection_harness_model_id": model_selection.harness_model_id,
            "model_selection_harness_provenance": model_selection.harness_provenance,
            "model_selection_provider_constraint": model_selection.provider_constraint,
            "model_selection_catalog_row": model_selection.catalog_row,
            "execution_policy": execution_policy,
            "selection_report": selection_report,
            "field_provenance": field_provenance,
            "append_instructions": append_instructions,
            "agent_profile": (
                persisted_agent_profile(profile) if profile is not None else snapshot.agent_profile
            ),
        }
    )


def managed_model_override_from_persisted_model(model: str) -> str | None:
    # Legacy snapshots use an empty string to defer model choice to the harness.
    token = model.strip()
    return token or None


def build_launch_policy_snapshot(
    request: SpawnRequest,
    *,
    model_selection: SnapshotModelSelection | None = None,
    loaded_skills: tuple[SkillContent, ...] = (),
    available_skills: tuple[AvailableSkillEntry, ...] = (),
    subagents: tuple[str, ...] = (),
    requested_skills: tuple[str, ...] = (),
    profile: AgentProfile | None = None,
    skill_delivery: SkillDeliveryMode,
    append_instructions: tuple[AppendInstructionPiece, ...] = (),
) -> LaunchPolicySnapshot:

    model = (request.model or "").strip()
    harness = (request.harness or "").strip()
    if not harness:
        raise ValueError("Resolved request is missing harness for launch policy snapshot.")
    return LaunchPolicySnapshot(
        model=model,
        harness=harness,
        agent=(request.agent or "").strip() or None,
        agent_opt_out=request.agent_opt_out,
        agent_profile=persisted_agent_profile(profile) if profile is not None else None,
        skills=request.skills,
        requested_skills=requested_skills,
        subagents=subagents,
        loaded_skills=loaded_skills,
        available_skills=available_skills,
        execution_policy=request.execution_policy,
        tool_rules=request.tool_rules,
        platform_tool_rules=request.platform_tool_rules,
        extra_args=request.extra_args,
        env=request.env,
        model_selection_requested_token=request.model_selection_requested_token,
        model_selection_selected_token=(
            model_selection.selected_model_token
            if model_selection is not None
            else request.model_selection_requested_token or (request.model or "").strip() or None
        ),
        model_selection_canonical_id=request.model_selection_canonical_id,
        model_selection_provider_constraint=request.model_selection_provider_constraint,
        model_selection_harness_provenance=request.model_selection_harness_provenance,
        model_selection_harness_model_id=(
            model_selection.harness_model_id if model_selection is not None else None
        ),
        model_selection_catalog_row=(
            model_selection.catalog_row if model_selection is not None else None
        ),
        matched_policy_rule=request.matched_policy_rule,
        selection_report=request.selection_report,
        skill_delivery=skill_delivery,
        append_instructions=append_instructions,
        held_append_instructions=request.session.held_append_instructions,
        held_instructions_digest=request.session.held_instructions_digest,
    )


def replay_launch_policy_snapshot(
    *,
    snapshot: LaunchPolicySnapshot,
    harness_registry: HarnessRegistry,
    alias_catalog: dict[str, AliasEntry],
) -> ReplayedLaunchPolicySnapshot:

    snapshot_harness = snapshot.harness.strip()
    if not snapshot_harness:
        raise ValueError("Launch policy snapshot is missing harness.")

    harness_id = HarnessId(snapshot_harness)
    managed_model = managed_model_override_from_persisted_model(snapshot.model)
    snapshot_model = snapshot.model.strip()
    adapter = harness_registry.get_subprocess_harness(harness_id)
    snapshot_agent = (snapshot.agent or "").strip() or None
    resolved_skills = ResolvedSkills(
        skill_names=tuple(skill.name for skill in snapshot.loaded_skills),
        loaded_skills=snapshot.loaded_skills,
        missing_skills=(),
    )
    model_selection = _snapshot_model_selection(snapshot=snapshot, snapshot_model=snapshot_model)
    terminal_surface_mode = adapter.contract.capabilities.terminal_surface_mode
    return ReplayedLaunchPolicySnapshot(
        profile=recorded_agent_profile(snapshot),
        model=managed_model,
        harness=harness_id,
        adapter=adapter,
        resolved_skills=resolved_skills,
        routing=ResolvedLaunchRouting(
            model=(model_selection.selected_model_token if model_selection is not None else None),
            harness=harness_id,
            agent=snapshot_agent,
        ),
        execution_policy=snapshot.execution_policy,
        resolved_tool_rules=snapshot.tool_rules or legacy_tool_rules(snapshot.tools),
        available_skills=snapshot.available_skills,
        bundle_subagents=snapshot.subagents,
        platform_tool_rules=snapshot.platform_tool_rules,
        terminal_surface_mode=terminal_surface_mode,
        matched_policy_rule=snapshot.matched_policy_rule,
        model_selection=model_selection,
        selection_report=snapshot.selection_report,
        alias_catalog=alias_catalog,
    )


def _snapshot_model_selection(
    *,
    snapshot: LaunchPolicySnapshot,
    snapshot_model: str,
) -> ReplayedModelSelection | None:
    if not snapshot_model:
        return None

    return ReplayedModelSelection(
        requested_token=snapshot.model_selection_requested_token or snapshot_model,
        selected_model_token=snapshot.model_selection_selected_token
        or snapshot.model_selection_requested_token
        or snapshot_model,
        canonical_model_id=snapshot.model_selection_canonical_id or snapshot_model,
        harness_provenance=snapshot.model_selection_harness_provenance or "snapshot",
        harness_model_id=snapshot.model_selection_harness_model_id,
        provider_constraint=snapshot.model_selection_provider_constraint,
        catalog_row=snapshot.model_selection_catalog_row,
    )


def persisted_agent_profile(profile: AgentProfile) -> dict[str, object]:
    # v0.32.1 accepts an absent mode (defaulting to subagent), but rejects null.
    return profile.model_dump(mode="json", exclude={"mode"} if profile.mode is None else None)


def recorded_agent_profile(snapshot: LaunchPolicySnapshot | None) -> AgentProfile | None:
    """The profile the session started with, or ``None`` when its launch recorded none."""

    if snapshot is None or snapshot.agent_profile is None:
        return None
    profile = AgentProfile.model_validate(snapshot.agent_profile)
    # Older builds stored a stand-in for an agent they had no profile for, under a relative
    # path. It holds none of the agent's limits, so it is no record of them.
    return profile if profile.path.is_absolute() else None


__all__ = [
    "ReplayedLaunchPolicySnapshot",
    "ReplayedModelSelection",
    "SnapshotModelSelection",
    "build_launch_policy_snapshot",
    "managed_model_override_from_persisted_model",
    "overlay_continue_selection",
    "persisted_agent_profile",
    "recorded_agent_profile",
    "replay_launch_policy_snapshot",
]
