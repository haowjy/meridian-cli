"""Exercise the real CLI, with a process only when the contract needs one."""

from __future__ import annotations

import io
import logging
import os
import subprocess
import sys
from pathlib import Path
from typing import TextIO

import pytest
import structlog

from meridian.cli.entrypoint import main
from meridian.lib.core import process_start
from meridian.lib.telemetry import router
from tests.support.executables import prepend_fake_executables
from tests.support.process_observation import HANG_GUARD


def isolated_cli_env(meridian_home: Path, **overrides: str) -> dict[str, str]:
    return {
        **{
            key: value
            for key, value in os.environ.items()
            if not key.upper().startswith(("MERIDIAN_", "_MERIDIAN_"))
        },
        "MERIDIAN_HOME": str(meridian_home),
        **overrides,
    }


def fake_harness_project(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    harness: str,
) -> tuple[Path, dict[str, str]]:
    project = tmp_path / "project"
    project.mkdir()
    (project / "meridian.toml").write_text("[spawn]\ndeny_headless_harnesses = []\n")
    prepend_fake_executables(monkeypatch, tmp_path, harness)
    monkeypatch.setenv("MERIDIAN_HOME", str(tmp_path / "home"))
    return project, os.environ.copy()


def run_meridian_subprocess(
    cwd: Path,
    env: dict[str, str],
    *args: str,
    stdin: int | None = None,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-m", "meridian", *args],
        cwd=cwd,
        env=env,
        text=True,
        capture_output=True,
        stdin=stdin if stdin is not None else subprocess.DEVNULL,
        timeout=HANG_GUARD,
        check=False,
    )


def run_meridian_in_process(
    cwd: Path,
    env: dict[str, str],
    *args: str,
    stdin: TextIO | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run a finite command that does not exec, detach, or start background repairs."""
    argv = ["meridian", *args]
    stdout, stderr = io.StringIO(), io.StringIO()
    root_logger = logging.getLogger()
    root_level = root_logger.level
    log_config = structlog.get_config().copy()
    original_env = os.environ.copy()
    logging_was_configured = structlog.is_configured()

    with pytest.MonkeyPatch.context() as patch:
        patch.chdir(cwd)
        patch.setattr(sys, "argv", argv)
        patch.setattr(sys, "stdin", stdin if stdin is not None else io.StringIO())
        patch.setattr(sys, "stdout", stdout)
        patch.setattr(sys, "stderr", stderr)
        patch.setattr(process_start, "_start_env", None)
        patch.setattr(process_start, "_start_cwd", None)
        patch.setattr(router, "_global_router", None)
        patch.setattr(root_logger, "handlers", [])
        try:
            os.environ.clear()
            os.environ.update(env)
            main()
            exit_code = 0
        except SystemExit as exc:
            if exc.code is None or isinstance(exc.code, int):
                exit_code = exc.code or 0
            else:
                print(exc.code, file=stderr)
                exit_code = 1
        finally:
            os.environ.clear()
            os.environ.update(original_env)
            if router._global_router is not None:
                router._global_router.close()
            for handler in root_logger.handlers:
                handler.close()
            root_logger.setLevel(root_level)
            if logging_was_configured:
                structlog.configure(**log_config)
            else:
                structlog.reset_defaults()

    return subprocess.CompletedProcess(argv, exit_code, stdout.getvalue(), stderr.getvalue())
