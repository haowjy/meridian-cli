from __future__ import annotations

from pathlib import Path

import pytest
from pytest import MonkeyPatch

from meridian.lib.ops.context import WorkPathInput, work_path_sync


def _setup_ambient_project(tmp_path: Path, monkeypatch: MonkeyPatch) -> Path:
    project_root = tmp_path / "repo"
    project_root.mkdir(parents=True)
    (project_root / "meridian.toml").write_text(
        '[project]\nid = "proj-work-path"\n', encoding="utf-8"
    )

    monkeypatch.setenv("MERIDIAN_PROJECT_DIR", project_root.as_posix())
    monkeypatch.setenv("MERIDIAN_SPAWN_ID", "p42")
    monkeypatch.delenv("MERIDIAN_ACTIVE_WORK_ID", raising=False)
    monkeypatch.delenv("MERIDIAN_ACTIVE_WORK_DIR", raising=False)
    monkeypatch.delenv("MERIDIAN_CHAT_ID", raising=False)
    return project_root


@pytest.mark.parametrize(
    ("relpath", "error"),
    [
        pytest.param("../escape.md", "escapes scope directory", id="escapes"),
        pytest.param("/tmp/abs.md", "must be relative", id="posix-absolute"),
        pytest.param(r"\rooted.md", "must be relative", id="windows-rooted"),
        pytest.param("C:relative.md", "must be relative", id="windows-drive-relative"),
    ],
)
def test_work_path_rejects_paths_outside_scope(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
    relpath: str,
    error: str,
) -> None:
    _setup_ambient_project(tmp_path, monkeypatch)

    with pytest.raises(ValueError, match=error):
        work_path_sync(WorkPathInput(relpath=relpath))
