"""Pins Codex app-server request sequence for resume/fork per-model instruction injection."""

from __future__ import annotations

import asyncio
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    import pytest

from meridian.lib.core.caller_boundary import CALLER_BOUNDARY_ENV
from meridian.lib.core.types import HarnessId, SpawnId
from meridian.lib.harness.connections.base import ConnectionConfig
from meridian.lib.harness.connections.codex_ws import CodexConnection, _CodexRpcError
from meridian.lib.launch.launch_types import CodexRuntimeResolution, ResolvedLaunchSpec
from meridian.lib.state.paths import LaunchPaths


class _FakeProcess:
    pid = 99999
    returncode: int | None = None

    async def wait(self) -> int:
        await asyncio.Future()
        return 0


class _FakeHandle:
    process = _FakeProcess()
    scope_handle = None


class _FakeWs:
    async def close(self) -> None:
        return None


def _start_codex_recording_rpc(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    spec: ResolvedLaunchSpec,
    *,
    fail_inject: bool = False,
) -> tuple[CodexConnection, list[tuple[str, dict[str, object] | None]]]:
    calls: list[tuple[str, dict[str, object] | None]] = []
    connection = CodexConnection()

    async def fake_launch_backend(*_args: Any, **_kwargs: Any) -> _FakeHandle:
        return _FakeHandle()

    async def fake_connect(*_args: Any, **_kwargs: Any) -> _FakeWs:
        return _FakeWs()

    async def fake_noop(*_args: Any, **_kwargs: Any) -> None:
        await asyncio.Future()

    async def fake_request(
        method: str,
        params: dict[str, object] | None = None,
        *,
        timeout_seconds: float = 30.0,
    ) -> dict[str, object]:
        _ = timeout_seconds
        calls.append((method, params))
        if method == "thread/inject_items" and fail_inject:
            raise _CodexRpcError(-32601, "Method not found")
        if method in {"thread/start", "thread/resume", "thread/fork"}:
            return {"thread": {"id": "thread-123"}}
        return {}

    async def fake_notify(
        method: str,
        params: dict[str, object] | None = None,
    ) -> None:
        calls.append((method, params))

    monkeypatch.setattr(
        "meridian.lib.harness.connections.codex_ws.launch_managed_backend",
        fake_launch_backend,
    )
    monkeypatch.setattr(connection, "_connect_with_retry", fake_connect)
    monkeypatch.setattr(connection, "_watch_backend_exit", fake_noop)
    monkeypatch.setattr(connection, "_read_messages_loop", fake_noop)
    monkeypatch.setattr(connection, "_request", fake_request)
    monkeypatch.setattr(connection, "_notify", fake_notify)

    launch = LaunchPaths(tmp_path / "runtime", SpawnId("p-test"), 1)
    launch.dir.mkdir(parents=True, exist_ok=True)
    config = ConnectionConfig(
        launch=launch,
        harness_id=HarnessId.CODEX,
        prompt="hello",
        control_root=tmp_path,
        child_env={},
        ws_port=45678,
    )

    async def _run() -> None:
        await connection.start(config, spec)
        for task in (connection._reader_task, connection._backend_exit_task):
            if task is not None:
                task.cancel()
        if connection._stderr_handle is not None:
            connection._stderr_handle.close()

    asyncio.run(_run())
    return connection, calls


def test_codex_resume_and_fork_inject_items_sequence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # 1. Fresh session: no thread/inject_items, enables experimentalApi on initialize.
    conn, calls = _start_codex_recording_rpc(
        tmp_path,
        monkeypatch,
        ResolvedLaunchSpec(
            harness="codex",
            model="gpt-5.3",
            prompt="hi",
            codex_runtime=CodexRuntimeResolution(mcp_env_vars=(CALLER_BOUNDARY_ENV,)),
        ),
    )
    methods = [m for m, _ in calls]
    assert methods == ["initialize", "initialized", "thread/start", "turn/start"]
    assert calls[0][1] is not None
    assert calls[0][1]["capabilities"] == {"experimentalApi": True}
    assert conn.append_instructions_delivered is True
    assert conn.startup_warnings == ()

    # 2. Resume with unchanged append_instructions: no thread/inject_items.
    conn, calls = _start_codex_recording_rpc(
        tmp_path,
        monkeypatch,
        ResolvedLaunchSpec(
            harness="codex",
            model="gpt-5.3",
            prompt="hi",
            continue_session_id="019d0000-0000-7000-8000-000000000001",
            continue_fork=False,
            codex_runtime=CodexRuntimeResolution(
                mcp_env_vars=(CALLER_BOUNDARY_ENV,), resume_append_instructions=None
            ),
        ),
    )
    assert [m for m, _ in calls] == ["initialize", "initialized", "thread/resume", "turn/start"]
    assert conn.append_instructions_delivered is True

    # 3. Resume with changed model: calls thread/inject_items with one developer message.
    replacement = "The model changed.\n\n# Instructions for gpt-5.4\n\nTERRA_ONLY"
    conn, calls = _start_codex_recording_rpc(
        tmp_path,
        monkeypatch,
        ResolvedLaunchSpec(
            harness="codex",
            model="gpt-5.4",
            prompt="hi",
            continue_session_id="019d0000-0000-7000-8000-000000000001",
            continue_fork=False,
            codex_runtime=CodexRuntimeResolution(
                mcp_env_vars=(CALLER_BOUNDARY_ENV,), resume_append_instructions=replacement
            ),
        ),
    )
    assert [m for m, _ in calls] == [
        "initialize",
        "initialized",
        "thread/resume",
        "thread/inject_items",
        "turn/start",
    ]
    assert calls[3][1] == {
        "threadId": "thread-123",
        "items": [
            {
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": replacement}],
            }
        ],
    }
    assert conn.append_instructions_delivered is True
    assert conn.startup_warnings == ()

    # 4. Fork with changed model: calls thread/fork then thread/inject_items then turn/start.
    conn, calls = _start_codex_recording_rpc(
        tmp_path,
        monkeypatch,
        ResolvedLaunchSpec(
            harness="codex",
            model="gpt-5.4",
            prompt="hi",
            continue_session_id="019d0000-0000-7000-8000-000000000001",
            continue_fork=True,
            codex_runtime=CodexRuntimeResolution(
                mcp_env_vars=(CALLER_BOUNDARY_ENV,), resume_append_instructions=replacement
            ),
        ),
    )
    assert [m for m, _ in calls] == [
        "initialize",
        "initialized",
        "thread/fork",
        "thread/inject_items",
        "turn/start",
    ]
    assert conn.append_instructions_delivered is True

    # 5. thread/inject_items failure: warns, continues launch, marks undelivered.
    conn, calls = _start_codex_recording_rpc(
        tmp_path,
        monkeypatch,
        ResolvedLaunchSpec(
            harness="codex",
            model="gpt-5.4",
            prompt="hi",
            continue_session_id="019d0000-0000-7000-8000-000000000001",
            continue_fork=False,
            codex_runtime=CodexRuntimeResolution(
                mcp_env_vars=(CALLER_BOUNDARY_ENV,), resume_append_instructions=replacement
            ),
        ),
        fail_inject=True,
    )
    assert conn.state == "connected"
    assert [m for m, _ in calls] == [
        "initialize",
        "initialized",
        "thread/resume",
        "thread/inject_items",
        "turn/start",
    ]
    assert conn.append_instructions_delivered is False
    assert len(conn.startup_warnings) == 1
    assert "thread/inject_items" in conn.startup_warnings[0]
