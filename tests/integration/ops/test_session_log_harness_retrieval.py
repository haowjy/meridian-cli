"""Session log reads OpenCode SQLite and refuses unbound Claude fallbacks."""

import json
from pathlib import Path

import pytest
from pytest import MonkeyPatch

from meridian.lib.harness.claude import project_slug
from meridian.lib.ops.session_log import SessionLogInput, session_log_sync
from meridian.lib.state import session_store, spawn_store
from meridian.lib.state.paths import LAUNCH_FILE_NAMES, resolve_project_runtime_root_for_write
from tests.support.opencode_db import (
    write_opencode_db_session_with_parts,
)


def _write_claude_session(
    *,
    config_root: Path,
    project_root: Path,
    session_id: str,
    assistant_text: str,
) -> Path:
    project_dir = config_root / "projects" / project_slug(project_root)
    project_dir.mkdir(parents=True, exist_ok=True)
    session_path = project_dir / f"{session_id}.jsonl"
    session_path.write_text(
        "\n".join(
            [
                json.dumps({"sessionId": session_id}),
                json.dumps(
                    {
                        "type": "assistant",
                        "message": {"content": [{"type": "text", "text": assistant_text}]},
                    }
                ),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    return session_path


def test_session_log_resolves_opencode_db_without_legacy_session_file(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    runtime_root = resolve_project_runtime_root_for_write(project_root)
    runtime_root.mkdir(parents=True, exist_ok=True)

    xdg_data_home = tmp_path / "xdg-data"
    session_id = "ses_fixture_db_only_12345"
    write_opencode_db_session_with_parts(
        db_path=xdg_data_home / "opencode" / "opencode.db",
        session_id=session_id,
        messages=[
            (
                "user",
                {"system": "OpenCode DB setup"},
                [{"type": "text", "text": "show transcript please"}],
            ),
            ("assistant", {}, [{"type": "text", "text": "here is your transcript"}]),
        ],
    )
    monkeypatch.setenv("XDG_DATA_HOME", xdg_data_home.as_posix())

    chat_id = "c1"
    session_store.start_session(
        runtime_root,
        spawn_id="p1",
        harness="opencode",
        harness_session_id=session_id,
        model="gpt-5.3-codex",
        chat_id=chat_id,
        native_store=(xdg_data_home / "opencode" / "opencode.db").as_posix(),
    )
    spawn_store.start_spawn(
        runtime_root,
        chat_id=chat_id,
        owner_chat_id="c0",
        model="gpt-5.3-codex",
        agent="coder",
        harness="opencode",
        prompt="hello",
        spawn_id="p1",
        harness_session_id=session_id,
        started_at="2026-04-11T00:00:00Z",
    )

    for ref in ("p1", chat_id, session_id):
        output = session_log_sync(
            SessionLogInput(
                ref=ref,
                project_root=project_root.as_posix(),
                full=True,
            )
        )

        assert output.session_id == session_id
        assert output.source == "opencode transcript"
        assert output.entries[0].role == "system"
        assert output.entries[0].content == "OpenCode DB setup"
        assert [(message.role, message.content) for message in output.messages] == [
            ("user", "show transcript please"),
            ("assistant", "here is your transcript"),
        ]


def test_session_log_renders_opencode_db_completed_tool_parts(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    runtime_root = resolve_project_runtime_root_for_write(project_root)
    runtime_root.mkdir(parents=True, exist_ok=True)

    xdg_data_home = tmp_path / "xdg-data"
    session_id = "ses_fixture_db_tool_12345"
    target_path = "/tmp/opencode-write.txt"
    write_opencode_db_session_with_parts(
        db_path=xdg_data_home / "opencode" / "opencode.db",
        session_id=session_id,
        messages=[
            ("user", {}, [{"type": "text", "text": "write the file"}]),
            (
                "assistant",
                {},
                [
                    {"type": "reasoning", "text": "hidden"},
                    {
                        "type": "tool",
                        "tool": "write",
                        "state": {
                            "status": "completed",
                            "input": {"filePath": target_path, "content": "OK\n"},
                            "output": "Wrote file successfully.",
                        },
                    },
                ],
            ),
            ("assistant", {}, [{"type": "text", "text": "File written."}]),
        ],
    )
    monkeypatch.setenv("XDG_DATA_HOME", xdg_data_home.as_posix())

    session_store.start_session(
        runtime_root,
        harness="opencode",
        harness_session_id=session_id,
        model="test",
        chat_id="c1",
        spawn_id="p1",
        native_store=str(xdg_data_home / "opencode" / "opencode.db"),
    )
    spawn_store.start_spawn(
        runtime_root,
        chat_id="c1",
        owner_chat_id="c0",
        model="gpt-5.3-codex",
        agent="coder",
        harness="opencode",
        prompt="hello",
        spawn_id="p1",
        harness_session_id=session_id,
        started_at="2026-04-11T00:00:00Z",
    )

    output = session_log_sync(
        SessionLogInput(
            ref="p1",
            project_root=project_root.as_posix(),
            full=True,
            tools=True,
            truncate=False,
        )
    )

    assert [(message.role, message.content) for message in output.messages] == [
        ("user", "write the file"),
        ("assistant", f"[tool: write {target_path}]"),
        ("user", "[tool_result] Wrote file successfully."),
        ("assistant", "File written."),
    ]
    assert output.messages[1].tool_call is not None
    assert output.messages[1].tool_call.name == "write"
    assert output.messages[1].tool_call.body == target_path
    assert output.messages[2].is_tool_result is True


def test_session_log_default_render_shows_completed_opencode_task_result(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    runtime_root = resolve_project_runtime_root_for_write(project_root)
    runtime_root.mkdir(parents=True, exist_ok=True)

    xdg_data_home = tmp_path / "xdg-data"
    session_id = "ses_fixture_db_task_12345"
    write_opencode_db_session_with_parts(
        db_path=xdg_data_home / "opencode" / "opencode.db",
        session_id=session_id,
        messages=[
            ("user", {}, [{"type": "text", "text": "find KB links"}]),
            (
                "assistant",
                {},
                [
                    {"type": "text", "text": "Let me now search for contradictions."},
                    {
                        "type": "tool",
                        "tool": "task",
                        "state": {
                            "status": "completed",
                            "input": {"description": "Search code repo for KB links"},
                            "output": (
                                '<task id="ses_child" state="completed">\n'
                                "<task_result>\n"
                                "Here is the complete report of all matches found.\n"
                                "</task_result>\n"
                                "</task>"
                            ),
                        },
                    },
                ],
            ),
        ],
    )
    monkeypatch.setenv("XDG_DATA_HOME", xdg_data_home.as_posix())

    session_store.start_session(
        runtime_root,
        harness="opencode",
        harness_session_id=session_id,
        model="test",
        chat_id="c1",
        spawn_id="p1",
        native_store=str(xdg_data_home / "opencode" / "opencode.db"),
    )
    spawn_store.start_spawn(
        runtime_root,
        chat_id="c1",
        owner_chat_id="c0",
        model="gpt-5.3-codex",
        agent="coder",
        harness="opencode",
        prompt="hello",
        spawn_id="p1",
        harness_session_id=session_id,
        started_at="2026-04-11T00:00:00Z",
    )

    output = session_log_sync(
        SessionLogInput(
            ref="p1",
            project_root=project_root.as_posix(),
            from_ordinal=2,
            limit=1,
            tools=True,
        )
    )
    rendered = output.format_text()

    assert "task: Search code repo for KB links" in rendered
    assert "(completed) Here is the complete report of all matches found." in rendered


def test_session_log_renders_opencode_db_compaction_as_segment_handoff(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    runtime_root = resolve_project_runtime_root_for_write(project_root)
    runtime_root.mkdir(parents=True, exist_ok=True)

    xdg_data_home = tmp_path / "xdg-data"
    session_id = "ses_fixture_db_compaction_12345"
    write_opencode_db_session_with_parts(
        db_path=xdg_data_home / "opencode" / "opencode.db",
        session_id=session_id,
        messages=[
            ("user", {}, [{"type": "text", "text": "segment zero user"}]),
            ("assistant", {}, [{"type": "text", "text": "segment zero assistant"}]),
            (
                "assistant",
                {"mode": "compaction", "agent": "compaction"},
                [{"type": "text", "text": "handoff into segment one"}],
            ),
            ("user", {}, [{"type": "text", "text": "segment one user"}]),
            ("assistant", {}, [{"type": "text", "text": "segment one assistant"}]),
        ],
    )
    monkeypatch.setenv("XDG_DATA_HOME", xdg_data_home.as_posix())

    session_store.start_session(
        runtime_root,
        harness="opencode",
        harness_session_id=session_id,
        model="test",
        chat_id="c1",
        spawn_id="p1",
        native_store=str(xdg_data_home / "opencode" / "opencode.db"),
    )
    spawn_store.start_spawn(
        runtime_root,
        chat_id="c1",
        owner_chat_id="c0",
        model="gpt-5.3-codex",
        agent="coder",
        harness="opencode",
        prompt="hello",
        spawn_id="p1",
        harness_session_id=session_id,
        started_at="2026-04-11T00:00:00Z",
    )

    output = session_log_sync(
        SessionLogInput(
            ref="p1",
            project_root=project_root.as_posix(),
            full=True,
        )
    )

    assert output.total_segments == 2
    assert output.segment_index == 1
    assert output.entries[0].role == "system"
    assert output.entries[0].content == "handoff into segment one"
    assert [(message.role, message.content) for message in output.messages] == [
        ("user", "segment one user"),
        ("assistant", "segment one assistant"),
    ]


def _write_spawn_history(runtime_root: Path, spawn_id: str, text: str) -> None:
    history_path = runtime_root / "spawns" / spawn_id / LAUNCH_FILE_NAMES.history
    history_path.write_text(
        json.dumps(
            {
                "event_type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                },
            }
        )
        + "\n",
        encoding="utf-8",
    )


@pytest.mark.parametrize("ref", ["claude-canonical-session", "c1", "p1"])
def test_session_log_resolves_tracked_claude_session_refuses_ambient_fallback(
    tmp_path: Path,
    monkeypatch: MonkeyPatch,
    ref: str,
) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    runtime_root = resolve_project_runtime_root_for_write(project_root)
    runtime_root.mkdir(parents=True, exist_ok=True)

    home = tmp_path / "home"
    recorded_config_root = tmp_path / "recorded-overlay"
    ambient_config_root = tmp_path / "unrelated-overlay"
    monkeypatch.setenv("HOME", home.as_posix())
    monkeypatch.setenv("CLAUDE_CONFIG_DIR", ambient_config_root.as_posix())

    session_id = "claude-canonical-session"
    _write_claude_session(
        config_root=home / ".claude",
        project_root=project_root,
        session_id=session_id,
        assistant_text="claude canonical transcript",
    )
    session_store.start_session(
        runtime_root,
        harness="claude",
        harness_session_id=session_id,
        model="claude-opus",
        chat_id="c1",
        claude_config_dir=recorded_config_root.as_posix(),
        native_store=str(recorded_config_root / "projects" / project_slug(project_root)),
        spawn_id="p1",
    )
    spawn_store.start_spawn(
        runtime_root,
        chat_id="c1",
        owner_chat_id="c0",
        model="claude-opus",
        agent="coder",
        harness="claude",
        prompt="hello",
        spawn_id="p1",
        harness_session_id=session_id,
        claude_config_dir=recorded_config_root.as_posix(),
        started_at="2026-04-11T00:00:00Z",
    )

    with pytest.raises((ValueError, FileNotFoundError), match=r"missing|not found"):
        session_log_sync(SessionLogInput(ref=ref, project_root=project_root.as_posix(), tail=5))


def test_session_log_reads_claude_text_blocks_from_the_recorded_store(tmp_path: Path) -> None:
    project_root = tmp_path / "repo"
    project_root.mkdir()
    native = _write_claude_session(
        config_root=tmp_path / "claude",
        project_root=project_root,
        session_id="session-test",
        assistant_text="the recorded answer",
    )
    runtime_root = resolve_project_runtime_root_for_write(project_root)
    session_store.start_session(
        runtime_root,
        harness="claude",
        harness_session_id=native.stem,
        model="test",
        chat_id="c1",
        native_store=native.parent.as_posix(),
    )

    output = session_log_sync(
        SessionLogInput(ref="c1", project_root=project_root.as_posix(), full=True)
    )

    assert [(m.role, m.content) for m in output.messages] == [("assistant", "the recorded answer")]
