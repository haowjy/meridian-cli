from pathlib import Path

import pytest

from meridian.lib.config.workspace import resolve_workspace_snapshot
from meridian.lib.core.types import HarnessId
from meridian.lib.harness.registry import get_default_harness_registry
from meridian.lib.launch.request import (
    LaunchArgvIntent,
    LaunchCompositionSurface,
    LaunchRuntime,
    SpawnRequest,
)
from tests.support.launch import build_launch_context


@pytest.fixture(autouse=True)
def _clear_state_root_override(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("_MERIDIAN_RUNTIME_DIR", raising=False)


def _build_workspace_launch_context(
    *,
    project_root: Path,
    surface: LaunchCompositionSurface = LaunchCompositionSurface.DIRECT,
):
    request = SpawnRequest(
        model="gpt-5.4",
        harness=HarnessId.CODEX.value,
        prompt="hello",
    )
    runtime = LaunchRuntime(
        argv_intent=LaunchArgvIntent.SPEC_ONLY,
        composition_surface=surface,
        runtime_root=(project_root / ".meridian").as_posix(),
        project_paths_project_root=project_root.as_posix(),
        project_paths_execution_cwd=project_root.as_posix(),
    )
    return build_launch_context(
        spawn_id="p-workspace",
        request=request,
        runtime=runtime,
        harness_registry=get_default_harness_registry(),
        dry_run=True,
    )


def test_user_global_workspace_config_is_loaded_and_overridden_by_repo(
    tmp_path: Path,
    project_root: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    user_workspace_root = tmp_path / "user-workspace-root"
    user_workspace_root.mkdir()
    override_root = tmp_path / "repo-override-root"
    override_root.mkdir()
    user_config_path = tmp_path / "user-config.toml"
    user_config_path.write_text(
        f'[workspace.user_docs]\npath = "{user_workspace_root.as_posix()}"\n'
        f'[workspace.shared]\npath = "{user_workspace_root.as_posix()}"\n',
        encoding="utf-8",
    )
    (project_root / "meridian.toml").write_text(
        f'[workspace.shared]\npath = "{override_root.as_posix()}"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv("MERIDIAN_CONFIG", user_config_path.as_posix())

    snapshot = resolve_workspace_snapshot(project_root)
    runtime_ctx = _build_workspace_launch_context(project_root=project_root)

    assert snapshot.status == "present"
    by_name = {root.name: root for root in snapshot.roots}
    assert by_name["user_docs"].source == "user"
    assert by_name["user_docs"].resolved_path == user_workspace_root.resolve()
    assert by_name["shared"].source == "merged"
    assert by_name["shared"].resolved_path == override_root.resolve()
    projected = runtime_ctx.binding.run_params.projected_roots
    assert user_workspace_root.resolve() in projected
    assert override_root.resolve() in projected


def test_ambient_meridian_ref_dir_is_projected_when_present(
    tmp_path: Path,
    project_root: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    meridian_home = tmp_path / "meridian-home"
    ref_target = tmp_path / "cold-ref"
    ref_target.mkdir()
    meridian_home.mkdir()
    (meridian_home / "ref").symlink_to(ref_target)
    monkeypatch.setenv("MERIDIAN_HOME", meridian_home.as_posix())

    runtime_ctx = _build_workspace_launch_context(project_root=project_root)

    assert ref_target.resolve() in runtime_ctx.binding.run_params.projected_roots
    assert ref_target.resolve() in runtime_ctx.binding.run_params.workspace_roots
