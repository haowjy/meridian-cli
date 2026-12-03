# qa-validated: test-suite-redesign
"""Config initialization and runtime bootstrap tests."""

from pathlib import Path

import pytest
from cyclopts import App

from meridian.cli.config_cmd import register_config_commands
from meridian.cli.invocation import GlobalOptions, invocation_scope
from meridian.cli.output import OutputConfig
from meridian.lib.ops.config import (
    ConfigInitInput,
    config_init_sync,
    ensure_runtime_state_bootstrap_sync,
)
from meridian.lib.state.project_identity import resolve_project_identity
from tests.support.launch_paths import launch_paths


def test_config_init_creates_meridian_toml_and_is_idempotent(
    project_root: Path,
) -> None:
    config_path = project_root / "meridian.toml"

    first = config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))
    config_path.write_text("[defaults]\nmax_depth = 7\n", encoding="utf-8")
    second = config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))

    assert first.created is True
    assert second.created is False
    assert first.path == config_path.as_posix()
    assert second.path == config_path.as_posix()
    assert config_path.is_file()
    content = config_path.read_text(encoding="utf-8")
    assert content.startswith("[defaults]\nmax_depth = 7\n")
    assert "[project]" in content
    assert not (project_root / "mars.toml").exists()
    assert not (project_root / ".mars").exists()


def test_config_init_after_adhoc_use_starts_clean_and_reports_old_root(
    tmp_path: Path,
    project_root: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    user_state_root = tmp_path / "user-state"
    monkeypatch.setenv("MERIDIAN_HOME", user_state_root.as_posix())

    ensure_runtime_state_bootstrap_sync(project_root)
    adhoc_identity = resolve_project_identity(project_root)
    old_root = user_state_root / "projects" / adhoc_identity.id
    old_spawn = launch_paths(old_root, "p1").report
    old_spawn.parent.mkdir(parents=True)
    old_spawn.write_text("old scratch history\n", encoding="utf-8")

    result = config_init_sync(ConfigInitInput(project_root=project_root.as_posix()))
    committed_identity = resolve_project_identity(project_root)
    committed_root = user_state_root / "projects" / str(committed_identity.id)

    assert result.note == (f"earlier ad-hoc state at {old_root.as_posix()} is not carried over")
    assert result.format_text().endswith(f"note: {result.note}")
    assert committed_identity.tier == "committed"
    assert committed_identity.id != adhoc_identity.id
    assert list((committed_root / "spawns").iterdir()) == []
    assert old_spawn.read_text(encoding="utf-8") == "old scratch history\n"


@pytest.mark.parametrize("has_remote", [True, False], ids=["lazy-clone", "local-fallback"])
def test_runtime_bootstrap_resolves_git_context_paths(
    tmp_path: Path,
    project_root: Path,
    monkeypatch: pytest.MonkeyPatch,
    has_remote: bool,
) -> None:
    remote = "https://example.com/acme/context.git"
    clone_path = tmp_path / "clones" / "context"
    remote_setting = f'remote = "{remote}"\n' if has_remote else ""
    (project_root / "meridian.toml").write_text(
        "[context.work]\n"
        'source = "git"\n'
        f"{remote_setting}"
        'path = ".meridian/work"\n'
        'archive = ".meridian/archive/work"\n'
        "[context.kb]\n"
        'source = "git"\n'
        f"{remote_setting}"
        'path = ".meridian/kb"\n',
        encoding="utf-8",
    )

    def _resolve_clone_path(repo_url: str) -> Path:
        assert repo_url == remote
        assert has_remote, "bootstrap attempted to resolve a clone without a remote"
        return clone_path

    monkeypatch.setattr("meridian.lib.context.resolver.resolve_clone_path", _resolve_clone_path)
    ensure_runtime_state_bootstrap_sync(project_root)

    assert not clone_path.exists()
    if has_remote:
        assert not (project_root / ".meridian").exists()
    else:
        for path in ("work", "archive/work", "kb"):
            assert (project_root / ".meridian" / path).is_dir()


def test_config_init_cli_uses_inherited_project_root(
    tmp_path: Path,
    project_root: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cwd = tmp_path / "cwd"
    cwd.mkdir()
    monkeypatch.setenv("MERIDIAN_PROJECT_DIR", project_root.as_posix())
    monkeypatch.chdir(cwd)

    app = App()
    register_config_commands(app)
    with invocation_scope(GlobalOptions(output=OutputConfig(format="text"))):
        app(["init"], result_action="return_value")
    assert (project_root / "meridian.toml").is_file()
    assert not (cwd / "meridian.toml").exists()
    assert not (project_root / "mars.toml").exists()
