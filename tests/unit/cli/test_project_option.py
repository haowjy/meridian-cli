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


def test_another_project_is_named_with_its_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    there = tmp_path / "there"
    there.mkdir()
    (there / "meridian.toml").write_text('[project]\nid = "proj"\n', encoding="utf-8")
    record_project_root(there, "proj")
    monkeypatch.chdir(tmp_path)
    monkeypatch.delenv("MERIDIAN_PROJECT_DIR", raising=False)
    _, options, _, _ = extract_global_options(["--project", "proj"])

    options = cli_main._resolve_named_project(options, "proj", None)

    assert options.project_named
    assert options.project_root == there.resolve()
