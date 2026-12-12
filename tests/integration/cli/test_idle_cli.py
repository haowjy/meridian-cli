"""CLI contract tests for the adapter-facing idle command group."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from meridian.cli import idle_cmd
from tests.support.cli import isolated_cli_env, run_meridian_in_process, run_meridian_subprocess
from tests.support.fakes import FakeClock
from tests.support.process_observation import HANG_GUARD

_IDENTITY = ("--harness", "claude", "--session", "s1")


def _idle_env(tmp_path: Path, *, role: str | None = "primary") -> dict[str, str]:
    home = tmp_path / "home"
    home.mkdir(exist_ok=True)
    env = isolated_cli_env(
        home / ".meridian",
        HOME=home.as_posix(),
        MERIDIAN_NOTIFY_PUSH_BACKEND="none",
        MERIDIAN_NOTIFY_EMAIL_BACKEND="none",
        MERIDIAN_IDLE_PUSH_SECONDS="0",
        MERIDIAN_IDLE_LONG_TURN_SECONDS="0",
        _MERIDIAN_HARNESS="claude",
    )
    if role is not None:
        env["MERIDIAN_SESSION_ROLE"] = role
    return env


def _json_success(
    tmp_path: Path, env: dict[str, str], *args: str, subprocess_: bool = False
) -> object:
    run = run_meridian_subprocess if subprocess_ else run_meridian_in_process
    result = run(tmp_path, env, *args)
    assert result.returncode == 0, result.stdout + result.stderr
    assert result.stderr == ""
    return json.loads(result.stdout)


@pytest.mark.integration
def test_idle_cli_wire_contract(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    env = _idle_env(tmp_path)
    identity = ("--harness", "claude", "--session", "fake-claude-session")

    assert _json_success(tmp_path, env, "idle", "config", "--interactive", subprocess_=True) == {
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
        subprocess_=True,
    )
    assert isinstance(armed, dict)
    assert set(armed) == {"stretch", "anchor", "push_at"}
    assert (armed["stretch"], armed["anchor"]) == (1, 1)
    assert isinstance(armed["push_at"], int)
    clock = FakeClock(start=armed["push_at"] / 1000)
    monkeypatch.setattr(idle_cmd, "RealClock", lambda: clock)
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

    status = _json_success(tmp_path, env, "idle", "status", "--json", subprocess_=True)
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
    human = run_meridian_in_process(tmp_path, env, "idle", "status")
    assert human.returncode == 0
    assert human.stderr == ""
    assert human.stdout == (
        "HARNESS    SESSION                  STRETCH ANCHOR SCHEDULE\n"
        f"claude     fake-claude-session            1      1 push={armed['push_at']}\n"
    )

    fire = ("idle", "fire", "push", *identity, "--stretch", "1", "--anchor")
    assert _json_success(tmp_path, env, *fire, "2", subprocess_=True) == {
        "decision": "skip",
        "reason": "stale-anchor",
    }
    clock.advance(2)
    assert _json_success(tmp_path, env, *fire, "1") == {
        "decision": "act",
        "reason": "guards-passed",
    }
    assert _json_success(
        tmp_path, env, "idle", "return", *identity, "--user-prompt", subprocess_=True
    ) == {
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

    assert (
        _json_success(
            tmp_path, env, "idle", "event", "--harness", "codex", payload, subprocess_=True
        )
        == {}
    )
    chained_state = json.loads(observed_state.read_text(encoding="utf-8"))
    assert chained_state["last_input_count"] == 1
    assert chained_state["stretch"] == 2
    assert chained_state["last_user_text"] == "hello there"
    assert chained_state["last_assistant_text"] == "reply text"
    assert state_path.is_file()

    rejected = json.dumps({"type": "future-codex-event"}, separators=(",", ":"))
    assert (
        _json_success(
            tmp_path, env, "idle", "event", "--harness", "codex", rejected, subprocess_=True
        )
        == {}
    )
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
    invalid = run_meridian_in_process(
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

    missing = run_meridian_in_process(tmp_path, env, "idle", "arm", "--harness", "claude")
    assert (missing.returncode, missing.stderr) == (1, "")
    assert set(json.loads(missing.stdout)) == {"error"}

    missing_value = run_meridian_in_process(tmp_path, env, "idle", "arm", "--harness")
    assert (missing_value.returncode, missing_value.stderr) == (1, "")
    assert json.loads(missing_value.stdout) == {"error": "--harness requires a value"}


@pytest.mark.integration
def test_idle_event_resolves_harness_before_reading_stdin(tmp_path: Path) -> None:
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
            returncode = process.wait(timeout=HANG_GUARD)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            pytest.fail(f"idle event did not exit within {HANG_GUARD} s")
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
        result = run_meridian_subprocess(
            tmp_path, env, "idle", "event", "--harness", "codex", stdin=read_fd
        )
    finally:
        os.close(read_fd)

    assert (result.returncode, result.stderr) == (1, "")
    assert set(json.loads(result.stdout)) == {"error"}


@pytest.mark.integration
def test_idle_mod_path_wire_contract(tmp_path: Path) -> None:
    result = run_meridian_in_process(tmp_path, _idle_env(tmp_path), "idle", "mod-path")
    assert (result.returncode, result.stderr) == (0, "")
    assert (Path(result.stdout.strip()) / ".claude-plugin" / "plugin.json").is_file()


@pytest.mark.integration
@pytest.mark.parametrize(
    ("config", "overrides", "expected"),
    [
        pytest.param(
            "[idle]\nkeepwarm = true\nkeepwarm_pings = 2\n", {}, (True, 2), id="global-file"
        ),
        pytest.param(
            "[idle]\nkeepwarm = true\nkeepwarm_pings = 2\n"
            "[harness.claude.idle]\nkeepwarm = false\nkeepwarm_pings = 5\n",
            {},
            (False, 5),
            id="harness-file",
        ),
        pytest.param(
            "[idle]\nkeepwarm = false\nkeepwarm_pings = 2\n",
            {"MERIDIAN_IDLE_KEEPWARM": "true", "MERIDIAN_IDLE_KEEPWARM_PINGS": "4"},
            (True, 4),
            id="global-env",
        ),
        pytest.param(
            "[idle]\nkeepwarm = false\nkeepwarm_pings = 2\n",
            {
                "MERIDIAN_IDLE_KEEPWARM": "true",
                "MERIDIAN_IDLE_KEEPWARM_PINGS": "4",
                "MERIDIAN_HARNESS_IDLE_KEEPWARM_CLAUDE": "0",
                "MERIDIAN_HARNESS_IDLE_KEEPWARM_PINGS_CLAUDE": "6",
            },
            (False, 6),
            id="harness-env",
        ),
        pytest.param(
            "[idle]\nkeepwarm = true\n[harness.claude.idle]\nkeepwarm_pings = 0\n",
            {},
            (False, 3),
            id="zero",
        ),
        pytest.param(
            "[idle]\nkeepwarm = true\n[harness.claude.idle]\nkeepwarm_pings = -2\n",
            {},
            (False, 3),
            id="negative",
        ),
        pytest.param("[idle]\nkeepwarm_pings = 100\n", {}, (False, 100), id="large"),
    ],
)
def test_idle_config_keepwarm(
    tmp_path: Path, config: str, overrides: dict[str, str], expected: tuple[bool, int]
) -> None:
    (tmp_path / "meridian.toml").write_text(config)
    reply = _json_success(
        tmp_path, _idle_env(tmp_path) | overrides, "idle", "config", "--interactive"
    )
    assert isinstance(reply, dict)
    assert (reply["keepwarm"], reply["keepwarm_pings"]) == expected


@pytest.mark.integration
def test_idle_keepwarm_cli_contract(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    env = _idle_env(tmp_path)
    identity = ("--harness", "claude", "--session", "kw-sess")
    clock = FakeClock(start=1_000_000)
    monkeypatch.setattr(idle_cmd, "RealClock", lambda: clock)

    assert _json_success(tmp_path, env, "idle", "keepwarm", "status", *identity) == {
        "on": False,
        "sent": 0,
        "limit": 3,
    }
    assert _json_success(tmp_path, env, "idle", "keepwarm", "on", *identity) == {
        "on": True,
        "sent": 0,
        "limit": 3,
    }
    assert _json_success(tmp_path, env, "idle", "keepwarm", "toggle", *identity) == {
        "on": False,
        "sent": 0,
        "limit": 3,
    }
    assert _json_success(tmp_path, env, "idle", "keepwarm", "on", *identity) == {
        "on": True,
        "sent": 0,
        "limit": 3,
    }

    armed = _json_success(tmp_path, env, "idle", "arm", *identity, "--ttl", "1200")
    assert isinstance(armed, dict)
    warn_at = armed["warn_at"]
    assert isinstance(warn_at, int)
    clock.advance((warn_at - int(clock.time() * 1000)) / 1000)

    fired = _json_success(
        tmp_path,
        env,
        "idle",
        "fire",
        "warn",
        *identity,
        "--stretch",
        "1",
        "--anchor",
        "1",
    )
    assert isinstance(fired, dict)
    assert fired["decision"] == "act"
    assert fired["remind"] is True
    assert fired["prompt_action"] == "send"
    assert fired["prompt_kind"] == "reminder"

    claimed = _json_success(
        tmp_path,
        env,
        "idle",
        "keepwarm",
        "claim",
        *identity,
        "--stretch",
        "1",
        "--context-tokens",
        "120000",
        "--can-compact",
    )
    assert isinstance(claimed, dict)
    assert claimed["action"] == "send"
    assert claimed["kind"] == "reminder"
    assert claimed["slot"] == 1
    assert claimed["compact_offered"] is True
    assert claimed["stop_offered"] is True
    nonce = claimed["nonce"]
    assert isinstance(nonce, str) and len(nonce) == 12
    assert f"[meridian-idle state-reminder {nonce}]" in str(claimed["text"])

    # Keepwarm state lives under idle/keepwarm/ and does not pollute idle status.
    kw_file = Path(env["MERIDIAN_HOME"]) / "idle" / "keepwarm" / "claude-kw-sess.json"
    assert kw_file.is_file()
    status_rows = _json_success(tmp_path, env, "idle", "status", "--json")
    assert isinstance(status_rows, list) and len(status_rows) == 1

    # Replying compact-now returns prompt_action=compact with instructions.
    compacting = _json_success(
        tmp_path,
        env,
        "idle",
        "arm",
        *identity,
        "--ttl",
        "1200",
        "--prompt-nonce",
        nonce,
        "--prompt-reply=Updated.\ncompact-now",
    )
    assert isinstance(compacting, dict)
    assert compacting["prompt_action"] == "compact"
    assert isinstance(compacting["compact_instructions"], str)
    assert isinstance(compacting["compact_deadline_ms"], int)

    # A second stretch tests keepwarm end.
    _json_success(tmp_path, env, "idle", "return", *identity, "--user-prompt")
    _json_success(tmp_path, env, "idle", "arm", *identity, "--ttl", "1200")
    ended = _json_success(
        tmp_path,
        env,
        "idle",
        "keepwarm",
        "end",
        *identity,
        "--stretch",
        "2",
        "--reason=compaction (auto)",
    )
    assert ended == {"ended": True, "notify_end": False, "reason": "compaction (auto)"}
