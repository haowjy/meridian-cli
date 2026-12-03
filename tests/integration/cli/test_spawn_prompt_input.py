"""CLI integration coverage for explicit spawn prompt sources."""

from __future__ import annotations

import io
import json
import subprocess
import sys
from pathlib import Path

import pytest

from tests.conftest import posix_only
from tests.support.cli import fake_harness_project, run_meridian_in_process
from tests.support.process_observation import HANG_GUARD

_SPAWN = ("--harness", "codex", "spawn")
_DRY_RUN = ("-a", "", "--bg", "--dry-run", "--format", "json")
pytestmark = [pytest.mark.integration, posix_only]


def test_spawn_with_reference_does_not_read_silent_open_stdin(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    project, env = fake_harness_project(tmp_path, monkeypatch, "codex")
    reference = project / "reference.md"
    reference.write_text("Reference context.\n", encoding="utf-8")

    with subprocess.Popen(
        [sys.executable, "-m", "meridian", *_SPAWN, *_DRY_RUN, "-f", str(reference)],
        cwd=project,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as process:
        try:
            assert process.wait(timeout=HANG_GUARD) == 0
        finally:
            if process.poll() is None:
                process.kill()


@pytest.mark.parametrize(
    ("prompt_args", "stdin", "expected"),
    [
        pytest.param(
            ("--prompt-file", "-"),
            "Prompt supplied on stdin.\nSecond line.\n",
            "Prompt supplied on stdin.\nSecond line.",
            id="stdin",
        ),
        pytest.param(("-p", "list-agents"), "", "list-agents", id="explicit-subcommand-shape"),
        pytest.param(("wait?",), "", "wait?", id="positional"),
    ],
)
def test_spawn_resolves_prompt_sources(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    prompt_args: tuple[str, ...],
    stdin: str,
    expected: str,
) -> None:
    project, env = fake_harness_project(tmp_path, monkeypatch, "codex")
    with io.TextIOWrapper(io.BytesIO(stdin.encode())) as stream:
        result = run_meridian_in_process(
            project, env, *_SPAWN, *prompt_args, *_DRY_RUN, stdin=stream
        )
    assert result.returncode == 0, result.stderr
    output = json.loads(result.stdout)
    assert output["status"] == "dry-run"
    assert output["composed_prompt"] == expected


@pytest.mark.parametrize(
    ("token", "diagnostic"),
    [
        ("list-agents", "unknown spawn subcommand 'list-agents'\nValid spawn subcommands:"),
        ("wiat", "did you mean 'meridian spawn wait'?"),
    ],
)
def test_spawn_rejects_subcommand_shaped_prompts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, token: str, diagnostic: str
) -> None:
    project, env = fake_harness_project(tmp_path, monkeypatch, "codex")
    result = run_meridian_in_process(project, env, *_SPAWN, token)
    assert result.returncode != 0
    assert diagnostic in result.stderr
