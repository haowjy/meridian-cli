"""CLI contract tests for the adapter-facing idle command group."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

_IDENTITY = ("--harness", "claude", "--session", "s1")
_FIRE = ("fire", "push", *_IDENTITY)


def _idle_env(tmp_path: Path, *, role: str | None = "primary") -> dict[str, str]:
    env = os.environ.copy()
    for key in tuple(env):
        if key.startswith("MERIDIAN_") or key == "_MERIDIAN_HARNESS":
            env.pop(key, None)
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    env.update(
        HOME=home.as_posix(),
        MERIDIAN_HOME=(home / ".meridian").as_posix(),
        MERIDIAN_NOTIFY_PUSH_BACKEND="none",
        MERIDIAN_NOTIFY_EMAIL_BACKEND="none",
        MERIDIAN_IDLE_PUSH_SECONDS="0",
        MERIDIAN_IDLE_LONG_TURN_SECONDS="0",
        _MERIDIAN_HARNESS="claude",
    )
    if role is not None:
        env["MERIDIAN_SESSION_ROLE"] = role
    return env


def _run(tmp_path: Path, env: dict[str, str], *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-m", "meridian", *args],
        cwd=tmp_path,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def _json_success(tmp_path: Path, env: dict[str, str], *args: str) -> object:
    result = _run(tmp_path, env, *args)
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stderr == ""
    return json.loads(result.stdout)


@pytest.mark.integration
def test_idle_cli_wire_contract(tmp_path: Path) -> None:
    env = _idle_env(tmp_path)
    identity = ("--harness", "claude", "--session", "fake-claude-session")

    assert _json_success(tmp_path, env, "idle", "config", "--interactive") == {
        "enabled": True,
        "push_seconds": 0,
        "warn_minutes": 10,
        "keepwarm": False,
        "keepwarm_pings": 3,
        "compact_min_tokens": 100_000,
    }
    armed = _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        *identity,
        "--ttl",
        "61",
        "--implies-return",
        "--turn-id",
        "turn-1",
    )
    assert isinstance(armed, dict)
    assert set(armed) == {"stretch", "anchor", "push_at"}
    assert (armed["stretch"], armed["anchor"]) == (1, 1)
    assert isinstance(armed["push_at"], int)
    assert _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        *identity,
        "--ttl",
        "61",
        "--implies-return",
        "--turn-id",
        "turn-1",
    ) == {
        "stretch": 1,
        "anchor": 1,
        "reason": "duplicate-turn",
    }

    status = _json_success(tmp_path, env, "idle", "status", "--json")
    assert isinstance(status, list) and len(status) == 1
    updated_at_ms = status[0]["updated_at_ms"]
    assert isinstance(updated_at_ms, int)
    assert status[0] == {
        "v": 2,
        "harness": "claude",
        "session": "fake-claude-session",
        "stretch": 1,
        "stretch_open": True,
        "last_turn_id": "turn-1",
        "last_input_count": None,
        "anchor": 1,
        "idle_since_ms": armed["push_at"],
        "push_owed_since_ms": armed["push_at"],
        "ttl_seconds": 61,
        "ttl_estimated": True,
        "schedule": {"push_at": armed["push_at"], "warn_at": None},
        "done": {},
        "updated_at_ms": updated_at_ms,
    }
    human = _run(tmp_path, env, "idle", "status")
    assert human.returncode == 0
    assert human.stderr == ""
    assert human.stdout == (
        "HARNESS    SESSION                  STRETCH ANCHOR SCHEDULE\n"
        f"claude     fake-claude-session            1      1 push={armed['push_at']}\n"
    )

    assert _json_success(
        tmp_path,
        env,
        "idle",
        "fire",
        "push",
        *identity,
        "--stretch",
        "1",
        "--anchor",
        "1",
    ) == {"decision": "act", "reason": "guards-passed"}
    assert _json_success(tmp_path, env, "idle", "return", *identity, "--user-prompt") == {
        "stretch_closed": True,
        "was_open": True,
    }

    held = _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        *identity,
        "--ttl",
        "61",
        '--background-tasks=[{"kind": "agent"}, {"kind": "shell", "command": "npm run dev"}]',
    )
    assert held == {"stretch": 2, "anchor": 1, "push_held": "1 agent(s) running"}


@pytest.mark.integration
def test_idle_status_never_exposes_excerpts_when_messages_are_disabled(tmp_path: Path) -> None:
    env = _idle_env(tmp_path)
    env["MERIDIAN_NOTIFY_INCLUDE_MESSAGES"] = "false"
    _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        *_IDENTITY,
        "--user-text=private prompt",
        "--assistant-text=- private answer",
    )

    status = _json_success(tmp_path, env, "idle", "status", "--json")
    assert isinstance(status, list) and len(status) == 1
    assert "last_user_text" not in status[0]
    assert "last_assistant_text" not in status[0]


@pytest.mark.integration
def test_idle_arm_treats_unknown_background_task_kind_as_other(tmp_path: Path) -> None:
    env = _idle_env(tmp_path)

    armed = _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        *_IDENTITY,
        '--background-tasks=[{"kind": "future-kind"}]',
    )

    assert isinstance(armed, dict)
    assert set(armed) == {"stretch", "anchor", "push_at"}


@pytest.mark.integration
def test_codex_idle_event_chains_user_notify_after_state_update(tmp_path: Path) -> None:
    env = _idle_env(tmp_path)
    thread_id = "01a11e8c-4466-7771-8f11-14286723b1bb"
    codex_home = tmp_path / "codex"
    codex_home.mkdir()
    notify_calls = tmp_path / "notify-calls.jsonl"
    observed_state = tmp_path / "observed-state.json"
    state_path = Path(env["MERIDIAN_HOME"]) / "idle" / f"codex-{thread_id}.json"
    handler = tmp_path / "notify.sh"
    handler.write_text(
        '#!/bin/sh\nprintf \'%s\\n\' "$4" >> "$1"\ncat "$3" > "$2"\n',
        encoding="utf-8",
    )
    handler.chmod(0o700)
    notify = [
        "/bin/sh",
        handler.as_posix(),
        notify_calls.as_posix(),
        observed_state.as_posix(),
        state_path.as_posix(),
    ]
    (codex_home / "config.toml").write_text(
        f"notify = {json.dumps(notify)}\n",
        encoding="utf-8",
    )
    env["CODEX_HOME"] = codex_home.as_posix()
    _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        "--harness",
        "codex",
        "--session",
        thread_id,
        "--ttl",
        "240",
    )
    payload = json.dumps(
        {
            "type": "agent-turn-complete",
            "thread-id": thread_id,
            "turn-id": "turn-1",
            "input-messages": ["hello\nthere"],
            "last-assistant-message": "reply\ttext",
        },
        separators=(",", ":"),
    )

    assert _json_success(tmp_path, env, "idle", "event", "--harness", "codex", payload) == {}
    chained_state = json.loads(observed_state.read_text(encoding="utf-8"))
    assert chained_state["last_input_count"] == 1
    assert chained_state["stretch"] == 2
    assert chained_state["last_user_text"] == "hello there"
    assert chained_state["last_assistant_text"] == "reply text"
    assert state_path.is_file()

    rejected = json.dumps({"type": "future-codex-event"}, separators=(",", ":"))
    assert _json_success(tmp_path, env, "idle", "event", "--harness", "codex", rejected) == {}
    assert notify_calls.read_text(encoding="utf-8").splitlines() == [payload, rejected]


@pytest.mark.integration
def test_idle_cli_error_envelopes_and_role_reasons(tmp_path: Path) -> None:
    env = _idle_env(tmp_path, role=None)
    config = _json_success(tmp_path, env, "idle", "config")
    assert isinstance(config, dict)
    assert (config["enabled"], config["reason"]) == (False, "interactive")
    env["MERIDIAN_SESSION_ROLE"] = "spawn"
    config = _json_success(tmp_path, env, "idle", "config", "--interactive")
    assert isinstance(config, dict)
    assert (config["enabled"], config["reason"]) == (False, "role")
    assert _json_success(
        tmp_path,
        env,
        "idle",
        "return",
        "--harness",
        "claude",
        "--session",
        "spawn-session",
        "--user-prompt",
    ) == {"stretch_closed": False, "was_open": False}
    assert not (Path(env["MERIDIAN_HOME"]) / "idle").exists()

    env["MERIDIAN_SESSION_ROLE"] = "primary"
    invalid = _run(
        tmp_path,
        env,
        "idle",
        "fire",
        "invalid",
        "--harness",
        "claude",
        "--session",
        "fake-session",
        "--stretch",
        "1",
        "--anchor",
        "1",
    )
    assert (invalid.returncode, invalid.stderr) == (1, "")
    assert json.loads(invalid.stdout) == {"error": "unknown idle stage: invalid"}

    missing = _run(tmp_path, env, "idle", "arm", "--harness", "claude")
    assert (missing.returncode, missing.stderr) == (1, "")
    assert set(json.loads(missing.stdout)) == {"error"}

    missing_value = _run(tmp_path, env, "idle", "arm", "--harness")
    assert (missing_value.returncode, missing_value.stderr) == (1, "")
    assert json.loads(missing_value.stdout) == {"error": "--harness requires a value"}


@pytest.mark.integration
@pytest.mark.parametrize(
    ("args", "message"),
    [
        (("return", *_IDENTITY), "--user-prompt is required"),
        ((*_FIRE, "--stretch", "0", "--anchor", "1"), "--stretch must be greater than zero"),
        ((*_FIRE, "--stretch", "1", "--anchor", "0"), "--anchor must be greater than zero"),
        (
            ("event", "", "--harness", "codex"),
            "idle event requires a payload argument or stdin",
        ),
    ],
)
def test_idle_cli_keeps_flag_errors_at_the_cli_boundary(
    tmp_path: Path,
    args: tuple[str, ...],
    message: str,
) -> None:
    result = _run(tmp_path, _idle_env(tmp_path), "idle", *args)

    assert (result.returncode, result.stderr) == (1, "")
    assert json.loads(result.stdout) == {"error": message}


@pytest.mark.integration
def test_idle_event_resolves_harness_before_reading_stdin(tmp_path: Path) -> None:
    hang_guard_seconds = 30
    process = subprocess.Popen(
        [sys.executable, "-m", "meridian", "idle", "event"],
        cwd=tmp_path,
        env=_idle_env(tmp_path),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert process.stdin is not None
    try:
        try:
            returncode = process.wait(timeout=hang_guard_seconds)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            pytest.fail(f"idle event did not exit within {hang_guard_seconds} s")
    finally:
        process.stdin.close()

    assert process.stdout is not None
    assert process.stderr is not None
    assert (returncode, process.stderr.read()) == (1, "")
    assert json.loads(process.stdout.read()) == {"error": "--harness is required"}


@pytest.mark.integration
def test_idle_event_stdin_read_error_uses_json_envelope(tmp_path: Path) -> None:
    read_fd, write_fd = os.pipe()
    try:
        os.write(write_fd, b"\xff")
        os.close(write_fd)
        env = _idle_env(tmp_path)
        env["PYTHONIOENCODING"] = "ascii:strict"
        result = subprocess.run(
            [
                sys.executable,
                "-m",
                "meridian",
                "idle",
                "event",
                "--harness",
                "codex",
            ],
            cwd=tmp_path,
            env=env,
            stdin=read_fd,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        os.close(read_fd)

    assert (result.returncode, result.stderr) == (1, "")
    assert set(json.loads(result.stdout)) == {"error"}


@pytest.mark.integration
def test_idle_mod_path_wire_contract(tmp_path: Path) -> None:
    result = _run(tmp_path, _idle_env(tmp_path), "idle", "mod-path")
    assert (result.returncode, result.stderr) == (0, "")
    assert (Path(result.stdout.strip()) / ".claude-plugin" / "plugin.json").is_file()


@pytest.mark.integration
def test_idle_config_keepwarm_default_from_project_file_and_env(tmp_path: Path) -> None:
    (tmp_path / "meridian.toml").write_text("[harness.claude.idle]\nkeepwarm = true\n")
    env = _idle_env(tmp_path)

    reply = _json_success(tmp_path, env, "idle", "config", "--interactive")
    assert isinstance(reply, dict) and reply["keepwarm"] is True

    env["MERIDIAN_HARNESS_IDLE_KEEPWARM_CLAUDE"] = "false"
    reply = _json_success(tmp_path, env, "idle", "config", "--interactive")
    assert isinstance(reply, dict) and reply["keepwarm"] is False


def _idle_config_reply(tmp_path: Path, env: dict[str, str]) -> dict[str, object]:
    reply = _json_success(tmp_path, env, "idle", "config", "--interactive")
    assert isinstance(reply, dict)
    return reply


@pytest.mark.integration
def test_idle_config_keepwarm_global_file_and_per_harness_override(tmp_path: Path) -> None:
    config = tmp_path / "meridian.toml"
    config.write_text("[idle]\nkeepwarm = true\nkeepwarm_pings = 2\n")
    env = _idle_env(tmp_path)

    reply = _idle_config_reply(tmp_path, env)
    assert (reply["keepwarm"], reply["keepwarm_pings"]) == (True, 2)

    config.write_text(
        "[idle]\nkeepwarm = true\nkeepwarm_pings = 2\n"
        "[harness.claude.idle]\nkeepwarm = false\nkeepwarm_pings = 5\n"
    )
    reply = _idle_config_reply(tmp_path, env)
    assert (reply["keepwarm"], reply["keepwarm_pings"]) == (False, 5)


@pytest.mark.integration
def test_idle_config_keepwarm_global_env_and_per_harness_env_override(tmp_path: Path) -> None:
    (tmp_path / "meridian.toml").write_text("[idle]\nkeepwarm = false\nkeepwarm_pings = 2\n")
    env = _idle_env(tmp_path)
    env["MERIDIAN_IDLE_KEEPWARM"] = "true"
    env["MERIDIAN_IDLE_KEEPWARM_PINGS"] = "4"

    reply = _idle_config_reply(tmp_path, env)
    assert (reply["keepwarm"], reply["keepwarm_pings"]) == (True, 4)

    env["MERIDIAN_HARNESS_IDLE_KEEPWARM_CLAUDE"] = "0"
    env["MERIDIAN_HARNESS_IDLE_KEEPWARM_PINGS_CLAUDE"] = "6"
    reply = _idle_config_reply(tmp_path, env)
    assert (reply["keepwarm"], reply["keepwarm_pings"]) == (False, 6)


@pytest.mark.integration
@pytest.mark.parametrize("pings", ["0", "-2"])
def test_idle_config_zero_or_negative_keepwarm_pings_turns_keepwarm_off(
    tmp_path: Path, pings: str
) -> None:
    (tmp_path / "meridian.toml").write_text(
        f"[idle]\nkeepwarm = true\n\n[harness.claude.idle]\nkeepwarm_pings = {pings}\n"
    )
    reply = _idle_config_reply(tmp_path, _idle_env(tmp_path))
    assert (reply["keepwarm"], reply["keepwarm_pings"]) == (False, 3)


@pytest.mark.integration
def test_idle_config_accepts_a_large_keepwarm_pings(tmp_path: Path) -> None:
    (tmp_path / "meridian.toml").write_text("[idle]\nkeepwarm_pings = 100\n")
    result = _run(tmp_path, _idle_env(tmp_path), "idle", "config", "--interactive")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["keepwarm_pings"] == 100
