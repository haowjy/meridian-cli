from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Protocol

from meridian.lib.catalog.agent import AgentProfile
from meridian.lib.catalog.mars_cli import MarsRoot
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
    # Candidate platform denies named for the snapshotted harness; empty when an older build
    # wrote the snapshot (the policy layer then asks Mars for them).
    platform_tool_rules: tuple[ToolRule, ...] = ()
    terminal_surface_mode: TerminalSurfaceMode = TerminalSurfaceMode.PTY_MEDIATED
    matched_policy_rule: str | None = None
    model_selection: ReplayedModelSelection | None = None
    selection_report: dict[str, object] | None = None
    alias_catalog: dict[str, AliasEntry] | None = None
    append_instructions: tuple[AppendInstructionPiece, ...] | None = None


def overlay_continue_selection(
    snapshot: LaunchPolicySnapshot,
    *,
    harness: str,
    model_selection: ContinueModelSelectionOverlay,
    execution_policy: ResolvedExecutionPolicy,
    selection_report: dict[str, object] | None,
    field_provenance: dict[str, str],
    append_instructions: tuple[AppendInstructionPiece, ...] | None = None,
) -> LaunchPolicySnapshot:
    """Write a continue's routing and policy onto a snapshot copy; persist the same flat fields."""

    updates: dict[str, object] = {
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
    }
    if append_instructions is not None:
        updates["append_instructions"] = append_instructions
    return snapshot.model_copy(update=updates)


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
    profile: AgentProfile | None = None,
    skill_delivery: SkillDeliveryMode,
    append_instructions: tuple[AppendInstructionPiece, ...] | None = (),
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
        agent_profile=_persisted_agent_profile(profile=profile, request=request),
        skills=request.skills,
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
    )


def replay_launch_policy_snapshot(
    *,
    snapshot: LaunchPolicySnapshot,
    project_root: Path,
    harness_registry: HarnessRegistry,
    alias_catalog: dict[str, AliasEntry],
    mars_root: MarsRoot | None,
) -> ReplayedLaunchPolicySnapshot:

    snapshot_harness = snapshot.harness.strip()
    if not snapshot_harness:
        raise ValueError("Launch policy snapshot is missing harness.")

    harness_id = HarnessId(snapshot_harness)
    managed_model = managed_model_override_from_persisted_model(snapshot.model)
    snapshot_model = snapshot.model.strip()
    adapter = harness_registry.get_subprocess_harness(harness_id)
    snapshot_agent = (snapshot.agent or "").strip() or None
    profile = _snapshot_profile(
        snapshot=snapshot,
        project_root=project_root,
        mars_root=mars_root,
    )
    resolved_skills = ResolvedSkills(
        skill_names=tuple(skill.name for skill in snapshot.loaded_skills),
        loaded_skills=snapshot.loaded_skills,
        missing_skills=(),
    )
    model_selection = _snapshot_model_selection(snapshot=snapshot, snapshot_model=snapshot_model)
    terminal_surface_mode = adapter.contract.capabilities.terminal_surface_mode
    return ReplayedLaunchPolicySnapshot(
        profile=profile,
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
        platform_tool_rules=snapshot.platform_tool_rules,
        terminal_surface_mode=terminal_surface_mode,
        matched_policy_rule=snapshot.matched_policy_rule,
        model_selection=model_selection,
        selection_report=snapshot.selection_report,
        alias_catalog=alias_catalog,
        append_instructions=snapshot.append_instructions,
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


def _persisted_agent_profile(
    *,
    profile: AgentProfile | None,
    request: SpawnRequest,
) -> dict[str, object] | None:
    if profile is None:
        agent = (request.agent or "").strip()
        if not agent:
            return None

        metadata = request.agent_metadata
        description = (metadata.get("session_agent_description") or "").strip()
        body = metadata.get("session_agent_profile_body") or ""
        path_str = (metadata.get("session_agent_path") or "").strip()
        profile_path = (
            Path(path_str).expanduser().resolve()
            if path_str
            else Path(".mars") / "agents" / f"{agent}.md"
        )
        profile = AgentProfile(
            name=agent,
            description=description,
            body=body,
            path=profile_path,
            raw_content=body,
        )
    # v0.32.1 accepts an absent mode (defaulting to subagent), but rejects null.
    return profile.model_dump(mode="json", exclude={"mode"} if profile.mode is None else None)


def _snapshot_profile(
    *,
    snapshot: LaunchPolicySnapshot,
    project_root: Path,
    mars_root: MarsRoot | None,
) -> AgentProfile | None:
    if snapshot.agent_profile is None:
        return None

    profile = AgentProfile.model_validate(snapshot.agent_profile)
    # The only relative path ever persisted is the direct-launch fallback's
    # `.mars/agents/<name>.md` (no root at build time); resolve it in the store of the root
    # Mars uses now so downstream consumers (e.g. session_agent_path) get an absolute path.
    # Without Mars, a resume replays its stored contract against the project root.
    if profile.path.is_absolute():
        return profile
    path = (
        mars_root.store.joinpath(*profile.path.parts[1:])
        if mars_root is not None
        else project_root / profile.path
    )
    return profile.model_copy(update={"path": path.resolve()})


__all__ = [
    "ReplayedLaunchPolicySnapshot",
    "ReplayedModelSelection",
    "SnapshotModelSelection",
    "build_launch_policy_snapshot",
    "managed_model_override_from_persisted_model",
    "overlay_continue_selection",
    "replay_launch_policy_snapshot",
]
