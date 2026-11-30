"""`--project <id>`: its value is no command word, and it names a project apart from installing
a root."""

from pathlib import Path

import pytest

import meridian.cli.main as cli_main
from meridian.cli.bootstrap import first_positional_token
from meridian.cli.dispatch import extract_global_options
from meridian.lib.state.project_identity import record_project_root


def test_an_id_that_is_a_command_word_is_no_command() -> None:
    assert first_positional_token(["--project", "mars", "spawn", "list"]) == "spawn"


def _options(argv: list[str]):
    _, options, _, _ = extract_global_options(argv)
    return options


def _checkout(path: Path, project_id: str) -> Path:
    path.mkdir()
    (path / "meridian.toml").write_text(f'[project]\nid = "{project_id}"\n', encoding="utf-8")
    record_project_root(path, project_id)
    return path


def test_the_current_project_is_named_without_a_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    here = _checkout(tmp_path / "here", "proj")
    monkeypatch.chdir(here)
    monkeypatch.delenv("MERIDIAN_PROJECT_DIR", raising=False)

    options = cli_main._resolve_named_project(_options(["--project", "proj"]), "proj", None)

    assert options.project_named
    assert options.project_root is None


def test_another_project_is_named_with_its_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    there = _checkout(tmp_path / "there", "proj")
    monkeypatch.chdir(tmp_path)
    monkeypatch.delenv("MERIDIAN_PROJECT_DIR", raising=False)

    options = cli_main._resolve_named_project(_options(["--project", "proj"]), "proj", None)

    assert options.project_named
    assert options.project_root == there.resolve()
