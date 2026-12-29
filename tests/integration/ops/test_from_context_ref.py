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
    InheritPath,
    inherited_overrides,
    resolve_fork_launch,
    resolve_from_launch,
    source_launch_settings,
)
from meridian.lib.launch.launch_types import ProvenanceLevel
from meridian.lib.launch.policies import SurfacePolicyInput, resolve_launch_policy
from meridian.lib.launch.request import InheritedOverrides, LaunchCompositionSurface
from meridian.lib.launch.resolution import resolve_launch_inputs
from meridian.lib.ops.default_agent import DefaultAgent, spawn_default_agent
from meridian.lib.ops.reference import (
    ResolvedSessionReference,
    resolve_session_reference,
)
from meridian.lib.ops.relocate_gate import RelocateStop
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
    native_store = root_a / "native-claude"
    native_store.mkdir(parents=True)
    (native_store / "rollout-native-inherit-1.jsonl").write_text(
        '{"type": "agent-setting", "sessionId": "native-inherit-1"}\n'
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
        native_store=native_store.as_posix(),
    ).chat_id
    spawn_store.update_spawn(root_a, spawn_id, chat_id=chat_id)

    source = resolve_session_reference(proj_a, chat_id, launching="from")

    # 1. --from: inherits requested settings only (drops profile-default sandbox/harness
    #    and carries no skills; only requested model token "sonnet" and explicit effort/approval).
    #    Task-dir existence and precedence live in resolve_launch_inputs (primary passes
    #    from_task_dir; spawn omits it so it keeps its parent's task dir).
    inherited = resolve_from_launch(proj_a, chat_id, resolve_context_ref(proj_a, chat_id))
    assert inherited is not None
    assert inherited.overrides.agent == "explorer"
    assert inherited.overrides.model == "sonnet"
    assert inherited.overrides.harness is None
    assert inherited.overrides.effort == "high"
    assert inherited.overrides.approval == "never"
    assert inherited.overrides.sandbox is None
    assert inherited.overrides.source_label == chat_id
    assert inherited.overrides.path == "from"
    assert inherited.overrides.skills == ()
    assert inherited.task_dir == wt.as_posix()
    assert inherited.warnings == ()

    primary_inputs = resolve_launch_inputs(
        authority_root=proj_a,
        project_state_dir=resolve_project_paths(proj_a).root_dir,
        context_refs=(),
        reference_files=(),
        from_task_dir=inherited.task_dir,
        from_source_label=chat_id,
    )
    assert primary_inputs.inherited_from_task_dir == wt.resolve()
    assert primary_inputs.directory_context.logical_task_cwd == wt.resolve()
    assert primary_inputs.warnings == ()

    # 2. Child spawn --from records the ref the caller typed (spawn_id) as source_label;
    #    spawn does not pass from_task_dir to resolve_launch_inputs.
    child = resolve_from_launch(proj_a, spawn_id, resolve_context_ref(proj_a, spawn_id))
    assert child is not None
    assert child.overrides.agent == "explorer"
    assert child.overrides.model == "sonnet"
    assert child.overrides.source_label == spawn_id

    # 2b. Forks keep the source's checkout, pin its harness (never in overrides.harness),
    #     and record the source's skills.
    forked = resolve_fork_launch(proj_a, chat_id)
    assert forked.task_dir is not None
    assert Path(forked.task_dir).resolve() == wt.resolve()
    assert forked.harness == "claude"
    assert forked.session.continue_harness == "claude"
    assert forked.overrides.harness is None
    assert forked.overrides.skills == ("code", "testing")
    with pytest.raises(ValueError, match="Cannot fork across harnesses"):
        resolve_fork_launch(proj_a, chat_id, explicit_harness="codex")

    # 4. --fork-fresh records the skills too; policies.py loads them only for the same agent.
    fork_fresh = resolve_fork_launch(proj_a, chat_id, fork_fresh=True)
    assert fork_fresh.overrides.path == "fork-fresh"
    assert fork_fresh.overrides.agent == "explorer"
    assert fork_fresh.overrides.model == "sonnet"
    assert fork_fresh.harness == "claude"
    assert fork_fresh.overrides.harness is None
    assert fork_fresh.overrides.effort == "high"
    assert fork_fresh.overrides.approval == "never"
    assert fork_fresh.overrides.sandbox is None
    assert fork_fresh.overrides.skills == ("code", "testing")
    assert fork_fresh.task_dir == wt.as_posix()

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
    legacy = _inherited(no_prov_source, "from", chat_id)
    assert legacy.agent is None
    assert legacy.model is None
    assert legacy.harness is None
    assert legacy.effort is None
    assert legacy.approval is None
    assert legacy.skills == ()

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
    sanitized, sanitized_warnings = inherited_overrides(
        "from", chat_id, source_launch_settings(unknown_source)
    )
    assert sanitized.harness is None
    assert sanitized.effort is None
    assert sanitized.approval == "never"
    assert sanitized.sandbox is None
    assert any("future-harness" in w and chat_id in w for w in sanitized_warnings)
    assert any("ultra" in w and chat_id in w for w in sanitized_warnings)
    assert any("galactic" in w and chat_id in w for w in sanitized_warnings)

    # 7. Cross-project carries nothing; gone task_dir warns in resolve_launch_inputs on --from
    #    and preserves path on --fork.
    assert resolve_from_launch(proj_b, chat_id, resolve_context_ref(proj_b, chat_id)) is None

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
    same_remote = resolve_from_launch(proj_c, f"box-b/{chat_c}", remote_ref)
    assert same_remote is not None
    assert same_remote.overrides.agent == "explorer"
    assert same_remote.overrides.model == "sonnet"
    assert same_remote.overrides.effort == "high"
    assert same_remote.overrides.approval == "never"
    assert same_remote.overrides.sandbox is None
    assert same_remote.task_dir is None

    assert resolve_from_launch(proj_b, f"box-b/{chat_c}", remote_ref) is None
    adhoc_remote_ref = context_for_machine(proj_a, chat_id).model_copy(update={"machine": "box-b"})
    assert resolve_from_launch(proj_a, f"box-b/{chat_id}", adhoc_remote_ref) is None

    older_remote_ref = remote_ref.model_copy(update={"launch_settings": None})
    assert resolve_from_launch(proj_c, f"box-b/{chat_c}", older_remote_ref) is None

    # A gone source checkout: --from warns and uses the default; --fork refuses.
    wt.rmdir()
    gone_inputs = resolve_launch_inputs(
        authority_root=proj_a,
        project_state_dir=resolve_project_paths(proj_a).root_dir,
        context_refs=(),
        reference_files=(),
        from_task_dir=wt.as_posix(),
        from_source_label=chat_id,
    )
    assert gone_inputs.inherited_from_task_dir is None
    assert any("no longer exists" in w for w in gone_inputs.warnings)
    with pytest.raises(RelocateStop, match="task_dir does not exist"):
        resolve_fork_launch(proj_a, chat_id)
    assert (
        resolve_fork_launch(proj_a, chat_id, explicit_task_dir=proj_a.as_posix()).task_dir is None
    )


def _inherited(
    source: ResolvedSessionReference, path: InheritPath, source_label: str
) -> InheritedOverrides:
    """The overrides ``resolve_from_launch`` or ``resolve_fork_launch`` build for *source*."""
    snapshot = source.source_launch_policy_snapshot
    skills = snapshot.skills if path != "from" and snapshot is not None else ()
    overrides, _ = inherited_overrides(
        path,
        source_label,
        source_launch_settings(source, pin_identity=path == "fork"),
        skills=skills,
    )
    return overrides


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
    inh_new = _inherited(source, "from", chat_id)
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
            layers=(RuntimeOverrides(agent="reviewer"), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_new,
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
    inh_same = _inherited(source, "from", chat_id)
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
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_same,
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

    # 2b. An agent-less source forked where a default agent is configured keeps "no agent"
    #     (continuing a conversation built without an agent) and keeps its skills; --fork-fresh
    #     on the same source picks up the configured default agent without carrying skills onto it.
    from dataclasses import replace

    inh_agentless = _inherited(replace(source, source_agent=None), "fork", chat_id)
    reqs = stub_bundle_request_and_resolve(
        monkeypatch, model="claude-sonnet-5-5", harness=HarnessId.CLAUDE
    )
    resolved_agentless = resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.PRIMARY,
            catalog=catalog,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            default_agent=lambda: DefaultAgent(agent="default-agent", source="file"),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_agentless,
        )
    )
    args = _mars_args(reqs[-1])
    assert "--agent" not in args
    assert reqs[-1].agent is None
    assert resolved_agentless.agent_opt_out is True
    assert args[args.index("--inherited-rank") + 1] == "above-profile"
    assert "code" in reqs[-1].extra_skills

    inh_agentless_fresh = _inherited(replace(source, source_agent=None), "fork-fresh", chat_id)
    reqs = stub_bundle_request_and_resolve(
        monkeypatch, model="claude-sonnet-5-5", harness=HarnessId.CLAUDE
    )
    resolve_launch_policy(
        SurfacePolicyInput(
            surface=LaunchCompositionSurface.PRIMARY,
            catalog=catalog,
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            default_agent=lambda: DefaultAgent(agent="default-agent", source="file"),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_agentless_fresh,
        )
    )
    assert reqs[-1].agent == "default-agent"
    assert reqs[-1].extra_skills == ()

    # 2c. MERIDIAN_AGENT is that default, not a typed -a: --fork keeps the source's agent, or
    #     none, on both surfaces, and a source it named passes no agent to --fork-fresh.
    env_snap = snap.model_copy(
        update={"field_provenance": {**snap.field_provenance, "agent_source": "env"}}
    )
    env_source = replace(source, source_launch_policy_snapshot=env_snap)
    for surface in (LaunchCompositionSurface.PRIMARY, LaunchCompositionSurface.SPAWN_PREPARE):
        for forked, path, expected in (
            (source, "fork", source.source_agent),
            (replace(source, source_agent=None), "fork", None),
            (env_source, "fork-fresh", "default-agent"),
        ):
            reqs = stub_bundle_request_and_resolve(
                monkeypatch, model="claude-sonnet-5-5", harness=HarnessId.CLAUDE
            )
            resolve_launch_policy(
                SurfacePolicyInput(
                    surface=surface,
                    catalog=catalog,
                    layers=(RuntimeOverrides(), RuntimeOverrides(agent="default-agent")),
                    config_overrides=RuntimeOverrides(),
                    default_agent=lambda: spawn_default_agent("default-agent"),
                    config=MeridianConfig(),
                    harness_registry=registry,
                    inherited_overrides=_inherited(forked, path, chat_id),
                )
            )
            assert reqs[-1].agent == expected

    # 3. Missing source agent: --from warns and retries with configured default, keeping the
    #    single above-profile rank (no -a was typed) and dropping fork skills; --fork fails with
    #    the --fork-fresh hint.

    missing_source = replace(source, source_agent="gone-agent")
    inh_missing_from = _inherited(missing_source, "from", chat_id)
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
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            default_agent=lambda: DefaultAgent(agent="default-agent", source="file"),
            config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
            harness_registry=registry,
            inherited_overrides=inh_missing_from,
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

    inh_missing_fork = _inherited(missing_source, "fork", chat_id)
    with pytest.raises(FileNotFoundError, match=r"--fork-fresh .* -a <agent>"):
        resolve_launch_policy(
            SurfacePolicyInput(
                surface=LaunchCompositionSurface.PRIMARY,
                catalog=catalog,
                layers=(
                    RuntimeOverrides(harness=missing_source.harness),
                    RuntimeOverrides(),
                ),
                config_overrides=RuntimeOverrides(),
                default_agent=lambda: DefaultAgent(agent="default-agent", source="file"),
                config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
                harness_registry=registry,
                inherited_overrides=inh_missing_fork,
            )
        )

    # 4. spawn --from <agy> leaves agy eligible by default, and passes --exclude-harness agy
    #    when [spawn] deny_headless_harnesses excludes it (#1351).
    agy_snap = snap.model_copy(update={"harness": "agy"})
    agy_source = replace(source, source_launch_policy_snapshot=agy_snap, harness="agy")
    inh_agy = _inherited(agy_source, "from", chat_id)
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
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_agy,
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
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(deny_headless_harnesses=("agy",)),
            harness_registry=registry,
            inherited_overrides=inh_agy,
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
    inh_router_same = _inherited(router_source, "from", chat_id)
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
            layers=(RuntimeOverrides(), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_router_same,
        )
    )
    assert reqs[-1].inherited_rank == "above-profile"
    assert reqs[-1].model_override is None
    assert reqs[-1].harness_override is None
    assert reqs[-1].effort_override is None

    inh_router_switch = _inherited(source, "from", chat_id)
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
            layers=(RuntimeOverrides(agent="inbox-router"), RuntimeOverrides()),
            config_overrides=RuntimeOverrides(),
            config=MeridianConfig(),
            harness_registry=registry,
            inherited_overrides=inh_router_switch,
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
        inh_opt_out = _inherited(opt_out_source, path, chat_id)
        assert inh_opt_out.agent is None
        assert inh_opt_out.agent_opt_out is True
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
                layers=(RuntimeOverrides(), RuntimeOverrides()),
                config_overrides=RuntimeOverrides(),
                default_agent=lambda: DefaultAgent(agent="default-agent", source="file"),
                config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
                harness_registry=registry,
                inherited_overrides=inh_opt_out,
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
                layers=(RuntimeOverrides(agent="reviewer"), RuntimeOverrides()),
                config_overrides=RuntimeOverrides(),
                default_agent=lambda: DefaultAgent(agent="default-agent", source="file"),
                config=MeridianConfig(primary=PrimaryConfig(agent="default-agent")),
                harness_registry=registry,
                inherited_overrides=inh_opt_out,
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
        inh_default_approval = _inherited(default_approval_source, path, chat_id)
        assert inh_default_approval.approval == "default"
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
                layers=(RuntimeOverrides(), RuntimeOverrides()),
                config_overrides=RuntimeOverrides(approval="never"),
                config=MeridianConfig(primary=PrimaryConfig(approval="never")),
                harness_registry=registry,
                inherited_overrides=inh_default_approval,
            )
        )
        args = _mars_args(reqs[-1])
        assert "--inherited-approval" in args
        assert args[args.index("--inherited-approval") + 1] == "default"
        assert resolved_default_approval.execution_policy.approval == "default"
