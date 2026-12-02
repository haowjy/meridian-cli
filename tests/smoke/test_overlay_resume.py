"""Paid, opt-in check that Claude can resume a Meridian-started session.

Uses the real Claude login, copied into a scratch Claude config directory, so the launch's
edit to Claude's user settings and the session it leaves stay out of the real ``~/.claude``.
Opt in with ``--live`` or ``MERIDIAN_LIVE_TESTS=1``. Skipped when ``claude`` is not
installed or not logged in.
"""

from __future__ import annotations

import json
import os
import pwd
import re
import secrets
import shutil
import subprocess
from pathlib import Path

import pytest

pytestmark = [pytest.mark.slow, pytest.mark.live]


def test_claude_resumes_meridian_session(tmp_path: Path) -> None:
    claude = shutil.which("claude")
    if claude is None:
        pytest.skip("claude binary not available")

    project = tmp_path / "project"
    project.mkdir()
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(("MERIDIAN_", "_MERIDIAN_", "MARS_", "CLAUDE", "GIT_", "XDG_"))
    }
    # The test suite isolates HOME; the real login lives in the real one. Its access token is
    # copied without the refresh token, so this run can never rotate the real login's.
    real_home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    env["HOME"] = str(real_home)
    try:
        login = json.loads((real_home / ".claude" / ".credentials.json").read_text())
    except (OSError, ValueError):
        pytest.skip("no Claude login in ~/.claude/.credentials.json")
    login.get("claudeAiOauth", {}).pop("refreshToken", None)
    config_dir = tmp_path / "claude-config"
    config_dir.mkdir(mode=0o700)
    credentials = config_dir / ".credentials.json"
    credentials.write_text(json.dumps(login))
    credentials.chmod(0o600)
    env["CLAUDE_CONFIG_DIR"] = str(config_dir)
    # Meridian's own state (projects, issued IDs) stays out of the real ~/.meridian.
    env["MERIDIAN_HOME"] = str(tmp_path / "meridian-home")
    meridian = str(Path(__file__).resolve().parents[2] / ".venv/bin/meridian")
    token = "word" + secrets.token_hex(12)
    start = subprocess.run(
        [
            meridian,
            "--json",
            "--harness",
            "claude",
            "spawn",
            "--no-background",
            "-a",
            "",
            "-m",
            "claude-haiku-5-5",
            "-p",
            f"Remember this word: {token}. Reply OK.",
        ],
        cwd=project,
        env=env,
        capture_output=True,
        text=True,
        timeout=180,
        check=False,
    )
    print("Meridian start:", start.stdout, start.stderr)
    assert start.returncode == 0
    spawn_id = json.loads(start.stdout)["spawn_id"]
    show = subprocess.run(
        [meridian, "--json", "spawn", "show", spawn_id, "--verbose"],
        cwd=project,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    assert show.returncode == 0, show.stderr
    session_id = re.search(r"\(([0-9a-f-]{36})\)", json.loads(show.stdout)["boundary_summary"])
    assert session_id, show.stdout
    resumed = subprocess.run(
        [
            claude,
            "--resume",
            session_id.group(1),
            "--model",
            "claude-haiku-5-5",
            "--output-format",
            "json",
            "-p",
            "What word did I ask you to remember? Reply with just the word.",
        ],
        cwd=project,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    print("Claude resume:", resumed.stdout, resumed.stderr)
    assert resumed.returncode == 0
    assert token.casefold() in json.loads(resumed.stdout)["result"].casefold()
