"""`session log` shows the conversation by default; `--tools` adds tool traffic.

Entry ordinals are the same in every view, so a position printed by one view opens in another.
"""

import json
from pathlib import Path
from typing import Any

import pytest

from meridian.lib.ops.session_log import SessionLogInput, SessionLogOutput, session_log_sync


def _text(role: str, text: str) -> dict[str, Any]:
    return {"type": role, "message": {"role": role, "content": text}}


def _tool_step(call_id: str, command: str, result: str) -> list[dict[str, Any]]:
    use = {"type": "tool_use", "id": call_id, "name": "Bash", "input": {"command": command}}
    done = {"type": "tool_result", "tool_use_id": call_id, "content": result}
    return [
        {"type": "assistant", "message": {"role": "assistant", "content": [use]}},
        {"type": "user", "message": {"role": "user", "content": [done]}},
    ]


def _claude_file(tmp_path: Path) -> Path:
    events: list[dict[str, Any]] = [
        {"type": "summary", "sessionId": "s1"},
        _text("user", "please check the logs"),
        _text("assistant", "looking"),
        *_tool_step("t1", "grep ERROR app.log", "app.log: ERROR boom"),
        # A message typed mid-turn is stored as an attachment, not as a user event.
        {
            "type": "attachment",
            "attachment": {
                "type": "queued_command",
                "commandMode": "prompt",
                "prompt": "also check the config",
            },
        },
        *_tool_step("t2", "cat config.toml", "key = 1"),
        _text("assistant", "found the error"),
    ]
    path = tmp_path / "claude.jsonl"
    path.write_text("".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")
    return path


def _log(tmp_path: Path, **overrides: Any) -> SessionLogOutput:
    return session_log_sync(
        SessionLogInput(
            file_path=_claude_file(tmp_path).as_posix(),
            project_root=tmp_path.as_posix(),
            **overrides,
        )
    )


def _view(output: SessionLogOutput) -> list[tuple[int, str, str]]:
    return [(entry.index, entry.role, entry.content) for entry in output.entries]


@pytest.mark.parametrize(
    ("options", "ordinals"),
    [
        pytest.param({"full": True}, [1, 2, 3, 5], id="conversation"),
        pytest.param({"full": True, "tools": True}, [1, 2, 3, 4, 5], id="tools"),
        pytest.param({"tail": 2}, [3, 5], id="conversation-tail"),
        pytest.param({"tail": 2, "tools": True}, [4, 5], id="tools-tail"),
        pytest.param({"around_ordinal": 4, "context": 1}, [3, 5], id="around-hidden-tool"),
    ],
)
def test_conversation_view_keeps_transcript_ordinals(
    tmp_path: Path, options: dict[str, object], ordinals: list[int]
) -> None:
    output = _log(tmp_path, **options)
    entries = _view(output)[1:] if options.get("full") else _view(output)
    assert [index for index, _, _ in entries] == ordinals
    if options.get("tail"):
        assert output.previous_command is not None
        assert ("--tools" in output.previous_command) == bool(options.get("tools"))
    if options.get("full"):
        if options.get("tools"):
            assert [role for _, role, _ in entries] == [
                "user",
                "assistant",
                "user",
                "assistant",
                "assistant",
            ]
            assert "app.log: ERROR boom" in output.entries[2].content
        else:
            assert entries == [
                (1, "user", "please check the logs"),
                (2, "assistant", "looking"),
                (3, "user", "also check the config"),
                (5, "assistant", "found the error"),
            ]
            assert "Tool calls, output and injected messages" in " ".join(output.hints)


def test_codex_tool_calls_are_tool_traffic_and_injected_context_is_not_the_user(
    tmp_path: Path,
) -> None:
    def item(payload: dict[str, Any]) -> dict[str, Any]:
        return {"type": "response_item", "payload": payload}

    def message(role: str, text: str) -> dict[str, Any]:
        kind = "output_text" if role == "assistant" else "input_text"
        return item({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})

    events = [
        {"type": "session_meta", "payload": {"id": "s1", "cwd": tmp_path.as_posix()}},
        message("user", "# AGENTS.md instructions for /repo\n\nBe terse."),
        message("user", "list the files"),
        item({"type": "custom_tool_call", "name": "exec", "input": "ls", "call_id": "c1"}),
        item(
            {
                "type": "custom_tool_call_output",
                "call_id": "c1",
                "output": [{"type": "input_text", "text": "a.py"}],
            }
        ),
        message("assistant", "one file: a.py"),
    ]
    path = tmp_path / "rollout.jsonl"
    path.write_text("".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")

    def run(*, tools: bool) -> SessionLogOutput:
        return session_log_sync(
            SessionLogInput(
                file_path=path.as_posix(), project_root=tmp_path.as_posix(), full=True, tools=tools
            )
        )

    assert [(e.index, e.role) for e in run(tools=False).entries][1:] == [
        (2, "user"),
        (4, "assistant"),
    ]
    with_tools = run(tools=True).entries
    assert (with_tools[1].role, "Be terse." in with_tools[1].content) == ("injected", True)
    assert "a.py" in with_tools[3].content


def test_claude_user_events_split_into_the_user_and_everything_else(tmp_path: Path) -> None:
    def user(text: str, **fields: Any) -> dict[str, Any]:
        return {**_text("user", text), **fields}

    events = [
        {"type": "summary", "sessionId": "s1"},
        user("typed by the user", origin={"kind": "human"}),
        user("a plugin spoke", origin={"kind": "plugin"}),
        user("a meta message", isMeta=True),
        user("[Meridian] Message from spawn p1; it has no reply route here.\n\nhi"),
        user("Before this spawn closes, confirm whether you are actually finished."),
        user("a brief with no origin"),
        {
            "type": "attachment",
            "attachment": {
                "type": "queued_command",
                "commandMode": "task-notification",
                "prompt": "<task-notification>done</task-notification>",
            },
        },
        {"type": "system", "subtype": "compact_boundary"},
        user("This session is being continued from a previous conversation", isCompactSummary=True),
        user("after the compaction", origin={"kind": "human"}),
    ]
    path = tmp_path / "claude.jsonl"
    path.write_text("".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")

    def run(*, tools: bool, segment: int) -> list[tuple[str, str]]:
        output = session_log_sync(
            SessionLogInput(
                file_path=path.as_posix(),
                project_root=tmp_path.as_posix(),
                full=True,
                tools=tools,
                segment=str(segment),
            )
        )
        return [(e.role, e.content.split("\n")[0][:30]) for e in output.entries]

    assert run(tools=False, segment=0)[1:] == [
        ("user", "typed by the user"),
        ("user", "a brief with no origin"),
    ]
    # Consecutive injected messages share an entry; the first holds the plugin, meta, Meridian
    # message and nudge, the last the queued task notification.
    assert [role for role, _ in run(tools=True, segment=0)] == [
        "system",
        "user",
        "injected",
        "user",
        "injected",
    ]
    # The compaction summary is the segment's entry 0, not a user entry.
    assert run(tools=True, segment=1) == [
        ("system", "This session is being continue"),
        ("user", "after the compaction"),
    ]


def test_tail_reaching_the_top_of_a_later_segment_offers_the_previous_segment(
    tmp_path: Path,
) -> None:
    events: list[dict[str, Any]] = [
        {"type": "summary", "sessionId": "s1"},
        _text("user", "before compaction"),
        _text("assistant", "noted"),
        {"type": "system", "subtype": "compact_boundary"},
        {**_text("user", "This session is being continued"), "isCompactSummary": True},
        _text("user", "after compaction"),
        _text("assistant", "ok"),
    ]
    path = tmp_path / "compacted.jsonl"
    path.write_text("".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")

    output = session_log_sync(
        SessionLogInput(file_path=path.as_posix(), project_root=tmp_path.as_posix(), tail=20)
    )

    assert output.segment_index == 1
    assert output.entries[0].index > 0  # the segment's entry 0 is not in this view
    assert output.previous_segment_command is not None
    assert "--segment 0" in output.previous_segment_command
