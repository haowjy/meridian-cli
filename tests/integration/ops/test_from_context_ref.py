"""Cross-project and same-project ``--from`` resolution and work-item inheritance."""

from pathlib import Path

from meridian.lib.core.context_ref import render_context_refs
from meridian.lib.launch.resolution import resolve_launch_inputs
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
    archived: bool = False,
) -> Path:
    state_dir = resolve_project_paths(project_root).root_dir
    work_repository.ensure_work_item_metadata(state_dir, work_id, goal=goal or None)
    if task_dir is not None:
        work_repository.update_work_item_task_dir(state_dir, work_id, task_dir=task_dir.as_posix())
    if archived:
        work_repository.archive_work_item(state_dir, work_id)
        work_dir = resolve_project_paths(project_root).work_archive_dir
        assert work_dir is not None
        return work_dir / work_id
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


def test_ownerless_cross_project_chat_does_not_borrow_destination_work(tmp_path: Path) -> None:
    proj_a, root_a = _project(tmp_path, "proj-a")
    _create_work(proj_a, "shared-slug", goal="Goal from A")
    chat_a = session_store.start_session(
        root_a,
        "codex",
        "native-ownerless",
        "test-model",
        kind="primary",
    ).chat_id
    session_store.set_work_attachments(root_a, {chat_a: "shared-slug"})

    proj_b, _ = _project(tmp_path, "proj-b")
    _create_work(proj_b, "shared-slug", goal="Goal from B")

    ref = resolve_context_ref(proj_b, chat_a)
    assert ref.work_here is False
    assert ref.work_id == "shared-slug"
    assert ref.work_goal is None
    assert ref.work_dir is None
    assert ref.project_id is None

    resolved = resolve_launch_inputs(
        authority_root=proj_b,
        project_state_dir=resolve_project_paths(proj_b).root_dir,
        context_refs=(ref,),
        reference_files=(),
    )
    assert resolved.effective_work_id is None


def test_unminted_source_toml_does_not_crash_from(tmp_path: Path) -> None:
    proj_a, root_a = _project(tmp_path, "proj-a")
    _create_work(proj_a, "feat-a", goal="Goal A")
    chat_a, _ = _create_primary_session(proj_a, root_a, work_id="feat-a")
    # Replace meridian.toml with an unminted one (no [project] id), making paths.work_dir None.
    (proj_a / "meridian.toml").write_text("[defaults]\n", encoding="utf-8")

    proj_b, _ = _project(tmp_path, "proj-b")
    ref = resolve_context_ref(proj_b, chat_a)
    assert ref.work_here is False
    assert ref.work_id == "feat-a"
    assert ref.work_goal is None
    assert ref.work_dir is None
    rendered = render_context_refs((ref,))
    assert f"meridian session log {chat_a} --tail 20" in rendered


def test_archived_work_item_resolves_to_archive_dir(tmp_path: Path) -> None:
    proj_a, root_a = _project(tmp_path, "proj-a")
    archived_dir = _create_work(proj_a, "done-item", goal="Finished goal", archived=True)
    chat_a, _ = _create_primary_session(proj_a, root_a, work_id="done-item")

    proj_b, _ = _project(tmp_path, "proj-b")
    ref = resolve_context_ref(proj_b, chat_a)
    assert ref.work_here is False
    assert ref.work_dir == archived_dir.as_posix()
    assert ref.work_goal == "Finished goal"


def test_context_for_machine_omits_work_dir_and_skips_unknown_checkout(tmp_path: Path) -> None:
    proj_a, root_a = _project(tmp_path, "proj-a")
    _create_work(proj_a, "feat-a", goal="Goal A")
    chat_a, _ = _create_primary_session(proj_a, root_a, work_id="feat-a")
    ownerless_a = session_store.start_session(
        root_a,
        "codex",
        "native-ownerless",
        "test-model",
        kind="primary",
    ).chat_id
    session_store.set_work_attachments(root_a, {ownerless_a: "feat-a"})

    proj_b, _ = _project(tmp_path, "proj-b")
    _create_work(proj_b, "feat-a", goal="Goal B")

    machine_ref = context_for_machine(proj_b, chat_a)
    assert machine_ref.work_dir is None
    assert machine_ref.work_id == "feat-a"

    ownerless_machine_ref = context_for_machine(proj_b, ownerless_a)
    assert ownerless_machine_ref.work_dir is None
    assert ownerless_machine_ref.work_root is None
    assert ownerless_machine_ref.work_commit is None
