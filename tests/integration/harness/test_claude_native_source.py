"""Claude exact-source preparation and native transcript reconciliation."""

import json
import os
from pathlib import Path
from uuid import uuid4

import pytest

from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.claude import ClaudeAdapter
from meridian.lib.harness.claude_sessions import (
    claude_transcript_first_cwd,
    ensure_claude_session_accessible,
    project_slug,
)
from meridian.lib.harness.registry import HarnessRegistry
from meridian.lib.state.native_identity import NativeIdentity, NativeSessionUnavailable
from tests.support.launch_paths import launch_paths


@pytest.fixture(autouse=True)
def _clear_inherited_claude_config_env(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("CLAUDE_CONFIG_DIR", raising=False)


def _write_jsonl(path: Path, *rows: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "\n".join(json.dumps(row) for row in rows) + "\n",
        encoding="utf-8",
    )


def _project_dir(fake_home: Path, project_root: Path) -> Path:
    return fake_home / ".claude" / "projects" / project_slug(project_root)


def _history_row(
    *,
    project_root: Path,
    session_id: str,
    display: str,
    timestamp: int = 1_781_827_539_538,
) -> dict[str, object]:
    return {
        "display": display,
        "project": project_root.as_posix(),
        "sessionId": session_id,
        "timestamp": timestamp,
    }


def _write_history(fake_home: Path, *rows: dict[str, object]) -> None:
    _write_jsonl(fake_home / ".claude" / "history.jsonl", *rows)


def _write_transcript(
    project_dir: Path,
    *,
    session_id: str,
    prompt: str | None = None,
    timestamp: int = 1_781_827_539_538,
) -> Path:
    rows: list[dict[str, object]] = [{"type": "agent-setting", "sessionId": session_id}]
    if prompt is not None:
        rows.append(
            {
                "type": "user",
                "message": {"role": "user", "content": prompt},
                "timestamp": timestamp,
                "sessionId": session_id,
            }
        )
    transcript = project_dir / f"{session_id}.jsonl"
    _write_jsonl(transcript, *rows)
    return transcript


def test_claude_reconciliation_preserves_recorded_id_for_existing_same_project_session(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    fake_home = tmp_path / "home"
    monkeypatch.setenv("HOME", fake_home.as_posix())

    recorded_session_id = str(uuid4())
    unrelated_session_id = str(uuid4())
    unrelated_transcript = _write_transcript(
        _project_dir(fake_home, project_root),
        session_id=unrelated_session_id,
        prompt="same prompt",
        timestamp=1_781_827_469_538,
    )
    now = 1_781_827_539.538
    os.utime(unrelated_transcript, (now, now))
    _write_history(
        fake_home,
        _history_row(
            project_root=project_root,
            session_id=recorded_session_id,
            display="/tui fullscreen",
            timestamp=1_781_827_479_996,
        ),
        _history_row(
            project_root=project_root,
            session_id=unrelated_session_id,
            display="same prompt",
        ),
    )

    identity = NativeIdentity(
        "claude",
        "create",
        str(_project_dir(fake_home, project_root)),
        recorded_session_id,
        None,
        None,
    )
    observation = ClaudeAdapter().observe_after_exit(
        identity,
        identity.entry_fields(),
        child_env={},
        child_cwd=project_root,
        pid=None,
        started_at_epoch=now - 1,
    )
    assert observation.trampoline_successor_id is None


@pytest.mark.parametrize("recorded_transcript", [True, False])
def test_claude_reconciliation_reports_a_successor_only_without_the_recorded_transcript(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    recorded_transcript: bool,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    fake_home = tmp_path / "home"
    monkeypatch.setenv("HOME", fake_home.as_posix())
    native_store = _project_dir(fake_home, project_root)

    recorded_session_id = str(uuid4())
    successor_id = str(uuid4())
    if recorded_transcript:
        _write_transcript(native_store, session_id=recorded_session_id)
    _write_transcript(native_store, session_id=successor_id, prompt="real prompt")
    _write_history(
        fake_home,
        _history_row(
            project_root=project_root,
            session_id=recorded_session_id,
            display="/tui fullscreen",
            timestamp=1_781_827_479_996,
        ),
        _history_row(project_root=project_root, session_id=successor_id, display="real prompt"),
    )

    identity = NativeIdentity(
        "claude", "create", str(native_store), recorded_session_id, None, None
    )
    observation = ClaudeAdapter().observe_after_exit(
        identity,
        identity.entry_fields(),
        child_env={},
        child_cwd=project_root,
        pid=None,
        started_at_epoch=None,
    )
    assert observation.trampoline_successor_id == (None if recorded_transcript else successor_id)


def test_claude_cwd_lookup_tolerates_a_missing_transcript(tmp_path: Path) -> None:
    assert claude_transcript_first_cwd(tmp_path / "not-yet-created.jsonl") is None


@pytest.mark.parametrize("missing", [False, True])
def test_recorded_claude_source_preparation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, missing: bool
) -> None:
    sid = "12345678-1234-4234-8234-123456789abc"
    cwd = tmp_path / "target"
    cwd.mkdir()
    store = tmp_path / "recorded" / "arbitrary-project-store"
    store.mkdir(parents=True)
    if not missing:
        (store / f"{sid}.jsonl").write_text(
            json.dumps({"sessionId": sid, "message": "RECORDED SOURCE"}) + "\n",
        )
    ambient = tmp_path / "ambient"
    decoy = ambient / "projects" / project_slug(cwd) / f"{sid}.jsonl"
    decoy.parent.mkdir(parents=True)
    decoy.write_text("AMBIENT DECOY\n")
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", str(ambient))
    destination = tmp_path / "destination"
    adapter = HarnessRegistry.with_defaults().get(HarnessId.CLAUDE)
    identity = NativeIdentity("claude", "resume", str(store), None, sid, store / f"{sid}.jsonl")

    def prepare() -> None:
        adapter.prepare_prelaunch(
            launch=launch_paths(tmp_path, SpawnId("p1")),
            identity=identity,
            child_cwd=cwd,
            child_env={"CLAUDE_CONFIG_DIR": str(destination)},
            resolved_harness_session_id=sid,
        )

    target = destination / "projects" / project_slug(cwd) / f"{sid}.jsonl"
    if missing:
        with pytest.raises(NativeSessionUnavailable) as caught:
            prepare()
        assert caught.value.reason == "missing"
        assert not target.exists()
    else:
        prepare()
        assert target.read_text() == (
            json.dumps({"sessionId": sid, "message": "RECORDED SOURCE"}) + "\n"
        )


@pytest.mark.parametrize("same_config", [False, True])
def test_exact_source_seed_is_idempotent(tmp_path: Path, same_config: bool) -> None:
    config = tmp_path / "config"
    source = config / "projects" / "source"
    source.mkdir(parents=True)
    native = source / "session-1.jsonl"
    native.write_text('{"sessionId":"session-1"}\n')
    target_config = config if same_config else tmp_path / "other-config"
    target_cwd = tmp_path / "child"
    for _ in range(2):
        ensure_claude_session_accessible(
            "session-1",
            target_cwd,
            source_native_store=source,
            target_config_root=target_config,
        )
    target = target_config / "projects" / project_slug(target_cwd) / native.name
    assert target.read_text() == '{"sessionId":"session-1"}\n'
    assert target.is_symlink() == same_config


@pytest.mark.parametrize("failure", ["symlink", "replace"])
def test_symlink_publication_failure_preserves_previous_target(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    failure: str,
) -> None:
    import os

    config = tmp_path / "config"
    source = config / "projects" / "source"
    source.mkdir(parents=True)
    (source / "session-1.jsonl").write_text('{"sessionId":"session-1"}\n')
    child = tmp_path / "child"
    target = config / "projects" / project_slug(child) / "session-1.jsonl"
    target.parent.mkdir(parents=True)
    target.write_text("previous target\n")

    def fail(*args: object, **kwargs: object) -> None:
        raise OSError("publication failed")

    if failure == "symlink":
        monkeypatch.setattr(Path, "symlink_to", fail)
    else:
        monkeypatch.setattr(os, "replace", fail)
    with pytest.raises(OSError, match="publication failed"):
        ensure_claude_session_accessible(
            "session-1",
            child,
            source_native_store=source,
            target_config_root=config,
        )
    assert target.read_text() == "previous target\n"
    assert list(target.parent.iterdir()) == [target]
