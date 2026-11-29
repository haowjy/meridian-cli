"""Which folder `--project <id>` picks from the folders recorded for it, and the display name
read from that folder."""

from pathlib import Path

import pytest

from meridian.lib.config.preserving_edit import set_project_id
from meridian.lib.state.project_identity import (
    ProjectLookupError,
    ProjectNames,
    find_project_root,
    get_committed_project_id,
    record_project_root,
)


def _checkout(
    path: Path, project_id: str, *, worktree_of: Path | None = None, name: str = ""
) -> Path:
    path.mkdir(parents=True)
    (path / "meridian.toml").write_text(
        f'[project]\nid = "{project_id}"\n{name}\n', encoding="utf-8"
    )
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


def test_a_worktree_shows_its_checkouts_name(tmp_path: Path) -> None:
    main = _checkout(tmp_path / "main", "proj")
    worktree = _checkout(tmp_path / "wt", "proj", worktree_of=main, name='name = "WT"')

    assert ProjectNames().of("proj", worktree) == "main"


def test_with_two_clones_a_worktree_shows_its_main_checkouts_name(tmp_path: Path) -> None:
    one = _checkout(tmp_path / "one", "proj", name='name = "First"')
    _checkout(tmp_path / "two", "proj")
    worktree = _checkout(tmp_path / "wt", "proj", worktree_of=one, name='name = "WT"')

    assert ProjectNames().of("proj", worktree) == "First"


def test_a_worktree_of_another_projects_checkout_shows_its_own_name(tmp_path: Path) -> None:
    other = _checkout(tmp_path / "other", "other-proj", name='name = "Other"')
    worktree = _checkout(tmp_path / "wt", "mine", worktree_of=other, name='name = "Mine"')

    assert ProjectNames().of("mine", worktree) == "Mine"


def test_with_two_clones_each_shows_its_own_name(tmp_path: Path) -> None:
    one = _checkout(tmp_path / "one", "proj", name='name = "  First  "')
    two = _checkout(tmp_path / "two", "proj")
    names = ProjectNames()

    assert (names.of("proj", one), names.of("proj", two)) == ("First", "two")


@pytest.mark.parametrize(
    "value", ["42", '"  "', '"a\\u009bb"', '"a\\u2028b"', '"a\\u202eb"', f'"{"x" * 101}"']
)
def test_a_bad_name_shows_the_folder_name(tmp_path: Path, value: str) -> None:
    root = _checkout(tmp_path / "main", "proj", name=f"name = {value}")

    assert ProjectNames().of("proj", root) == "main"


def test_adding_the_id_keeps_the_name(tmp_path: Path) -> None:
    config = tmp_path / "meridian.toml"
    config.write_text(
        set_project_id('[project]\nname = "Kept"\n', "proj", config_path=config),
        encoding="utf-8",
    )

    assert get_committed_project_id(tmp_path) == "proj"
    assert ProjectNames().of("proj", tmp_path) == "Kept"
