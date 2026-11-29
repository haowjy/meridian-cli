"""Which folder `--project <id>` picks from the folders recorded for it."""

from pathlib import Path

import pytest

from meridian.lib.state.project_identity import (
    ProjectLookupError,
    find_project_root,
    record_project_root,
)


def _checkout(path: Path, project_id: str, *, worktree_of: Path | None = None) -> Path:
    path.mkdir(parents=True)
    (path / "meridian.toml").write_text(f'[project]\nid = "{project_id}"\n', encoding="utf-8")
    if worktree_of is None:
        (path / ".git").mkdir()
    else:
        git_dir = worktree_of / ".git" / "worktrees" / path.name
        git_dir.mkdir(parents=True)
        (git_dir / "commondir").write_text("../..\n", encoding="utf-8")
        (path / ".git").write_text(f"gitdir: {git_dir}\n", encoding="utf-8")
    record_project_root(path, project_id)
    return path


def _find(project_id: str, current: Path) -> Path | None:
    return find_project_root(project_id, current_root=current, machine="this machine")


def test_picks_the_checkout_over_its_worktrees(tmp_path: Path) -> None:
    main = _checkout(tmp_path / "main", "proj")
    _checkout(tmp_path / "wt", "proj", worktree_of=main)

    assert _find("proj", tmp_path) == main.resolve()


def test_the_current_project_installs_nothing(tmp_path: Path) -> None:
    main = _checkout(tmp_path / "main", "proj")
    worktree = _checkout(tmp_path / "wt", "proj", worktree_of=main)

    assert _find("proj", worktree) is None


def test_two_clones_are_refused(tmp_path: Path) -> None:
    _checkout(tmp_path / "one", "proj")
    _checkout(tmp_path / "two", "proj")

    with pytest.raises(ProjectLookupError) as raised:
        _find("proj", tmp_path)
    assert raised.value.kind == "ambiguous"


def test_folders_that_no_longer_hold_the_project_are_skipped(tmp_path: Path) -> None:
    kept = _checkout(tmp_path / "kept", "proj")
    retargeted = _checkout(tmp_path / "retargeted", "proj")
    (retargeted / "meridian.toml").write_text('[project]\nid = "other"\n', encoding="utf-8")
    (_checkout(tmp_path / "deleted", "proj") / "meridian.toml").unlink()

    assert _find("proj", tmp_path) == kept.resolve()


def test_only_a_worktree_left_is_not_found(tmp_path: Path) -> None:
    main = _checkout(tmp_path / "main", "proj")
    _checkout(tmp_path / "wt", "proj", worktree_of=main)
    (main / "meridian.toml").unlink()

    with pytest.raises(ProjectLookupError) as raised:
        _find("proj", tmp_path)
    assert raised.value.kind == "not_found"


def test_a_worktree_whose_checkout_moved_is_no_checkout(tmp_path: Path) -> None:
    main = _checkout(tmp_path / "main", "proj")
    _checkout(tmp_path / "wt", "proj", worktree_of=main)
    main.rename(tmp_path / "moved")

    with pytest.raises(ProjectLookupError) as raised:
        _find("proj", tmp_path)
    assert raised.value.kind == "not_found"
