"""`session log` groups transcripts into turns; harness-specific user/injected/compaction rules."""

import json
from pathlib import Path
from typing import Any

from meridian.lib.ops.session_log import SessionLogInput, SessionLogOutput, session_log_sync


def _text(role: str, text: str) -> dict[str, Any]:
    return {"type": role, "message": {"role": role, "content": text}}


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

    def log(**options: Any) -> SessionLogOutput:
        return session_log_sync(
            SessionLogInput(
                file_path=path.as_posix(),
                project_root=tmp_path.as_posix(),
                truncate=False,
                **options,
            )
        )

    output = log(from_ordinal=0)

    # Pre-user AGENTS.md instructions attach to setup turn [0], not as a user turn.
    assert [(e.index, e.role) for e in output.entries] == [
        (0, "system"),
        (1, "user"),
        (2, "assistant"),
    ]
    assert any(
        it.role == "injected" and "Be terse." in it.content
        for it in log(expand="0").entries[0].items
    )
    assert any(
        it.tool_call is not None and it.tool_result is not None and "a.py" in it.tool_result
        for it in log(expand="2.1").entries[0].items
    )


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
        _text("assistant", "done"),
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

    def run(**options: Any) -> SessionLogOutput:
        return session_log_sync(
            SessionLogInput(
                file_path=path.as_posix(),
                project_root=tmp_path.as_posix(),
                truncate=False,
                **options,
            )
        )

    seg0 = run(from_ordinal=1, before_ordinal=4)
    # Hook/meta/Meridian messages right after user text attach as injected items of the user turn;
    # the task-notification after finished assistant text starts its own injected turn.
    # Empty placeholder turn [0] keeps its number but is omitted from paged views.
    assert [(e.index, e.role) for e in seg0.entries] == [
        (1, "user"),
        (2, "assistant"),
        (3, "injected"),
    ]
    turn1 = run(expand="1")
    assert [it.role for it in turn1.entries[0].items] == [
        "user",
        "injected",
        "injected",
        "injected",
        "injected",
    ]
    seg1 = run(from_ordinal=4)
    assert [(e.role, e.content.split("\n")[0][:30]) for e in seg1.entries] == [
        ("system", "This session is being continue"),
        ("user", "after the compaction"),
    ]


def test_tail_runs_back_across_a_compaction_and_segments_stay_reachable(
    tmp_path: Path,
) -> None:
    events: list[dict[str, Any]] = [
        {"type": "summary", "sessionId": "s1"},
        _text("user", "before compaction"),
        _text("assistant", "noted"),
        {"type": "system", "subtype": "compact_boundary"},
        {**_text("user", "This session is being continued"), "isCompactSummary": True},
    ]
    path = tmp_path / "compacted.jsonl"
    path.write_text("".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")

    def log(**options: Any) -> SessionLogOutput:
        return session_log_sync(
            SessionLogInput(file_path=path.as_posix(), project_root=tmp_path.as_posix(), **options)
        )

    # One turn after a compaction the page is the summary and the turns before it, never blank.
    output = log()
    assert [(entry.index, entry.kind) for entry in output.entries] == [
        (1, "interaction"),
        (2, "interaction"),
        (3, "setup"),
    ]
    assert output.compactions == (3,)
    assert output.focus_index == 3
    assert output.previous_segment_command is None
    assert [entry.index for entry in log(from_ordinal=3).entries] == [3]
    assert [entry.index for entry in log(around_ordinal=2, limit=1).entries] == [2]
