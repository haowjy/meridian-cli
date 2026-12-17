"""CLI integration: TOML anchors identity but never gates command use."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from tests.support.cli import isolated_cli_env, run_meridian_in_process, run_meridian_subprocess
from tests.support.executables import prepend_fake_executables

NO_PROJECT_MSG = "No Meridian project found. Run from the project root or pass -C <path>."


def _run_meridian(
    args: list[str],
    *,
    cwd: Path,
    meridian_home: Path,
    inherited_project_root: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    env = isolated_cli_env(meridian_home)
    if inherited_project_root is not None:
        env["MERIDIAN_PROJECT_DIR"] = inherited_project_root.as_posix()
    return run_meridian_subprocess(cwd, env, *args)


@pytest.mark.integration
def test_hooks_commands_follow_cwd_instead_of_inherited_project_root(
    tmp_path: Path,
    meridian_home: Path,
) -> None:
    cwd_project = tmp_path / "cwd-project"
    inherited_project = tmp_path / "inherited-project"
    cwd_project.mkdir()
    inherited_project.mkdir()
    (cwd_project / "meridian.toml").write_text(
        '[[hooks]]\nname = "from-cwd"\nevent = "notify.manual"\nbuiltin = "notify"\n',
        encoding="utf-8",
    )
    (inherited_project / "meridian.toml").write_text(
        '[[hooks]]\nname = "from-env"\nevent = "notify.manual"\nbuiltin = "notify"\n',
        encoding="utf-8",
    )

    result = _run_meridian(
        ["hooks", "list"],
        cwd=cwd_project,
        meridian_home=meridian_home,
        inherited_project_root=inherited_project,
    )

    assert result.returncode == 0, result.stderr
    assert "from-cwd" in result.stdout
    assert "from-env" not in result.stdout


def _assert_project_initialized(project_root: Path) -> None:
    assert (project_root / "meridian.toml").is_file()
    assert "[project]" in (project_root / "meridian.toml").read_text(encoding="utf-8")
    assert not (project_root / ".meridian").exists()


def _assert_project_not_initialized(project_root: Path) -> None:
    assert not (project_root / "meridian.toml").exists()
    assert not (project_root / ".meridian").exists()


def _assert_adhoc_materialized(project_root: Path, meridian_home: Path) -> None:
    _assert_project_not_initialized(project_root)
    origins = list((meridian_home / "projects").glob("adhoc.*/origin.json"))
    assert len(origins) == 1
    assert project_root.resolve().as_posix() in origins[0].read_text(encoding="utf-8")


@pytest.fixture
def meridian_home(tmp_path: Path) -> Path:
    home = tmp_path / "meridian-home"
    home.mkdir()
    return home


@pytest.fixture
def cwd_without_project_id(tmp_path: Path) -> Path:
    bare_cwd = tmp_path / "no-project"
    bare_cwd.mkdir()
    return bare_cwd


@pytest.fixture
def cwd_with_mars_only(tmp_path: Path) -> Path:
    project_root = tmp_path / "mars-only"
    project_root.mkdir()
    (project_root / "mars.toml").write_text("[settings]\n", encoding="utf-8")
    return project_root


@pytest.mark.integration
@pytest.mark.parametrize(
    ("args", "expected", "forbidden"),
    [
        pytest.param(("spawn", "list"), (), (NO_PROJECT_MSG,), id="spawn-list"),
        pytest.param(
            ("context",),
            (
                "identity_tier: adhoc",
                "project_id: adhoc.no-project.",
                "project_identity_source: path",
                "mars_root:",
                "mars_scope: user",
            ),
            ("Mars roots:",),
            id="context",
        ),
        pytest.param(
            ("doctor",),
            (
                "identity_tier: adhoc",
                "project_state: no state here",
                "mars.kind: user",
            ),
            (),
            id="doctor",
        ),
    ],
)
def test_reads_do_not_materialize_adhoc_state(
    cwd_without_project_id: Path,
    meridian_home: Path,
    args: tuple[str, ...],
    expected: tuple[str, ...],
    forbidden: tuple[str, ...],
) -> None:
    result = run_meridian_in_process(cwd_without_project_id, isolated_cli_env(meridian_home), *args)

    assert result.returncode == 0, result.stderr or result.stdout
    for value in expected:
        assert value in result.stdout
    for value in forbidden:
        assert value not in result.stdout + result.stderr
    assert list(cwd_without_project_id.iterdir()) == []
    assert list(meridian_home.iterdir()) == []


@pytest.mark.integration
def test_hooks_run_creates_no_state_without_materialized_state(
    cwd_without_project_id: Path,
    meridian_home: Path,
) -> None:
    (meridian_home / "config.toml").write_text(
        '[[hooks]]\nname = "manual-test"\nevent = "spawn.finished"\ncommand = "true"\n',
        encoding="utf-8",
    )

    result = _run_meridian(
        ["hooks", "run", "manual-test"],
        cwd=cwd_without_project_id,
        meridian_home=meridian_home,
    )

    assert result.returncode == 0, result.stderr
    assert "exit_code: 0" in result.stdout
    assert not (meridian_home / "projects").exists()
    _assert_project_not_initialized(cwd_without_project_id)


@pytest.mark.integration
@pytest.mark.parametrize("explicit", [False, True], ids=["cwd", "explicit-file"])
def test_init_materializes_the_named_project(
    cwd_without_project_id: Path,
    meridian_home: Path,
    tmp_path: Path,
    explicit: bool,
) -> None:
    target = tmp_path / "target-project" if explicit else cwd_without_project_id
    args = (
        ("--mode", "human", "init", target.as_posix()) if explicit else ("--mode", "human", "init")
    )
    result = run_meridian_in_process(cwd_without_project_id, isolated_cli_env(meridian_home), *args)

    assert result.returncode == 0, result.stderr or result.stdout
    assert NO_PROJECT_MSG not in (result.stdout + result.stderr)
    _assert_project_initialized(target)
    if explicit:
        _assert_project_not_initialized(cwd_without_project_id)


@pytest.mark.integration
@pytest.mark.parametrize("mars_only", [False, True], ids=["bare", "mars-only"])
@pytest.mark.parametrize(
    "args",
    [
        ("--mode", "human", "--harness", "opencode", "--agent", "", "--dry-run"),
        ("--mode", "human", "--harness", "opencode", "spawn", "preview run", "--dry-run"),
    ],
    ids=["launch", "spawn"],
)
def test_dry_run_creates_neither_project_identity_nor_runtime(
    args: tuple[str, ...],
    mars_only: bool,
    cwd_without_project_id: Path,
    cwd_with_mars_only: Path,
    meridian_home: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cwd = cwd_with_mars_only if mars_only else cwd_without_project_id
    prepend_fake_executables(monkeypatch, tmp_path, "opencode")

    result = run_meridian_in_process(cwd, isolated_cli_env(meridian_home), *args)

    assert result.returncode == 0, result.stderr or result.stdout
    _assert_project_not_initialized(cwd)
    if mars_only:
        assert not (meridian_home / "projects").exists()
    else:
        assert not list((meridian_home / "projects").glob("adhoc.*"))


@pytest.mark.integration
def test_runtime_writes_materialize_adhoc_state_without_litter(
    cwd_without_project_id: Path,
    meridian_home: Path,
) -> None:
    result = _run_meridian(
        ["--mode", "human", "work", "start", "first work"],
        cwd=cwd_without_project_id,
        meridian_home=meridian_home,
    )

    assert result.returncode == 0, result.stderr
    assert NO_PROJECT_MSG not in (result.stdout + result.stderr)
    _assert_adhoc_materialized(cwd_without_project_id, meridian_home)

    listed = _run_meridian(
        ["--mode", "human", "work", "list"],
        cwd=cwd_without_project_id,
        meridian_home=meridian_home,
    )
    assert listed.returncode == 0, listed.stderr
    assert "first-work" in listed.stdout


@pytest.mark.integration
def test_materialization_notice_names_nearest_marked_ancestor(
    tmp_path: Path,
    meridian_home: Path,
) -> None:
    ancestor = tmp_path / "parent"
    project_root = ancestor / "scratch"
    project_root.mkdir(parents=True)
    (ancestor / "meridian.toml").write_text('[project]\nid = "parent-project"\n', encoding="utf-8")

    result = _run_meridian(
        ["--mode", "human", "work", "start", "first work"],
        cwd=project_root,
        meridian_home=meridian_home,
    )

    assert result.returncode == 0, result.stderr
    assert f"(nearest project: {ancestor.as_posix()})" in result.stderr
    assert list(project_root.iterdir()) == []

    second = _run_meridian(
        ["--mode", "human", "work", "switch", "first-work"],
        cwd=project_root,
        meridian_home=meridian_home,
    )
    assert second.returncode == 0, second.stderr
    assert "state is kept for this path only" not in second.stderr


@pytest.mark.integration
@pytest.mark.parametrize(
    "args",
    [
        ["--mode", "human", "config", "set", "defaults.max_depth", "7"],
        ["--mode", "human", "workspace", "init"],
    ],
)
def test_project_authoring_errors_without_a_marker(
    args: list[str],
    cwd_without_project_id: Path,
    meridian_home: Path,
) -> None:
    result = run_meridian_in_process(cwd_without_project_id, isolated_cli_env(meridian_home), *args)

    assert result.returncode == 1
    assert "no project config here; run 'meridian init'" in result.stderr
    _assert_project_not_initialized(cwd_without_project_id)
    assert list(meridian_home.iterdir()) == []
