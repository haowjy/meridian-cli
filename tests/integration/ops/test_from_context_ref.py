"""Cross-project and same-project ``--from`` resolution and work-item inheritance."""

from pathlib import Path

import pytest

from meridian.lib.catalog.mars_cli import MarsAgentNotFoundError
from meridian.lib.core.context_ref import render_context_refs
from meridian.lib.core.execution_policy import ResolvedExecutionPolicy
from meridian.lib.core.launch_policy_snapshot import LaunchPolicySnapshot
from meridian.lib.launch.inherit import LaunchFlags, inherit_launch
from meridian.lib.launch.resolution import resolve_launch_inputs
from meridian.lib.ops.reference import resolve_session_reference
from meridian.lib.ops.spawn.context_ref import context_for_machine, resolve_context_ref
from meridian.lib.state import session_store, spawn_store, work_repository
from meridian.lib.state.paths import resolve_project_paths
from meridian.lib.state.project_identity import ensure_project_identity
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

    from meridian.lib.ops.mars import MarsAgentLaunchDefaults

    def _fake_resolve(project_root: Path, name: str) -> Path:
        if name in ("explorer", "coder", "codex-only"):
            return project_root / ".mars" / "agents" / f"{name}.md"
        raise MarsAgentNotFoundError(
            "agent_not_found", f"agent `{name}` not found", project=project_root
        )

    def _fake_defaults(
        project_root: Path,
        name: str,
        exclude_harnesses: tuple[str, ...] = (),
    ) -> MarsAgentLaunchDefaults:
        del exclude_harnesses
        if name == "coder":
            return MarsAgentLaunchDefaults(has_model=True, has_effort=True)
        if name == "codex-only":
            return MarsAgentLaunchDefaults(harness="codex")
        if name == "explorer":
            return MarsAgentLaunchDefaults()
        raise MarsAgentNotFoundError(
            "agent_not_found", f"agent `{name}` not found", project=project_root
        )

    monkeypatch.setattr("meridian.lib.launch.inherit.mars_resolve_agent", _fake_resolve)
    monkeypatch.setattr("meridian.lib.launch.inherit.mars_agent_launch_defaults", _fake_defaults)

    source = resolve_session_reference(proj_a, chat_id, launching="from")

    # 1. Primary --from: inherits requested settings only (drops profile-default sandbox/harness
    #    and profile skill "code", keeping requested "testing" and requested model token "sonnet").
    inherited = inherit_launch(
        source,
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
    assert inherited.overrides.skills == ("testing",)
    assert inherited.overrides.source_label == chat_id
    assert inherited.overrides.task_dir == wt.resolve().as_posix()
    assert inherited.task_dir == wt.resolve().as_posix()
    assert inherited.warnings == ()

    # 2. Child spawn --from: does NOT inherit source task_dir (uses parent's task dir),
    #    and records the ref the caller typed (spawn_id) as source_label.
    child = inherit_launch(
        source,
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

    # 2b. Both primary and spawn forks keep the source's checkout as task_dir.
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

    # 3. Explicit -a naming a different agent drops fields declared by the new agent's profile
    #    (coder sets model and effort) while keeping unset ones (approval) and additive skills.
    overridden_agent = inherit_launch(
        source,
        LaunchFlags(agent="coder"),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert overridden_agent.overrides.agent is None
    assert overridden_agent.overrides.model is None
    assert overridden_agent.overrides.effort is None
    assert overridden_agent.overrides.approval == "never"
    assert overridden_agent.overrides.skills == ("testing",)
    assert overridden_agent.task_dir == wt.resolve().as_posix()

    # 3b. Cross-harness -a on --from skips the source model with a warning; on --fork-fresh the
    #     fork stays pinned to the source harness, so the source model still carries cleanly.
    cross_from = inherit_launch(
        source,
        LaunchFlags(agent="codex-only"),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert cross_from.overrides.model is None
    assert cross_from.overrides.harness is None
    assert any("skipped inherited model" in w for w in cross_from.warnings)

    cross_fork = inherit_launch(
        source,
        LaunchFlags(agent="codex-only"),
        "fork-fresh",
        project_root=proj_a,
        source_ref=chat_id,
        surface="primary",
    )
    assert cross_fork.overrides.harness == "claude"
    assert cross_fork.overrides.model == "sonnet"
    assert cross_fork.warnings == ()

    # 4. --fork-fresh carries the same set as --from (plus required fork harness).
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
    assert fork_fresh.overrides.harness == "claude"
    assert fork_fresh.overrides.effort == "high"
    assert fork_fresh.overrides.approval == "never"
    assert fork_fresh.overrides.sandbox is None
    assert fork_fresh.overrides.skills == ("testing",)
    assert fork_fresh.task_dir == wt.resolve().as_posix()

    # 5. Missing provenance (older snapshot / agy plugin row): carries agent and model only.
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
        no_prov_source,
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="spawn",
    )
    assert legacy.overrides.agent == "explorer"
    assert legacy.overrides.model == "claude-sonnet-5-5"
    assert legacy.overrides.harness is None
    assert legacy.overrides.effort is None
    assert legacy.overrides.approval is None
    assert legacy.overrides.skills == ()

    # 5b. A snapshot whose profile dict predates `load_skills`: the recorded profile text
    # names the profile's skills, so only the requested one carries.
    pre_load_skills_snap = source.source_launch_policy_snapshot
    assert pre_load_skills_snap is not None
    pre_load_skills_snap = pre_load_skills_snap.model_copy(
        update={
            "skills": ("code", "testing"),
            "agent_profile": {
                "name": "explorer",
                "raw_content": "---\nname: explorer\nskills: [code]\n---\nbody\n",
            },
        }
    )
    pre_load_skills = inherit_launch(
        replace(source, source_launch_policy_snapshot=pre_load_skills_snap),
        LaunchFlags(),
        "from",
        project_root=proj_a,
        source_ref=chat_id,
        surface="spawn",
    )
    assert pre_load_skills.overrides.skills == ("testing",)

    # 6. Missing profile warns and falls back; cross-project skips task_dir; gone task_dir warns.
    cross_source = replace(
        resolve_session_reference(proj_b, chat_id, launching="from"),
        source_agent="deleted-agent",
    )
    fallback = inherit_launch(
        cross_source,
        LaunchFlags(),
        "from",
        project_root=proj_b,
        source_ref=chat_id,
        surface="primary",
    )
    assert fallback.overrides.agent is None
    assert fallback.overrides.skills == ()
    assert fallback.task_dir is None
    assert any("deleted-agent" in w and "falling back" in w for w in fallback.warnings)

    gone_dir = tmp_path / "gone-wt"
    gone_source = replace(source, source_execution_cwd=gone_dir.as_posix())
    gone_from = inherit_launch(
        gone_source,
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
