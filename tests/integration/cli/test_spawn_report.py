"""CLI coverage for report selection during spawn finalization."""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import sys
from pathlib import Path

import pytest

from meridian.lib.state import spawn_store
from meridian.lib.state.launch_lock import lock_path, shared_try
from meridian.lib.streaming.control_socket import socket_directory
from tests.conftest import posix_only
from tests.support.machine_ids import plant_id_claims
from tests.support.process_observation import named_pipe, read_ready, until

_CLI_TIMEOUT_SECONDS = 20


def _run_fake_claude_spawn(
    tmp_path: Path,
    *,
    explicit_report: str | None,
    launch_flags: tuple[str, ...] = ("--no-bg",),
    auto_bg: bool | None = None,
) -> dict[str, object]:
    project_root = tmp_path / "project"
    project_root.mkdir()
    (project_root / "meridian.toml").write_text(
        f'[project]\nid = "report-test-{tmp_path.name}"\n\n[spawn]\ndeny_headless_harnesses = []\n'
        + (f"auto_bg = {str(auto_bg).lower()}\n" if auto_bg is not None else ""),
        encoding="utf-8",
    )
    runtime_root = tmp_path / "runtime"
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    report_command = ""
    if explicit_report is not None:
        report_path = runtime_root / "spawns" / "p1" / "launches" / "1" / "report.md"
        report_command = (
            'if [ -n "$MERIDIAN_SPAWN_ID" ]; then\n'
            f"mkdir -p {shlex.quote(str(report_path.parent))}\n"
            f"printf '%s\\n' {shlex.quote(explicit_report)} > "
            f"{shlex.quote(str(report_path))}\n"
            "fi\n"
        )
    completion = tmp_path / "harness-exit"
    fake_claude = fake_bin / "claude"
    fake_claude.write_text(
        "#!/bin/sh\n"
        'while [ "$#" -gt 0 ]; do\n'
        '  if [ "$1" = "--version" ]; then version=1; fi\n'
        '  if [ "$1" = "--session-id" ]; then shift; session_id=$1; fi\n'
        "  shift\n"
        "done\n"
        'if [ "$version" = "1" ]; then echo "2.1.0 (Claude Code)"; exit 0; fi\n'
        "read -r prompt || true\n" + report_command + 'printf \'{"type":"system","subtype":"init",'
        '"session_id":"%s"}\\n\' "$session_id"\n'
        'printf \'{"type":"result","subtype":"success",'
        '"result":"fallback assistant","session_id":"%s"}\\n\' '
        '"$session_id"\n'
        f"printf E > {shlex.quote(str(completion))}\n",
        encoding="utf-8",
    )
    fake_claude.chmod(0o755)

    plant_id_claims(tmp_path / "meridian-home")
    env = {
        "HOME": str(tmp_path / "home"),
        "PATH": f"{fake_bin}{os.pathsep}{os.environ['PATH']}",
        "USER": os.environ.get("USER", "test"),
        "MERIDIAN_HOME": str(tmp_path / "meridian-home"),
        "_MERIDIAN_RUNTIME_DIR": str(runtime_root),
        "FAKE_SOCKET_ROOT": str(socket_directory().parent),
    }

    def run(*args: str) -> dict[str, object]:
        result = subprocess.run(
            [
                sys.executable,
                "-c",
                "import os, runpy; from pathlib import Path; "
                "from meridian.lib.streaming import control_socket; "
                "control_socket._POSIX_SOCKET_ROOT = Path(os.environ['FAKE_SOCKET_ROOT']); "
                "runpy.run_module('meridian', run_name='__main__')",
                "--json",
                "--harness",
                "claude",
                *args,
            ],
            cwd=project_root,
            env=env,
            text=True,
            capture_output=True,
            timeout=_CLI_TIMEOUT_SECONDS,
            check=False,
        )
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    with named_pipe(completion) as fd:
        output = run(
            "spawn", *launch_flags, "-a", "", "-m", "claude-haiku-4-5", "-p", "report selection"
        )
        if output["status"] == "running":
            assert read_ready(fd, 1) == b"E"
            spawn_id = str(output["spawn_id"])
            # The harness has finished writing; the detached worker still owns
            # the launch lock until it publishes the result and cleans up.
            launch_lock = lock_path(runtime_root, spawn_id)
            until(lambda: shared_try(launch_lock))
            row = spawn_store.get_spawn(runtime_root, spawn_id)
            assert row is not None and row.status == "succeeded"
    return output


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize(
    ("report_md", "expected"),
    [
        pytest.param("# Explicit\n\nDone.", "# Explicit\n\nDone.", id="explicit"),
        pytest.param(None, "# Report\n\nfallback assistant", id="assistant-fallback"),
    ],
)
def test_spawn_report_source(tmp_path: Path, report_md: str | None, expected: str) -> None:
    output = _run_fake_claude_spawn(tmp_path, explicit_report=report_md)
    assert output["report"] == expected


@pytest.mark.integration
@posix_only
@pytest.mark.parametrize(
    ("auto_bg", "flags", "detached"),
    [
        (None, (), True),
        (False, (), False),
        (False, ("--bg",), True),
        (True, ("--no-bg",), False),
    ],
)
def test_spawn_detachment_default_and_overrides(
    tmp_path: Path, auto_bg: bool | None, flags: tuple[str, ...], detached: bool
) -> None:
    output = _run_fake_claude_spawn(
        tmp_path, explicit_report=None, launch_flags=flags, auto_bg=auto_bg
    )
    assert output["status"] == ("running" if detached else "succeeded")
