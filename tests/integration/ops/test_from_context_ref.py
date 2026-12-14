"""Cross-project and same-project ``--from`` resolution and work-item inheritance."""

from pathlib import Path

import pytest

from meridian.lib.catalog.catalog_session import CatalogSession
from meridian.lib.catalog.mars_cli import mars_location
from meridian.lib.config.models import MeridianConfig, PrimaryConfig
from meridian.lib.core.context_ref import render_context_refs
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.core.overrides import RuntimeOverrides
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch import bundle_adapter
from meridian.lib.launch.inherit import (
    FromSource,
    LaunchFlags,
    inherit_launch,
    source_launch_settings,
)
from meridian.lib.launch.launch_types import ProvenanceLevel
from meridian.lib.launch.policies import SurfacePolicyInput, resolve_launch_policy
from meridian.lib.launch.request import LaunchCompositionSurface
from meridian.lib.launch.resolution import resolve_launch_inputs
from meridian.lib.ops.reference import (
    ResolvedSessionReference,
    resolve_from_source,
    resolve_session_reference,
)
from meridian.lib.ops.spawn.context_ref import context_for_machine, resolve_context_ref
from meridian.lib.state import session_store, spawn_store, work_repository
from meridian.lib.state.paths import resolve_project_paths
from meridian.lib.state.project_identity import ensure_project_identity
from tests.support.launch import stub_bundle_request_and_resolve
from tests.support.runtime_corpus import runtime_root_for


def _project(tmp_path: Path, name: str) -> tuple[Path, Path]:
    project_root = tmp_path / name
    project_root.mkdir()
    runtime_root = runtime_root_for(project_root)
    return project_root, runtime_root


def _create_work(
    project_root: Path,
    work_id: str,
    *,
    goal: str = "",
    task_dir: Path | None = None,
) -> Path:
    state_dir = resolve_project_paths(project_root).root_dir
    work_repository.ensure_work_item_metadata(state_dir, work_id, goal=goal or None)
    if task_dir is not None:
        work_repository.update_work_item_task_dir(state_dir, work_id, task_dir=task_dir.as_posix())
    work_dir = resolve_project_paths(project_root).work_dir
    assert work_dir is not None
    return work_dir / work_id


def _create_primary_session(
    project_root: Path, runtime_root: Path, *, work_id: str | None = None
) -> tuple[str, str]:
    spawn_id = str(
        spawn_store.start_spawn(
            runtime_root,
            chat_id=None,
            model="test-model",
            agent="lead",
            harness="codex",
            prompt="lead",
            kind="primary",
            work_id=work_id,
            control_root=project_root.as_posix(),
        ).spawn_id
    )
    chat_id = session_store.start_session(
        runtime_root,
        "codex",
        "native-1",
        "test-model",
        kind="primary",
        spawn_id=spawn_id,
        control_root=project_root.as_posix(),
    ).chat_id
    spawn_store.update_spawn(runtime_root, spawn_id, chat_id=chat_id)
    if work_id is not None:
        session_store.set_work_attachments(runtime_root, {chat_id: work_id})
    return chat_id, spawn_id


def test_same_project_from_attaches_work_and_inherits_task_dir(tmp_path: Path) -> None:
    proj_a, root_a = _project(tmp_path, "proj-a")
    worktree = tmp_path / "wt-a"
    worktree.mkdir()
    _create_work(proj_a, "feat-a", goal="Goal A", task_dir=worktree)
    chat_a, primary_spawn_a = _create_primary_session(proj_a, root_a, work_id="feat-a")
    sub_spawn_a = str(
        spawn_store.start_spawn(
            root_a,
            chat_id=None,
            model="test-model",
            agent="coder",
            harness="codex",
            prompt="subtask",
            work_id="feat-a",
            control_root=proj_a.as_posix(),
        ).spawn_id
    )
    ownerless_chat_a = session_store.start_session(
        root_a,
        "codex",
        "native-ownerless-local",
        "test-model",
        kind="primary",
    ).chat_id
    session_store.set_work_attachments(root_a, {ownerless_chat_a: "feat-a"})

    for ref_id in (chat_a, primary_spawn_a, sub_spawn_a, ownerless_chat_a):
        ref = resolve_context_ref(proj_a, ref_id)
        assert ref.work_here is True
        assert ref.work_id == "feat-a"
        assert ref.work_goal == "Goal A"
        assert "meridian work show feat-a" in render_context_refs((ref,))

        resolved = resolve_launch_inputs(
            authority_root=proj_a,
            project_state_dir=resolve_project_paths(proj_a).root_dir,
            context_refs=(ref,),
            reference_files=(),
        )
        assert resolved.effective_work_id == "feat-a"
        assert resolved.directory_context.logical_task_cwd == worktree.resolve()


def test_cross_project_from_uses_external_work_root_and_does_not_attach_colliding_slug(
    tmp_path: Path,
) -> None:
    proj_a = tmp_path / "proj-a"
    proj_a.mkdir()
    external_work = tmp_path / "external-docs" / "work"
    external_work.mkdir(parents=True)
    toml_path = proj_a / "meridian.toml"
    toml_path.write_text(
        f'[context.work]\nsource = "local"\npath = "{external_work.as_posix()}"\n',
        encoding="utf-8",
    )
    ensure_project_identity(proj_a)
    root_a = runtime_root_for(proj_a)
    work_dir_a = _create_work(proj_a, "shared-slug", goal="Goal from A")
    assert work_dir_a == external_work / "shared-slug"
    chat_a, _ = _create_primary_session(proj_a, root_a, work_id="shared-slug")

    proj_b, _ = _project(tmp_path, "proj-b")
    _create_work(proj_b, "shared-slug", goal="Goal from B")

    ref = resolve_context_ref(proj_b, chat_a)
    assert ref.work_here is False
    assert ref.work_id == "shared-slug"
    assert ref.work_goal == "Goal from A"
    assert ref.work_dir == work_dir_a.as_posix()

    rendered = render_context_refs((ref,))
    assert f"in another project (`{work_dir_a.as_posix()}`)" in rendered
    assert f"1. Recorded state first: read `{work_dir_a.as_posix()}`" in rendered
    assert "meridian work show" not in rendered

    resolved = resolve_launch_inputs(
        authority_root=proj_b,
        project_state_dir=resolve_project_paths(proj_b).root_dir,
        context_refs=(ref,),
        reference_files=(),
    )
    assert resolved.effective_work_id is None
    assert resolved.context_work_id is None

    machine_ref = context_for_machine(proj_b, chat_a)
    assert machine_ref.work_dir is None
    assert machine_ref.work_id == "shared-slug"


def test_reused_checkout_path_omits_work_details_and_ssh_proof(tmp_path: Path) -> None:
    slot = tmp_path / "slot"
    slot.mkdir()
    (slot / "meridian.toml").write_text("[project]\nid = 'probe-a'\n", encoding="utf-8")
    root_a = runtime_root_for(slot)
    _create_work(slot, "shared-slug", goal="Goal from A")
    chat_a, _ = _create_primary_session(slot, root_a, work_id="shared-slug")

    # Move project A aside and put project B (with its own colliding work item) at A's old path.
    slot.rename(tmp_path / "proj-a-moved")
    slot.mkdir()
    (slot / "meridian.toml").write_text("[project]\nid = 'probe-b'\n", encoding="utf-8")
    _ = runtime_root_for(slot)
    _create_work(slot, "shared-slug", goal="Goal from B")

    ref = resolve_context_ref(slot, chat_a)
    assert ref.work_here is False
    assert ref.work_id == "shared-slug"
    assert ref.work_goal is None
    assert ref.work_dir is None
    assert ref.project_id is None

    rendered = render_context_refs((ref,))
    assert "Goal from B" not in rendered
    assert "Recorded state first" not in rendered
    assert "meridian work show" not in rendered

    resolved = resolve_launch_inputs(
        authority_root=slot,
        project_state_dir=resolve_project_paths(slot).root_dir,
        context_refs=(ref,),
        reference_files=(),
    )
    assert resolved.effective_work_id is None

    machine_ref = context_for_machine(slot, chat_a)
    assert machine_ref.work_dir is None
    assert machine_ref.project_id is None
    assert machine_ref.work_root is None
    assert machine_ref.work_commit is None


def test_from_inherits_launch_settings_and_respects_overrides(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    proj_a, root_a = _project(tmp_path, "proj-a")
    proj_b, _ = _project(tmp_path, "proj-b")
    wt = tmp_path / "wt-a"
    wt.mkdir()
    snap = LaunchPolicySnapshot(
        model="claude-sonnet-5-5",
        harness="claude",
        agent="explorer",
        agent_profile={"name": "explorer", "load_skills": ["code"]},
        skills=("code", "testing"),
        execution_policy=ResolvedExecutionPolicy(
            effort="high",
            approval="never",
            sandbox="workspace-write",
        ),
        model_selection_requested_token="sonnet",
        field_provenance={
            "agent_source": "cli",
            "model_source": "cli",
            "harness_source": "profile-default",
            "effort_source": "cli",
            "approval_source": "cli",
            "sandbox_source": "profile-default",
        },
    )
    spawn_id = str(
        spawn_store.start_spawn(
            root_a,
            chat_id=None,
            model="claude-sonnet-5-5",
            agent="explorer",
            harness="claude",
            skills=("code", "testing"),
            prompt="lead",
            kind="primary",
            control_root=proj_a.as_posix(),
            task_cwd=wt.as_posix(),
            launch_policy_snapshot=snap,
        ).spawn_id
    )
    chat_id = session_store.start_session(
        root_a,
        "claude",
        "native-inherit-1",
        "claude-sonnet-5-5",
        agent="explorer",
        skills=("code", "testing"),
        kind="primary",
        spawn_id=spawn_id,
        control_root=proj_a.as_posix(),
        task_cwd=wt.as_posix(),
    ).chat_id
    spawn_store.update_spawn(root_a, spawn_id, chat_id=chat_id)

    source = resolve_session_reference(proj_a, chat_id, launching="from")

    # 1. Primary --from: inherits requested settings only (drops profile-default sandbox/harness
    #    and carries no skills; only requested model token "sonnet" and explicit effort/approval).
    inherited = inherit_launch(
        _from_source(source),
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert inherited.overrides.agent == "explorer"
    assert inherited.overrides.model == "sonnet"
    assert inherited.overrides.harness is None
    assert inherited.overrides.effort == "high"
    assert inherited.overrides.approval == "never"
    assert inherited.overrides.sandbox is None
    assert inherited.fork_harness is None
    assert inherited.overrides.source_label == chat_id
    assert inherited.overrides.path == "from"
    assert inherited.overrides.skills == ()
    assert inherited.overrides.task_dir == wt.resolve().as_posix()
    assert inherited.task_dir == wt.resolve().as_posix()
    assert inherited.warnings == ()

    # 2. Child spawn --from: does NOT inherit source task_dir (uses parent's task dir),
    #    and records the ref the caller typed (spawn_id) as source_label.
    child = inherit_launch(
        _from_source(source),
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=spawn_id,
        surface="spawn",
    )
    assert child.overrides.agent == "explorer"
    assert child.overrides.model == "sonnet"
    assert child.overrides.source_label == spawn_id
    assert child.overrides.task_dir is None
    assert child.task_dir is None

    # 2b. Both primary and spawn forks keep the source's checkout, pin fork_harness (never in
    #     overrides.harness), and record the source's skills.
    forked_child = inherit_launch(
        source,
        LaunchFlags(),
        "fork",
        project_root=proj_a,
        source_ref=chat_id,
        surface="spawn",
    )
    assert forked_child.task_dir is not None
    assert Path(forked_child.task_dir).resolve() == wt.resolve()
    assert forked_child.fork_harness == "claude"
    assert forked_child.overrides.harness is None

    forked_primary = inherit_launch(
        source,
        LaunchFlags(),
        "fork",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert forked_primary.task_dir is not None
    assert Path(forked_primary.task_dir).resolve() == wt.resolve()
    assert forked_primary.fork_harness == "claude"
    assert forked_primary.overrides.harness is None
    assert forked_primary.overrides.skills == ("code", "testing")

    # 4. --fork-fresh records the skills too; policies.py loads them only for the same agent.
    fork_fresh = inherit_launch(
        source,
        LaunchFlags(),
        "fork-fresh",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert fork_fresh.overrides.agent == "explorer"
    assert fork_fresh.overrides.model == "sonnet"
    assert fork_fresh.fork_harness == "claude"
    assert fork_fresh.overrides.harness is None
    assert fork_fresh.overrides.effort == "high"
    assert fork_fresh.overrides.approval == "never"
    assert fork_fresh.overrides.sandbox is None
    assert fork_fresh.overrides.skills == ("code", "testing")
    assert fork_fresh.task_dir == wt.resolve().as_posix()

    # 5. Missing provenance (older snapshot): one reader rule means nothing was chosen
    #    explicitly, so --from carries nothing.
    no_prov_snap = LaunchPolicySnapshot(
        model="claude-sonnet-5-5",
        harness="agy",
        agent="explorer",
        skills=("code", "testing"),
        execution_policy=ResolvedExecutionPolicy(effort="high", approval="never"),
    )
    from dataclasses import replace

    no_prov_source = replace(source, source_launch_policy_snapshot=no_prov_snap, harness="agy")
    legacy = inherit_launch(
        _from_source(no_prov_source),
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="spawn",
    )
    assert legacy.overrides.agent is None
    assert legacy.overrides.model is None
    assert legacy.overrides.harness is None
    assert legacy.overrides.effort is None
    assert legacy.overrides.approval is None
    assert legacy.overrides.skills == ()

    # 6. Unknown inherited values in snapshots are dropped with warnings; yolo normalizes to never.
    unknown_snap = LaunchPolicySnapshot(
        model="claude-sonnet-5-5",
        harness="future-harness",
        agent="explorer",
        execution_policy=ResolvedExecutionPolicy(
            effort="ultra",
            approval="yolo",
            sandbox="galactic",
        ),
        field_provenance={
            "harness_source": "cli",
            "effort_source": "cli",
            "approval_source": "cli",
            "sandbox_source": "cli",
        },
    )
    unknown_source = replace(
        source, source_launch_policy_snapshot=unknown_snap, harness="future-harness"
    )
    sanitized = inherit_launch(
        _from_source(unknown_source),
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert sanitized.overrides.harness is None
    assert sanitized.overrides.effort is None
    assert sanitized.overrides.approval == "never"
    assert sanitized.overrides.sandbox is None
    assert any("future-harness" in w and chat_id in w for w in sanitized.warnings)
    assert any("ultra" in w and chat_id in w for w in sanitized.warnings)
    assert any("galactic" in w and chat_id in w for w in sanitized.warnings)

    # 7. Cross-project carries nothing; gone task_dir warns on --from and preserves path on
    #    --fork.
    assert resolve_from_source(proj_b, chat_id, resolve_context_ref(proj_b, chat_id)) is None

    # 8. Remote --from: same committed project carries explicit launch settings (no task_dir);
    #    different committed project, ad-hoc project, and older remote (launch_settings=None)
    #    carry nothing.
    proj_c = tmp_path / "proj-c"
    proj_c.mkdir()
    (proj_c / "meridian.toml").write_text("[project]\nid = 'shared-proj'\n", encoding="utf-8")
    root_c = runtime_root_for(proj_c)
    spawn_c = str(
        spawn_store.start_spawn(
            root_c,
            chat_id=None,
            model="claude-sonnet-5-5",
            agent="explorer",
            harness="claude",
            skills=("code", "testing"),
            prompt="lead",
            kind="primary",
            control_root=proj_c.as_posix(),
            task_cwd=wt.as_posix(),
            launch_policy_snapshot=snap,
        ).spawn_id
    )
    chat_c = session_store.start_session(
        root_c,
        "claude",
        "native-remote-1",
        "claude-sonnet-5-5",
        agent="explorer",
        skills=("code", "testing"),
        kind="primary",
        spawn_id=spawn_c,
        control_root=proj_c.as_posix(),
        task_cwd=wt.as_posix(),
    ).chat_id
    spawn_store.update_spawn(root_c, spawn_c, chat_id=chat_c)
    machine_ref = context_for_machine(proj_c, chat_c)
    assert machine_ref.launch_settings is not None
    assert machine_ref.launch_settings.agent == "explorer"
    assert machine_ref.launch_settings.model == "sonnet"
    assert machine_ref.launch_settings.effort == "high"
    assert machine_ref.launch_settings.approval == "never"
    assert machine_ref.launch_settings.sandbox is None
    assert "field_provenance" not in machine_ref.model_dump(mode="json")["launch_settings"]

    remote_ref = machine_ref.model_copy(update={"machine": "box-b"})
    same_remote_src = resolve_from_source(proj_c, f"box-b/{chat_c}", remote_ref)
    assert same_remote_src is not None
    same_remote = inherit_launch(
        same_remote_src,
        LaunchFlags(),
        "from",
        project_root=proj_c,
        source_ref=f"box-b/{chat_c}",
        surface="primary",
    )
    assert same_remote.overrides.agent == "explorer"
    assert same_remote.overrides.model == "sonnet"
    assert same_remote.overrides.effort == "high"
    assert same_remote.overrides.approval == "never"
    assert same_remote.overrides.sandbox is None
    assert same_remote.task_dir is None

    assert resolve_from_source(proj_b, f"box-b/{chat_c}", remote_ref) is None
    adhoc_remote_ref = context_for_machine(proj_a, chat_id).model_copy(update={"machine": "box-b"})
    assert resolve_from_source(proj_a, f"box-b/{chat_id}", adhoc_remote_ref) is None

    older_remote_ref = remote_ref.model_copy(update={"launch_settings": None})
    assert resolve_from_source(proj_c, f"box-b/{chat_c}", older_remote_ref) is None

    gone_dir = tmp_path / "gone-wt"
    gone_source = replace(source, source_execution_cwd=gone_dir.as_posix())
    gone_from = inherit_launch(
        _from_source(gone_source),
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert gone_from.task_dir is None
    assert any("no longer exists" in w for w in gone_from.warnings)

    gone_fork = inherit_launch(
        gone_source,
        LaunchFlags(),
        "fork",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert gone_fork.task_dir == gone_dir.as_posix()
    assert gone_fork.warnings == ()


def _from_source(source: ResolvedSessionReference) -> FromSource:
    """A local same-project source as ``resolve_from_source`` projects it."""
    return FromSource(
        settings=source_launch_settings(source),
        harness=source.harness,
        execution_cwd=source.source_execution_cwd,
    )


def _write_agent(project_root: Path, name: str) -> None:
    agent_dir = project_root / ".mars" / "agents"
    agent_dir.mkdir(parents=True, exist_ok=True)
    (agent_dir / f"{name}.md").write_text(f"---\nname: {name}\n---\n", encoding="utf-8")


def _mars_args(request: bundle_adapter.BundleRequest) -> list[str]:
    command = bundle_adapter._build_bundle_command(request, mars_location(request.project_root))
    return [
        part for arg in command for part in (arg.split("=", 1) if arg.startswith("--") else [arg])
    ]


def test_policy_delegates_inherited_ranking_to_mars(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Mars is the single ranker for inherited model/harness/effort/approval/sandbox."""
    monkeypatch.setenv("MERIDIAN_HOME", (tmp_path / "home").as_posix())
    proj, root = _project(tmp_path, "proj-rank")
    for agent_name in ("alpha", "reviewer", "default-agent", "inbox-router"):
        _write_agent(proj, agent_name)

    snap = LaunchPolicySnapshot(
        model="claude-sonnet-5-5",
        harness="claude",
        agent="alpha",
        skills=("code", "testing"),
        execution_policy=ResolvedExecutionPolicy(
            effort="high",
            approval="never",
            sandbox="danger-full-access",
        ),
        model_selection_requested_token="sonnet",
        field_provenance={
            "agent_source": "cli",
            "model_source": "cli",
            "harness_source": "cli",
            "effort_source": "cli",
            "approval_source": "cli",
            "sandbox_source": "cli",
        },
    )
    spawn_id = str(
        spawn_store.start_spawn(
            root,
            chat_id="c-rank-init",
            model="claude-sonnet-5-5",
            agent="alpha",
            harness="claude",
            skills=("code", "testing"),
            prompt="lead",
            kind="primary",
            control_root=proj.as_posix(),
            task_cwd=proj.as_posix(),
            launch_policy_snapshot=snap,
        ).spawn_id
    )
    chat_id = session_store.start_session(
        root,
        "claude",
        "native-rank-1",
        "claude-sonnet-5-5",
        agent="alpha",
        skills=("code", "testing"),
        kind="primary",
        spawn_id=spawn_id,
        control_root=proj.as_posix(),
        task_cwd=proj.as_posix(),
    ).chat_id
    spawn_store.update_spawn(root, spawn_id, chat_id=chat_id)
    source = resolve_session_reference(proj, chat_id, launching="from")
    registry = get_default_harness_registry()
    catalog = CatalogSession(proj)

    # 1. New -a reviewer: Mars receives below-profile rank, and Mars's profile sandbox/approval
    #    are NOT overwritten by inherited danger-full-access/never.
    inh_new = inherit_launch(
        _from_source(source),
        LaunchFlags(),
        "from",
        project_root=proj,
        source_ref=chat_id,
        surface="primary",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-opus-5",
        model_token="opus",
        harness=HarnessId.CLAUDE,
        execution_policy=ResolvedExecutionPolicy(
            effort="low", approval="confirm", sandbox="read-only"
        ),
        provenance={
            "model_source": "profile-default",
            "harness_source": "provider",
            "effort_source": "profile-default",
            "approval_source": "profile-default",
            "sandbox_source": "profile-default",
        },
    )
    resolved = resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.PRIMARY,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(agent="reviewer"), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_new.overrides,
        )
    )
    assert resolved.execution_policy.sandbox == "read-only"
    assert resolved.execution_policy.approval == "confirm"
    assert resolved.field_provenance.sandbox_source == ProvenanceLevel.PROFILE_DEFAULT
    assert resolved.field_provenance.approval_source == ProvenanceLevel.PROFILE_DEFAULT
    args = _mars_args(reqs[-1])
    assert "--inherited-rank" in args
    assert args[args.index("--inherited-rank") + 1] == "below-profile"
    assert "--inherited-sandbox" in args
    assert "--sandbox" not in args
    assert "--approval" not in args
    assert "--model" not in args

    # 2. Same-agent --from: Mars receives above-profile rank and inherited provenance flows through.
    inh_same = inherit_launch(
        _from_source(source),
        LaunchFlags(),
        "from",
        project_root=proj,
        source_ref=chat_id,
        surface="primary",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-sonnet-5-5",
        model_token="sonnet",
        harness=HarnessId.CLAUDE,
        execution_policy=ResolvedExecutionPolicy(
            effort="high", approval="never", sandbox="danger-full-access"
        ),
        provenance={
            "model_source": "inherited",
            "harness_source": "inherited",
            "effort_source": "inherited",
            "approval_source": "inherited",
            "sandbox_source": "inherited",
        },
    )
    resolved_same = resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.PRIMARY,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_same.overrides,
        )
    )
    assert resolved_same.field_provenance.model_source == ProvenanceLevel.INHERITED
    assert resolved_same.field_provenance.sandbox_source == ProvenanceLevel.INHERITED
    args = _mars_args(reqs[-1])
    assert args[args.index("--inherited-rank") + 1] == "above-profile"
    assert "--inherited-model" in args
    assert "--model" not in args
    assert any(
        w.code == "inherited_launch_settings" and "model sonnet" in w.message
        for w in resolved_same.warnings
    )

    # 2b. An agent-less source forked where a default agent is configured: the default agent is
    #     config, not a new -a, so the source's choices stay above its profile and skills carry.
    from dataclasses import replace

    inh_agentless = inherit_launch(
        replace(source, source_agent=None),
        LaunchFlags(),
        "fork",
        project_root=proj,
        source_ref=chat_id,
        surface="primary",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch, model="claude-sonnet-5-5", harness=HarnessId.CLAUDE
    )
    resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.PRIMARY,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(agent="default-agent"),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_agentless.overrides,
        )
    )
    args = _mars_args(reqs[-1])
    assert args[args.index("--agent") + 1] == "default-agent"
    assert args[args.index("--inherited-rank") + 1] == "above-profile"
    assert "code" in reqs[-1].extra_skills

    # 3. Missing source agent: --from warns and retries with configured default, keeping the
    #    single above-profile rank (no -a was typed) and dropping fork skills; --fork fails with
    #    the --fork-fresh hint.

    missing_source = replace(source, source_agent="gone-agent")
    inh_missing_from = inherit_launch(
        missing_source,
        LaunchFlags(),
        "from",
        project_root=proj,
        source_ref=chat_id,
        surface="primary",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-opus-5",
        harness=HarnessId.CLAUDE,
        provenance={"model_source": "profile-default", "harness_source": "provider"},
    )
    resolved_fallback = resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.PRIMARY,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(agent="default-agent"),
            config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
            harness_registry=registry,
            inherited_overrides=inh_missing_from.overrides,
        )
    )
    assert len(reqs) == 2
    assert reqs[0].agent == "gone-agent"
    assert reqs[1].agent == "default-agent"
    assert reqs[1].inherited_rank == "above-profile"
    assert reqs[1].extra_skills == ()
    assert any(
        "gone-agent" in w.message and "falling back" in w.message
        for w in resolved_fallback.warnings
    )

    inh_missing_fork = inherit_launch(
        missing_source,
        LaunchFlags(),
        "fork",
        project_root=proj,
        source_ref=chat_id,
        surface="primary",
    )
    with pytest.raises(FileNotFoundError, match=r"--fork-fresh .* -a <agent>"):
        resolve_launch_policy(
            SurfacePolicyInput(
                surface=LaunchCompositionSurface.PRIMARY,
                catalog=catalog,
                mars_agents=None,
                layers=(
                    RuntimeOverrides(harness=inh_missing_fork.fork_harness),
                    RuntimeOverrides(),
                ),
                config_overrides=RuntimeOverrides(agent="default-agent"),
                config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
                harness_registry=registry,
                inherited_overrides=inh_missing_fork.overrides,
            )
        )

    # 4. spawn --from <agy> leaves agy eligible by default, and passes --exclude-harness agy
    #    when [spawn] deny_headless_harnesses excludes it (#1351).
    agy_snap = snap.model_copy(update={"harness": "agy"})
    agy_source = replace(source, source_launch_policy_snapshot=agy_snap, harness="agy")
    inh_agy = inherit_launch(
        agy_source,
        LaunchFlags(),
        "from",
        project_root=proj,
        source_ref=chat_id,
        surface="spawn",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="gemini-4-neon",
        harness=HarnessId.AGY,
        provenance={"model_source": "inherited", "harness_source": "inherited"},
    )
    resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.SPAWN_PREPARE,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_agy.overrides,
        )
    )
    args = _mars_args(reqs[-1])
    assert "--exclude-harness" not in args
    assert "--inherited-harness" in args
    assert args[args.index("--inherited-harness") + 1] == "agy"

    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-sonnet-5-5",
        harness=HarnessId.CLAUDE,
        provenance={"model_source": "profile-default", "harness_source": "provider"},
    )
    resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.SPAWN_PREPARE,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(deny_headless_harnesses=("agy",)),
            harness_registry=registry,
            inherited_overrides=inh_agy.overrides,
        )
    )
    args = _mars_args(reqs[-1])
    assert "--exclude-harness" in args
    assert args[args.index("--exclude-harness") + 1] == "agy"
    assert "--inherited-harness" in args
    assert args[args.index("--inherited-harness") + 1] == "agy"

    # 5. inbox-router: under above-profile (same agent), inherited suppresses [inbox.router];
    #    under below-profile (-a inbox-router), [inbox.router] beats inherited.
    monkeypatch.setattr(
        "meridian.lib.launch.policies.configured_agent_routing",
        lambda agent: (
            RuntimeOverrides(model="gpt-5", harness="codex", effort="low")
            if agent == "inbox-router"
            else RuntimeOverrides()
        ),
    )
    router_source = replace(source, source_agent="inbox-router")
    inh_router_same = inherit_launch(
        router_source,
        LaunchFlags(),
        "from",
        project_root=proj,
        source_ref=chat_id,
        surface="spawn",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="claude-sonnet-5-5",
        harness=HarnessId.CLAUDE,
        provenance={"model_source": "inherited", "harness_source": "inherited"},
    )
    resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.SPAWN_PREPARE,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_router_same.overrides,
        )
    )
    assert reqs[-1].inherited_rank == "above-profile"
    assert reqs[-1].model_override is None
    assert reqs[-1].harness_override is None
    assert reqs[-1].effort_override is None

    inh_router_switch = inherit_launch(
        _from_source(source),
        LaunchFlags(),
        "from",
        project_root=proj,
        source_ref=chat_id,
        surface="spawn",
    )
    reqs = stub_bundle_request_and_resolve(
        monkeypatch,
        model="gpt-5",
        harness=HarnessId.CODEX,
        provenance={"model_source": "cli", "harness_source": "cli"},
    )
    resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.SPAWN_PREPARE,
            catalog=catalog,
            mars_agents=None,
            layers=(RuntimeOverrides(agent="inbox-router"), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_router_switch.overrides,
        )
    )
    assert reqs[-1].inherited_rank == "below-profile"
    assert reqs[-1].model_override == "gpt-5"
    assert reqs[-1].harness_override == "codex"
    assert reqs[-1].effort_override == "low"

    # 6. Source with -a "" (agent_opt_out) carries no-profile on --from and --fork despite
    #    configured default agent; typed -a still overrides it.
    from dataclasses import replace

    opt_out_snap = snap.model_copy(update={"agent": None, "agent_opt_out": True})
    opt_out_source = replace(source, source_agent=None, source_launch_policy_snapshot=opt_out_snap)
    for path in ("from", "fork", "fork-fresh"):
        inh_opt_out = inherit_launch(
            opt_out_source,
            LaunchFlags(),
            path,
            project_root=proj,
            source_ref=chat_id,
            surface="primary",
        )
        assert inh_opt_out.overrides.agent is None
        assert inh_opt_out.overrides.agent_opt_out is True
        reqs = stub_bundle_request_and_resolve(
            monkeypatch,
            model="claude-sonnet-5-5",
            harness=HarnessId.CLAUDE,
            provenance={"model_source": "inherited"},
        )
        resolved_opt_out = resolve_launch_policy(
            SurfacePolicyInput(
                surface=LaunchCompositionSurface.PRIMARY,
                catalog=catalog,
                mars_agents=None,
                layers=(RuntimeOverrides(), RuntimeOverrides()),
                config_overrides=RuntimeOverrides(agent="default-agent"),
                config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
                harness_registry=registry,
                inherited_overrides=inh_opt_out.overrides,
            )
        )
        assert reqs[-1].agent is None
        assert resolved_opt_out.agent_opt_out is True
        assert any("agent none" in w.message for w in resolved_opt_out.warnings)

        # Typed -a wins over inherited agent_opt_out.
        reqs = stub_bundle_request_and_resolve(
            monkeypatch,
            model="claude-sonnet-5-5",
            harness=HarnessId.CLAUDE,
            provenance={"model_source": "inherited"},
        )
        resolved_override = resolve_launch_policy(
            SurfacePolicyInput(
                surface=LaunchCompositionSurface.PRIMARY,
                catalog=catalog,
                mars_agents=None,
                layers=(RuntimeOverrides(agent="reviewer"), RuntimeOverrides()),
                config_overrides=RuntimeOverrides(agent="default-agent"),
                config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
                harness_registry=registry,
                inherited_overrides=inh_opt_out.overrides,
            )
        )
        assert reqs[-1].agent == "reviewer"
        assert resolved_override.agent_opt_out is False

    # 7. Explicit --approval default carries on --from, --fork and --fork-fresh so a
    #    profile, overlay or [primary] approval cannot silently lower prompt safety.
    default_approval_snap = snap.model_copy(
        update={
            "execution_policy": ResolvedExecutionPolicy(
                effort="high",
                approval="default",
                sandbox="danger-full-access",
            ),
        }
    )
    default_approval_source = replace(source, source_launch_policy_snapshot=default_approval_snap)
    for path in ("from", "fork", "fork-fresh"):
        inh_input = (
            _from_source(default_approval_source) if path == "from" else default_approval_source
        )
        inh_default_approval = inherit_launch(
            inh_input,
            LaunchFlags(),
            path,
            project_root=proj,
            source_ref=chat_id,
            surface="primary",
        )
        assert inh_default_approval.overrides.approval == "default"
        reqs = stub_bundle_request_and_resolve(
            monkeypatch,
            model="claude-sonnet-5-5",
            harness=HarnessId.CLAUDE,
            execution_policy=ResolvedExecutionPolicy(approval="default"),
            provenance={"model_source": "inherited", "approval_source": "inherited"},
        )
        resolved_default_approval = resolve_launch_policy(
            SurfacePolicyInput(
                surface=LaunchCompositionSurface.PRIMARY,
                catalog=catalog,
                mars_agents=None,
                layers=(RuntimeOverrides(), RuntimeOverrides()),
                config_overrides=RuntimeOverrides(approval="never"),
                config=MeridianConfig(primary=PrimaryConfig(approval="never")),
                harness_registry=registry,
                inherited_overrides=inh_default_approval.overrides,
            )
        )
        args = _mars_args(reqs[-1])
        assert "--inherited-approval" in args
        assert args[args.index("--inherited-approval") + 1] == "default"
        assert resolved_default_approval.execution_policy.approval == "default"
