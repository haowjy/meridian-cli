"""`init --link`: a value given to the flag is a link name, never the project path."""

from pathlib import Path

import pytest

from meridian.cli.init_link import split_init_link_and_path
from meridian.cli.main import app


@pytest.mark.parametrize(
    ("argv", "expected"),
    [
        (["--link=claude", "--link=folder"], (None, ["claude", "folder"])),
        (["--link", "claude", "--link", "./other"], (None, ["claude", "./other"])),
        (["--link", "claude", "folder"], ("folder", ["claude"])),
        (["--link", "claude", "--link", "codex", "./new"], ("./new", ["claude", "codex"])),
        (["--link", "claude", "codex"], (None, ["claude", "codex"])),
        (["proj", "--link", "claude", "./other"], ("proj", ["claude", "./other"])),
    ],
)
def test_only_an_extra_value_can_be_the_path(
    argv: list[str],
    expected: tuple[str | None, list[str]],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    (tmp_path / "folder").mkdir()
    monkeypatch.chdir(tmp_path)
    _, bound, _ = app.parse_args(["init", *argv], exit_on_error=False)
    path, link = (bound.arguments.get(name) for name in ("path", "link"))

    assert split_init_link_and_path(path, link) == expected
