"""Unit tests for skill-declared companion skills & subagents in Python Meridian CLI."""

from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from typing import TYPE_CHECKING

import pytest

from meridian.lib.catalog.agent import AgentProfile, MeridianCapabilities
from meridian.lib.catalog.mars_cli import MarsRoot
from meridian.lib.core.domain import SkillContent
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.inherit import resolve_fork_launch
from meridian.lib.launch.policies import (
    ModelSelectionContext,
    resolve_spawn_access,
)
from meridian.lib.launch.policy_snapshot import (
    overlay_continue_selection,
    replay_launch_policy_snapshot,
)
from meridian.lib.ops.mars import MarsAgentEntry, MarsAgentInventory
from meridian.lib.ops.spawn.models import SpawnSubagentsInput, SpawnSubagentsOutput
from meridian.lib.ops.spawn.read import spawn_subagents_sync

if TYPE_CHECKING:
    from pytest import MonkeyPatch


def _profile(
    *,
    name: str = "coder",
    mode: str | None = "subagent",
    subagents: tuple[str, ...] = (),
    spawn_capability: bool | None = None,
) -> AgentProfile:
    return AgentProfile(
        name=name,
        description="test agent",
        mode=mode,  # type: ignore[arg-type]
        path=Path(f"/tmp/agents/{name}.md"),
        body="",
        raw_content="",
        subagents=subagents,
        meridian_capabilities=MeridianCapabilities(spawn=spawn_capability),
    )


def test_profileless_skills_launch_with_bundle_subagents_enables_declared_spawn() -> None:
    access = resolve_spawn_access(
        None,
        agent=None,
        kind="child",
        bundle_subagents=("explorer", "reviewer"),
    )
    assert access.mode == "subagent"
    assert access.may_spawn is True
    assert access.offer == "declared"


def test_capabilities_spawn_false_overrides_skill_declared_subagents() -> None:
    profile = _profile(name="readonly-worker", mode="primary", spawn_capability=False)
    access = resolve_spawn_access(
        profile,
        agent="readonly-worker",
        kind="primary",
        bundle_subagents=("explorer",),
    )
    assert access.may_spawn is False
    assert access.offer is None


def test_missing_named_agent_profile_still_denies_spawn_with_bundle_subagents() -> None:
    access = resolve_spawn_access(
        None,
        agent="missing-agent",
        kind="primary",
        bundle_subagents=("explorer",),
    )
    assert access.may_spawn is False
    assert access.offer is None


def test_older_snapshot_without_subagents_or_requested_skills_deserializes() -> None:
    snapshot = LaunchPolicySnapshot.model_validate(
        {
            "model": "claude-sonnet",
            "harness": "claude",
            "skills": ["parent-skill", "companion-skill"],
        }
    )
    assert snapshot.subagents == ()
    assert snapshot.requested_skills is None
    assert snapshot.skills == ("parent-skill", "companion-skill")

    # Explicit empty requested_skills survives JSON round-trip even under exclude_none=True.
    explicit_empty = LaunchPolicySnapshot(
        model="claude-sonnet",
        harness="claude",
        agent="coder",
        skills=("agent-skill",),
        requested_skills=(),
    )
    dumped = explicit_empty.model_dump(mode="json", exclude_none=True)
    assert dumped["requested_skills"] == []
    assert LaunchPolicySnapshot.model_validate(dumped).requested_skills == ()


def test_continue_snapshot_replay_and_overlay_preserve_subagents_and_requested_skills() -> None:
    snapshot = LaunchPolicySnapshot(
        model="claude-sonnet",
        harness="claude",
        agent=None,
        skills=("parent-skill", "companion-skill"),
        requested_skills=("parent-skill",),
        subagents=("explorer",),
        loaded_skills=(
            SkillContent(
                name="parent-skill",
                description="",
                content="parent body",
                path="/skills/parent-skill/SKILL.md",
            ),
        ),
    )
    replayed = replay_launch_policy_snapshot(
        snapshot=snapshot,
        harness_registry=get_default_harness_registry(),
        alias_catalog={},
    )
    assert replayed.bundle_subagents == ("explorer",)

    overlaid = overlay_continue_selection(
        snapshot,
        harness="claude",
        model_selection=ModelSelectionContext(
            requested_token="claude-sonnet",
            selected_model_token="claude-sonnet",
            canonical_model_id="claude-sonnet",
            harness_provenance="cli",
        ),
        execution_policy=ResolvedExecutionPolicy(),
        selection_report=None,
        field_provenance={"model_source": "cli"},
        append_instructions=(),
        profile=None,
    )
    assert overlaid.subagents == ("explorer",)
    assert overlaid.requested_skills == ("parent-skill",)


@pytest.mark.parametrize(
    ("agent_profile",),
    [
        (None,),
        (_profile(name="coder", mode="subagent", subagents=()).model_dump(mode="json"),),
    ],
)
def test_spawn_subagents_sync_uses_snapshot_subagents_with_or_without_profile(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
    agent_profile: dict[str, object] | None,
) -> None:
    snapshot = LaunchPolicySnapshot(
        model="claude-sonnet",
        harness="claude",
        agent="coder" if agent_profile is not None else None,
        agent_profile=agent_profile,
        subagents=("explorer",),
    )
    fake_row = SimpleNamespace(
        id="p1",
        agent=None,
        harness="claude",
        model="claude-sonnet",
    )
    fake_inventory = MarsAgentInventory(
        root=MarsRoot(kind="project", path=tmp_path),
        agents=(
            MarsAgentEntry(
                name="explorer",
                scope="root",
                description="Read-only explorer",
                mode="subagent",
                model_invocable=True,
                native_harnesses=(),
                subagents=(),
                default=None,
                models=(),
            ),
            MarsAgentEntry(
                name="coder",
                scope="root",
                description="Coder",
                mode="subagent",
                model_invocable=True,
                native_harnesses=(),
                subagents=(),
                default=None,
                models=(),
            ),
        ),
        warnings=(),
        sync_error=None,
        sync_left_out=(),
    )

    monkeypatch.setattr(
        "meridian.lib.ops.spawn.read.resolve_spawn_read_authority",
        lambda **_: (tmp_path, tmp_path / ".meridian"),
    )
    monkeypatch.setattr("meridian.lib.ops.spawn.read.launcher_may_spawn", lambda: True)
    monkeypatch.setattr(
        "meridian.lib.ops.spawn.read.read_spawn_row",
        lambda *_args, **_kwargs: fake_row,
    )
    monkeypatch.setattr(
        "meridian.lib.ops.spawn.read.get_row_launch_policy",
        lambda *_args, **_kwargs: snapshot,
    )
    monkeypatch.setattr(
        "meridian.lib.ops.spawn.read.mars_agent_inventory",
        lambda *_args, **_kwargs: fake_inventory,
    )
    ctx = SimpleNamespace(spawn_id="p1")

    result = spawn_subagents_sync(SpawnSubagentsInput(project_root=tmp_path.as_posix()), ctx=ctx)  # type: ignore[arg-type]
    assert isinstance(result, SpawnSubagentsOutput)
    assert result.source == "declared"
    assert [agent.name for agent in result.agents] == ["explorer"]


@pytest.mark.parametrize(
    ("requested_skills", "expanded_skills", "expected_fork_skills"),
    [
        (("parent-skill",), ("parent-skill", "dropped-companion"), ("parent-skill",)),
        ((), ("agent-skill-a", "agent-skill-b"), ()),
        (None, ("legacy-parent", "legacy-companion"), ("legacy-parent", "legacy-companion")),
    ],
)
def test_resolve_fork_launch_prefers_requested_skills_with_legacy_fallback(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
    requested_skills: tuple[str, ...] | None,
    expanded_skills: tuple[str, ...],
    expected_fork_skills: tuple[str, ...],
) -> None:
    snapshot = LaunchPolicySnapshot(
        model="claude-sonnet",
        harness="claude",
        skills=expanded_skills,
        requested_skills=requested_skills,
    )
    fake_ref = SimpleNamespace(
        missing_harness_session_id=False,
        source_launch_policy_snapshot=snapshot,
        harness="claude",
        source_model="claude-sonnet",
        source_agent=None,
        authoritative_harness_session_id="native-1",
        source_chat_id="c1",
        source_history_id=None,
        source_control_root=tmp_path.as_posix(),
        source_execution_cwd=tmp_path.as_posix(),
        source_native_store=None,
        tracked=True,
        source_work_id=None,
        warning=None,
    )
    monkeypatch.setattr(
        "meridian.lib.ops.reference.resolve_session_reference",
        lambda *_args, **_kwargs: fake_ref,
    )
    monkeypatch.setattr(
        "meridian.lib.ops.relocate_gate.refuse_if_session_directory_gone",
        lambda *_args, **_kwargs: None,
    )

    forked = resolve_fork_launch(tmp_path, "c1")
    assert forked.overrides.skills == expected_fork_skills
